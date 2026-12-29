"""Training forward with compiled attention residual addition and LayerNorm."""

from collections.abc import Callable
from functools import partial

import torch
from torch.nn import functional

from .model import FeedForward, SquareTransformer, _scaled


def _add_normalize(residual, update, weight, bias, epsilon):
    residual = residual + update
    return residual, functional.layer_norm(residual, (residual.shape[-1],), weight, bias, epsilon)


def _add_normalize_bf16(residual, update, weight, bias, epsilon):
    residual, normalized = _add_normalize(residual, update, weight, bias, epsilon)
    return residual, normalized.to(torch.bfloat16)


def _attention(model, operation, layer, inputs):
    projection = model.smolgen_projection
    if operation is None:
        return layer(inputs, projection)
    if projection is None:
        return operation(layer, inputs)
    return operation(layer, inputs, projection)


def _post_norm(norm, residual, update, residual_scale, update_scale):
    return norm(_scaled(residual, residual_scale) + _scaled(update, update_scale))


def run_post_norm_blocks(model, run_attention, run_ffn, *, compile_norm, residual_scale, update_scale):
    normalize = torch.compile(_post_norm, fullgraph=True, dynamic=True) if compile_norm else _post_norm

    def forward(tokens):
        x = model._embed(tokens)
        for block in model.blocks:
            if block.attention is not None:
                attention = _attention(model, run_attention, block.attention, x)
                x = normalize(block.attention_norm, x, attention, residual_scale, update_scale)
            update = block.ffn(x) if run_ffn is None else run_ffn(block.ffn, x)
            x = normalize(block.ffn_norm, x, update, residual_scale, update_scale)
        return model._readout(x, tokens)

    return forward


def compiled_residual_forward(
    model: SquareTransformer,
    *,
    run_ffn: Callable[[FeedForward, torch.Tensor], torch.Tensor] | None = None,
    run_attention: Callable[..., torch.Tensor] | None = None,
    cast_output: bool = False,
    fuse_ffn_residual_norm: bool = False,
    fuse_ffn_residual_norm_backward: bool = False,
    fuse_attention_residual_norm: bool = False,
    fuse_final_residual_norm: bool = False,
) -> Callable[[torch.Tensor], tuple[torch.Tensor, torch.Tensor]]:
    scale = model.config.update_scale
    if model.config.norm_placement == "post":
        if cast_output or fuse_ffn_residual_norm or fuse_attention_residual_norm or fuse_final_residual_norm:
            raise ValueError("post-norm cannot use residual norm kernels or cast_output")
        return run_post_norm_blocks(model, run_attention, run_ffn, compile_norm=True,
                                    residual_scale=1.0, update_scale=scale)
    normalize_ffn = None
    if fuse_ffn_residual_norm or fuse_attention_residual_norm or fuse_final_residual_norm:
        try:
            from ._ffn_residual_norm import ffn_residual_norm
        except ImportError as error:
            option = next(name for name, enabled in (
                ("fuse_attention_residual_norm", fuse_attention_residual_norm),
                ("fuse_final_residual_norm", fuse_final_residual_norm),
                ("fuse_ffn_residual_norm", fuse_ffn_residual_norm),
            ) if enabled)
            raise ValueError(f"{option} requires CUDA Triton") from error
    if fuse_ffn_residual_norm:
        normalize_ffn = (
            partial(ffn_residual_norm, fuse_backward=True)
            if fuse_ffn_residual_norm_backward else ffn_residual_norm
        )

    if fuse_attention_residual_norm:
        def add_normalize(residual, update, weight, bias, epsilon):
            residual, normalized = ffn_residual_norm(residual, update, weight, bias, epsilon, fuse_backward=True)
            # The kernel fallback returns its normalized output in FP32.
            return residual, normalized.to(torch.bfloat16)
    else:
        normalize = _add_normalize_bf16 if cast_output else _add_normalize
        add_normalize = torch.compile(normalize, fullgraph=True, dynamic=True)

    def forward(tokens: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        residual = model._embed(tokens)
        normalized = None
        for index, block in enumerate(model.blocks):
            if block.attention is not None:
                attention_input = block.attention_norm(residual) if normalized is None else normalized
                attention = _attention(model, run_attention, block.attention, attention_input)
                norm = block.ffn_norm
                residual, ffn_input = add_normalize(
                    residual, _scaled(attention, scale), norm.weight, norm.bias, norm.eps,
                )
            else:
                ffn_input = block.ffn_norm(residual) if normalized is None else normalized
                if cast_output or fuse_attention_residual_norm:
                    ffn_input = ffn_input.to(torch.bfloat16)
                elif normalized is not None:
                    ffn_input = ffn_input.to(residual.dtype)
            update = block.ffn(ffn_input) if run_ffn is None else run_ffn(block.ffn, ffn_input)
            update = _scaled(update, scale)
            if normalize_ffn is not None and index + 1 < len(model.blocks):
                following = model.blocks[index + 1]
                norm = following.ffn_norm if following.attention is None else following.attention_norm
                residual, normalized = normalize_ffn(residual, update, norm.weight, norm.bias, norm.eps)
            elif fuse_final_residual_norm and index + 1 == len(model.blocks):
                norm = model.final_norm
                normalized = ffn_residual_norm(
                    residual, update, norm.weight, norm.bias, norm.eps,
                    fuse_backward=True, return_residual=False,
                )
                return model._readout(normalized, tokens)
            else:
                residual = residual + update
        return model._readout(model.final_norm(residual), tokens)

    return forward
