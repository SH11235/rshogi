"""Autotune selected encoder computations for full training batches."""

from collections.abc import Callable
from functools import partial

import torch

from .contract import TOKEN_COUNT
from .model import FeedForward, SelfAttention, SquareTransformer
from ._residual_conv import ResidualConvStage
from ._residual_norm import compiled_residual_forward, pre_norm_forward, run_post_norm_blocks


def tuned_training_forward(
    model: SquareTransformer, batch_size: int, *, fused_norm: bool, cast_norm: bool = False,
    compile_residual_conv: bool = False,
    compile_ffn: bool = False, compile_attention: bool = False, fuse_ffn_residual_norm: bool = False,
    fuse_ffn_residual_norm_backward: bool = False,
    fuse_packed_attention: bool = False,
    fuse_packed_attention_backward: bool = False,
    tile_packed_attention_backward: bool = False,
    tile_packed_attention_forward: bool = False,
    fuse_attention_residual_norm: bool = False,
    fuse_final_residual_norm: bool = False,
    fuse_smolgen_projection: bool = False,
    fuse_packed_qkv_bias_gradient: bool = False,
    fuse_ffn_expand_bias_gradient: bool = False,
    tile_packed_attention_short_key_first: bool = False,
    lookup_ffn_gelu_derivative: bool = False,
) -> Callable[[torch.Tensor], tuple[torch.Tensor, torch.Tensor]]:
    def select_forward(operation, enabled, *, full_batch_only=False):
        if not enabled and not full_batch_only:
            return None
        tuned = operation
        if enabled:
            tuned = torch.compile(operation, fullgraph=True, dynamic=False, mode="max-autotune-no-cudagraphs")

        def execute(layer, inputs, *args):
            batch = inputs[0] if isinstance(inputs, tuple) else inputs
            if batch.shape[0] == batch_size:
                return tuned(layer, inputs, *args)
            return layer(inputs, *args)

        return execute

    ffn_forward = FeedForward.forward
    if fuse_ffn_expand_bias_gradient:
        if model.config.ffn_depthwise_conv_kernel or not model.config.linear_bias or model.config.nested_blocks:
            raise ValueError("fuse_ffn_expand_bias_gradient requires biased, non-nested FFNs without convolution")
        if model.config.ffn_activation != "gelu" or model.config.encoder_tokens != TOKEN_COUNT:
            raise ValueError("fuse_ffn_expand_bias_gradient requires GELU and 96 encoder tokens")
        try:
            from ._ffn_expand_bias import fused_ffn_forward, gelu_derivative_table
        except ImportError as error:
            raise ValueError("fuse_ffn_expand_bias_gradient requires CUDA Triton") from error
        ffn_forward = fused_ffn_forward
        if lookup_ffn_gelu_derivative:
            ffn_forward = partial(ffn_forward, gelu_derivatives=gelu_derivative_table(model.position_embedding.device))
    run_conv = select_forward(ResidualConvStage.forward, compile_residual_conv)
    run_ffn = select_forward(ffn_forward, compile_ffn)
    attention_operation = SelfAttention.forward
    if fuse_packed_attention:
        if model.config.encoder_tokens != TOKEN_COUNT:
            raise ValueError(f"fuse_packed_attention requires {TOKEN_COUNT} encoder tokens")
        config = model.config
        if config.relative_position_bias or config.move_geometry_bias:
            raise ValueError("fuse_packed_attention cannot apply a positional bias")
        if config.smolgen and not (
            fuse_packed_attention_backward and tile_packed_attention_forward and tile_packed_attention_backward
        ):
            raise ValueError("smolgen requires tile_packed_attention_forward and tile_packed_attention_backward")
        if not config.packed_qkv or config.attention_width != 32 * config.heads:
            raise ValueError("fuse_packed_attention requires packed QKV with a head width of 32")
        if fuse_packed_qkv_bias_gradient and (
            config.rotary_position_2d or config.gated_attention or config.nested_blocks or not config.linear_bias
        ):
            raise ValueError("fuse_packed_qkv_bias_gradient requires biased, non-nested QKV without rotation or gate")
        try:
            from ._packed_attention import packed_attention_forward
        except ImportError as error:
            raise ValueError("fuse_packed_attention requires CUDA Triton") from error
        attention_operation = packed_attention_forward
        if fuse_packed_attention_backward or tile_packed_attention_forward:
            attention_operation = partial(packed_attention_forward, shared_backward=fuse_packed_attention_backward,
                                          tiled_backward=tile_packed_attention_backward,
                                          tiled_forward=tile_packed_attention_forward,
                                          fuse_qkv_bias_gradient=fuse_packed_qkv_bias_gradient,
                                          short_key_first=tile_packed_attention_short_key_first)
    if fuse_smolgen_projection:
        if not (model.config.smolgen and model.config.packed_qkv and compile_attention) or fuse_packed_qkv_bias_gradient:
            raise ValueError("fuse_smolgen_projection requires smolgen, packed_qkv and compile_attention "
                             "without fuse_packed_qkv_bias_gradient")
        attention_operation = partial(attention_operation, fuse_smolgen_projection=True)
    run_attention = select_forward(
        attention_operation, compile_attention, full_batch_only=fuse_packed_attention and model.config.smolgen,
    )
    if run_attention is None and fuse_packed_attention:
        run_attention = attention_operation

    if fused_norm:
        return compiled_residual_forward(
            model, run_ffn=run_ffn, run_attention=run_attention, cast_output=cast_norm,
            fuse_ffn_residual_norm=fuse_ffn_residual_norm,
            fuse_ffn_residual_norm_backward=fuse_ffn_residual_norm_backward,
            fuse_attention_residual_norm=fuse_attention_residual_norm,
            fuse_final_residual_norm=fuse_final_residual_norm,
        )

    scale = model.config.update_scale
    if model.config.norm_placement == "post":
        return run_post_norm_blocks(model, run_attention, run_ffn, compile_norm=False,
                                    residual_scale=1.0, update_scale=scale, run_conv=run_conv)

    return pre_norm_forward(model, run_attention, run_ffn, run_conv=run_conv)
