"""Training forward with compiled attention residual addition and normalization."""

from collections.abc import Callable
from dataclasses import dataclass, replace
from functools import partial

import torch
from torch.nn import functional

from ._residual_conv import ResidualConvStage
from .model import FeedForward, SquareTransformer, _NestedBlock, _rms_normalize, _scaled

RESIDUAL_NORM_WIDTHS = (128, 192, 224, 256, 320, 384, 512)


def _add_normalize(residual, update, weight, bias, epsilon):
    residual = residual + update
    return residual, functional.layer_norm(residual, (residual.shape[-1],), weight, bias, epsilon)


def _ffn_input(x, gated):
    if not torch.is_autocast_enabled(x.device.type):
        return x
    # SwiGLU の 2 射影の勾配を変換前の精度で加算するため、cast の枝を分ける。
    if gated:
        return x.to(torch.bfloat16), x.to(torch.bfloat16)
    return x.to(torch.bfloat16)


def _add_normalize_bf16(residual, update, weight, bias, epsilon, gated):
    residual, normalized = _add_normalize(residual, update, weight, bias, epsilon)
    return residual, _ffn_input(normalized, gated)


def _add_rms_normalize(residual, update, weight):
    residual = residual + update
    return residual, _rms_normalize(residual, weight)


def _add_rms_normalize_bf16(residual, update, weight, gated):
    residual, normalized = _add_rms_normalize(residual, update, weight)
    return residual, _ffn_input(normalized, gated)


def _attention(model, operation, layer, inputs):
    projection = model.smolgen_projection
    if operation is None:
        return layer(inputs, projection)
    if projection is None:
        return operation(layer, inputs)
    return operation(layer, inputs, projection)


def _post_norm(norm, residual, update):
    return norm(residual + update)


def _stage(layer, x, operation):
    return layer(x) if operation is None else operation(layer, x)


def run_post_norm_blocks(model, run_attention, run_ffn, *, compile_norm, residual_scale, update_scale, run_conv=None):
    add_norm = torch.compile(_post_norm, fullgraph=True, dynamic=True) if compile_norm else _post_norm

    def normalize(norm, residual, update):
        # BF16 の積を残差加算の前に丸める。
        return add_norm(norm, _scaled(residual, residual_scale), _scaled(update, update_scale))

    def forward(tokens):
        x = model._embed(tokens)
        for block in model.blocks:
            if isinstance(block, ResidualConvStage):
                x = _stage(block, x, run_conv)
                continue
            if block.attention is not None:
                attention = _attention(model, run_attention, block.attention, x)
                x = normalize(block.attention_norm, x, attention)
            update = block.ffn(x) if run_ffn is None else run_ffn(block.ffn, x)
            x = normalize(block.ffn_norm, x, update)
        return model._readout(x, tokens)

    return forward


def _leading_norm(block):
    if isinstance(block, _NestedBlock):
        return block.down_norm
    return block.ffn_norm if block.attention is None else block.attention_norm


def _has_multiple_input_projections(block):
    if isinstance(block, _NestedBlock):
        return False
    attention = block.attention
    if attention is None:
        return block.ffn.gate is not None
    return attention.qkv is None or attention.gate is not None or attention.smolgen is not None


def _after_attention(x, update, norm):
    x = x + update
    return x, norm(x)


def _after_update(x, update, following):
    return x + update, None


def _finish(x, update, norm):
    return norm(x + update)


@dataclass(frozen=True)
class _BlockOps:
    attention: Callable
    ffn: Callable
    after_attention: Callable = _after_attention
    after_update: Callable = _after_update
    finish: Callable = _finish
    cast_ffn_input: bool = False
    conv: Callable | None = None


def run_blocks(blocks, x, closing_norm, ops, inner_ops):
    """最後の残差加算と closing_norm までを処理する。"""
    normalized = None
    for index, block in enumerate(blocks):
        if isinstance(block, ResidualConvStage):
            x = _stage(block, x, ops.conv)
            continue
        head = _leading_norm(block)(x) if normalized is None else normalized
        if isinstance(block, _NestedBlock):
            hidden = run_blocks(block.inner, block.down(head), block.up_norm, inner_ops, None)
            update = block.up(hidden)
        else:
            if block.attention is not None:
                attention = ops.attention(block.attention, head)
                x, head = ops.after_attention(x, _scaled(attention, block.update_scale), block.ffn_norm)
            elif ops.cast_ffn_input:
                head = _ffn_input(head, block.ffn.gate is not None)
            elif normalized is not None:
                head = head.to(x.dtype)
            update = _scaled(ops.ffn(block.ffn, head), block.update_scale)
        if index + 1 == len(blocks):
            return ops.finish(x, update, closing_norm)
        x, normalized = ops.after_update(x, update, blocks[index + 1])
    return closing_norm(x)


def pre_norm_forward(model, run_attention, run_ffn, *, after_attention=_after_attention,
                     after_update=_after_update, finish=_finish, cast_ffn_input=False,
                     inner_after_attention=_after_attention, run_conv=None):
    ops = _BlockOps(
        partial(_attention, model, run_attention), run_ffn or (lambda layer, x: layer(x)),
        after_attention, after_update, finish, cast_ffn_input, run_conv,
    )
    inner_ops = replace(ops, after_attention=inner_after_attention, after_update=_after_update, finish=_finish)

    def forward(tokens):
        x = run_blocks(model.blocks, model._embed(tokens), model.final_norm, ops, inner_ops)
        return model._readout(x, tokens)

    return forward


def _compiled_add_norm(config, cast):
    args = (config.ffn_activation == "swiglu",) if cast else ()
    if config.norm == "rmsnorm":
        normalize = torch.compile(_add_rms_normalize_bf16 if cast else _add_rms_normalize,
                                  fullgraph=True, dynamic=True)
        return lambda x, update, norm: normalize(x, update, norm.weight, *args)
    normalize = torch.compile(_add_normalize_bf16 if cast else _add_normalize, fullgraph=True, dynamic=True)
    return lambda x, update, norm: normalize(x, update, norm.weight, norm.bias, norm.eps, *args)


def _has_shared_readout(config) -> bool:
    """最終の正規化出力を平均するか、同じ token を複数のヘッドが読むか。BF16 で受けると平均と勾配の和が丸められる。"""
    return bool(
        config.value_mean_readout or config.value_square_channels
        or config.soft_policy_head or config.opponent_policy_head
        or config.moves_left_head or config.game_end_head
    )


def compiled_residual_forward(
    model: SquareTransformer,
    *,
    run_ffn: Callable[[FeedForward, torch.Tensor | tuple[torch.Tensor, torch.Tensor]], torch.Tensor] | None = None,
    run_attention: Callable[..., torch.Tensor] | None = None,
    cast_output: bool = False,
    fuse_ffn_residual_norm: bool = False,
    fuse_ffn_residual_norm_backward: bool = False,
    fuse_attention_residual_norm: bool = False,
    fuse_final_residual_norm: bool = False,
) -> Callable[[torch.Tensor], tuple[torch.Tensor, torch.Tensor]]:
    if model.config.residual_conv_blocks:
        raise ValueError("residual_conv_blocks cannot be combined with fused normalization")
    scale = model.config.update_scale
    if model.config.norm_placement == "post":
        if cast_output or fuse_ffn_residual_norm or fuse_attention_residual_norm or fuse_final_residual_norm:
            raise ValueError("post-norm cannot use residual norm kernels or cast_output")
        return run_post_norm_blocks(model, run_attention, run_ffn, compile_norm=True,
                                    residual_scale=1.0, update_scale=scale)
    if fuse_ffn_residual_norm or fuse_attention_residual_norm or fuse_final_residual_norm:
        if model.config.norm == "rmsnorm":
            raise ValueError("residual norm kernels do not support rmsnorm")
        try:
            from ._ffn_residual_norm import ffn_residual_norm
        except ImportError as error:
            option = next(name for name, enabled in (
                ("fuse_attention_residual_norm", fuse_attention_residual_norm),
                ("fuse_final_residual_norm", fuse_final_residual_norm),
                ("fuse_ffn_residual_norm", fuse_ffn_residual_norm),
            ) if enabled)
            raise ValueError(f"{option} requires CUDA Triton") from error
    gated = model.config.ffn_activation == "swiglu"
    cast = cast_output or fuse_attention_residual_norm
    compiled = None
    if not fuse_attention_residual_norm or model.config.nested_blocks:
        compiled = _compiled_add_norm(model.config, cast)

    after_attention = compiled
    if fuse_attention_residual_norm:
        def after_attention(x, update, norm):
            x, normalized = ffn_residual_norm(x, update, norm.weight, norm.bias, norm.eps,
                                              fuse_backward=True, fp32_output=gated)
            return x, _ffn_input(normalized, True) if gated else normalized.to(torch.bfloat16)

    after_update = _after_update
    if fuse_ffn_residual_norm:
        def after_update(x, update, following):
            norm = _leading_norm(following)
            return ffn_residual_norm(x, update, norm.weight, norm.bias, norm.eps,
                                     fuse_backward=fuse_ffn_residual_norm_backward,
                                     fp32_output=_has_multiple_input_projections(following))

    finish = _finish
    if fuse_final_residual_norm:
        def finish(x, update, norm):
            return ffn_residual_norm(x, update, norm.weight, norm.bias, norm.eps,
                                     fuse_backward=True, return_residual=False,
                                     fp32_output=_has_shared_readout(model.config))

    # down の出力を残差にする内側では FP32 残差専用のカーネルを使えない。
    return pre_norm_forward(
        model, run_attention, run_ffn, after_attention=after_attention, after_update=after_update,
        finish=finish, cast_ffn_input=cast, inner_after_attention=compiled,
    )
