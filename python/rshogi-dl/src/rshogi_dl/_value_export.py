"""値だけを出力する ONNX 用の計算。"""

from __future__ import annotations

import torch
from torch import nn
from torch.nn import functional

from .contract import TOKEN_COUNT
from .model import EncoderBlock, ModelConfig, SelfAttention, SquareTransformer, _rms_normalize, _scaled


def single_query(config: ModelConfig) -> bool:
    return not (
        config.value_mean_readout or config.value_square_channels or config.residual_conv_blocks
        or config.loop_steps or config.nested_blocks or config.ffn_depthwise_conv_kernel
    )


def _attention(layer: SelfAttention, x: torch.Tensor, projection: nn.Linear | None) -> torch.Tensor:
    last = x[:, -1:]
    if layer.qkv is None:
        q, k, v = layer.query(last), layer.key(x), layer.value(x)
    else:
        packed = layer.qkv
        weights = packed.weight.chunk(3)
        biases = packed.bias.chunk(3) if packed.bias is not None else (None,) * 3
        q, k, v = (functional.linear(row, w, b) for row, w, b in zip((last, x, x), weights, biases))
    query = q.reshape(-1, 1, layer.heads, layer.head_width).transpose(1, 2)
    key, value = layer._split_heads(k), layer._split_heads(v)
    if layer.query_norm_weight is not None:
        query = _rms_normalize(query, layer.query_norm_weight)
        key = _rms_normalize(key, layer.key_norm_weight)
    if layer.rotary_frequencies is not None:
        angles = layer.rotary_angles()
        cos, sin = angles.cos().to(query.dtype), angles.sin().to(query.dtype)
        query = layer._rotate(query, cos[:, -1:], sin[:, -1:])
        key = layer._rotate(key, cos, sin)
    bias = None
    if layer.relative_position_bias_table is not None:
        bias = layer.relative_position_bias()[:, -1:].to(query.dtype)
    if layer.smolgen is not None:
        smolgen = layer.smolgen
        project = smolgen.project if projection is None else projection
        # 射影の出力は query ごとに全 key が連続する。共有重みの他の行は前段で使う。
        weight = project.weight[-layer.token_count:]
        dynamic = functional.linear(smolgen._codes(x), weight).unsqueeze(2).to(query.dtype)
        bias = dynamic if bias is None else bias + dynamic
    scores = torch.matmul(query, key.transpose(-2, -1)) * layer.scale
    if bias is not None:
        scores = scores + bias
    attended = torch.matmul(torch.softmax(scores, dim=-1), value)
    mixed = attended.reshape(-1, 1, layer.heads * layer.head_width)
    if layer.gate is not None:
        mixed = mixed * torch.sigmoid(layer.gate(last))
    return layer.output(mixed)


def _last_block(block: EncoderBlock, x: torch.Tensor, projection: nn.Linear | None) -> torch.Tensor:
    last = x[:, -1:]
    if block.attention is not None:
        # pre-norm は K・V と smolgen の入力にも使うため全行が必要。
        inputs = x if block.post_norm else block.attention_norm(x)
        last = last + _scaled(_attention(block.attention, inputs, projection), block.update_scale)
        if block.post_norm:
            last = block.attention_norm(last)
    update = block.ffn(last if block.post_norm else block.ffn_norm(last))
    last = last + _scaled(update, block.update_scale)
    return block.ffn_norm(last) if block.post_norm else last


class ValueExport(nn.Module):
    def __init__(self, model: SquareTransformer) -> None:
        super().__init__()
        self.model = model

    def forward(self, rows: torch.Tensor) -> torch.Tensor:
        model = self.model
        config = model.config
        if config.attack_features or config.position_features:
            tokens = rows[:, :TOKEN_COUNT].long()
            x = model._embed_rows(rows, tokens)
        else:
            x = model._embed(rows)
        if single_query(config):
            for block in model.blocks[:-1]:
                x = block(x, model.smolgen_projection)
            x = _last_block(model.blocks[-1], x, model.smolgen_projection)
            if model.final_norm is not None:
                x = model.final_norm(x)
            value = model.value_head(x[:, 0])
        else:
            value = model._value_logits(model._run_blocks(x))
        return torch.sigmoid(model._decode_value(value))
