"""export checkpoint の重みを、層・幅・FFN 幅を増やした構成に写す。

写した直後のモデルは元のモデルと同じ policy・value・補助の出力を返す (float の丸めの差を除く)。
増えた部分は次のように始める。

- 足した層は末尾に置き、attention の出力射影と FFN の ``project`` を 0 にして残差に 0 を足す。
- 増えた attention の頭・FFN の中間・head の中間は、入力側を新しい初期値、出力側を 0 にする。
- 残差の幅を W から W' に増やすときは、残差に書く重み (埋め込み・特徴の射影・attention の出力射影・
  FFN の ``project``) を ``s = sqrt(W' / W)`` 倍し、増えたチャネルを 0 にする。
  LayerNorm では倍率を掛ける前に幅方向の平均を引いて分散を保つ。RMSNorm では平均を引かず
  二乗平均を保つ。どちらも正規化の重みを ``γ / s`` にすると
  正規化後の値は元の値の後ろに 0 を並べたものになる。読む側の増えた列には新しい初期値を置く
  (入力が 0 なので出力に効かず、学習で残差の増えたチャネルに勾配が届く)。

一致を保てない変え方 (縮小、頭の幅 ``width / heads`` の変更、追加の構造の切り替え) は拒否する。
"""

from __future__ import annotations

import argparse
from dataclasses import fields, replace
import json
import math
import pickle
from pathlib import Path
import re
import sys

import torch

from .checkpoint import load_checkpoint
from .model import ModelConfig, SquareTransformer
from .paths import resolve_new_artifact
from .trainer_checkpoint import export_checkpoint

_SIZES = ("layers", "width", "heads", "ffn_width")
_BLOCK = re.compile(r"blocks\.(\d+)\.(.+)")
# 残差に書く重み。値は残差の幅の軸。
_RESIDUAL_WRITERS = {
    "position_embedding": 1,
    "token_embedding.weight": 1,
    "square_feature_projection.weight": 0,
    "hand_feature_projection.weight": 0,
    "position_feature_projection.weight": 0,
}
_BLOCK_WRITERS = ("attention.output.weight", "attention.output.bias", "ffn.project.weight", "ffn.project.bias")
_NORMS = ("attention_norm", "ffn_norm")
# 中間を広げた head の最後の層。増えた中間の列を 0 にする。
_HEAD_OUTPUTS = ("value_head.2.weight", "moves_left_head.2.weight", "game_end_head.2.weight")
# 正規化した残差を読む重み、頭ごと・FFN の中間ごとの重み、head の中間と出力の bias。
# 元の値を先頭に置き、残りは新しい初期値のままにする。
_READERS = frozenset({
    *(f"attention.{name}.{kind}" for name in ("query", "key", "value") for kind in ("weight", "bias")),
    "attention.query_norm_weight", "attention.key_norm_weight",
    "attention.relative_position_bias_table", "attention.rotary_frequencies",
    "ffn.expand.weight", "ffn.expand.bias", "ffn.board_conv_weight",
    *(f"{head}.{kind}" for head in ("policy_head", "soft_policy_head", "opponent_policy_head")
      for kind in ("weight", "bias")),
    *(f"{head}.0.{kind}" for head in ("value_head", "moves_left_head", "game_end_head") for kind in ("weight", "bias")),
    "value_head.2.bias", "moves_left_head.2.bias", "game_end_head.2.bias",
})


class ExpandError(ValueError):
    """元の出力を保ったまま写せない構成。"""


def check_expansion(source: ModelConfig, target: ModelConfig) -> None:
    """``source`` から ``target`` へ出力を保って写せるかを確かめる。"""
    if source.residual_conv_blocks or target.residual_conv_blocks:
        raise ExpandError("residual_conv_blocks does not support expansion")
    for config in (source, target):
        if (config.ffn_activation == "mish" or config.dense_activation != "gelu" or config.norm_placement != "pre"
                or config.norm_epsilon != 1e-5 or config.weight_init != "fan_in_uniform" or config.whole_board_channels
                or config.value_square_channels or config.from_to_policy or config.smolgen):
            raise ExpandError("these embedding, encoder or head options do not support expansion")
    if source.ffn_only_layers or target.ffn_only_layers:
        raise ExpandError("ffn_only_layers does not support expansion")
    if source.loop_steps or source.move_geometry_bias or source.hl_gauss:
        raise ExpandError("loop_steps, move_geometry_bias and hl_gauss do not support expansion")
    if source.policy_hidden_layer or source.input_conv_kernel:
        raise ExpandError("policy_hidden_layer and input_conv_kernel do not support expansion")
    if source.gated_attention or source.ffn_activation == "swiglu" or source.nested_blocks:
        raise ExpandError("gated_attention, SwiGLU and nested_blocks do not support expansion")
    others = [field.name for field in fields(ModelConfig) if field.name not in _SIZES
              and getattr(source, field.name) != getattr(target, field.name)]
    if others:
        raise ExpandError(f"only {', '.join(_SIZES)} can change; differing: {', '.join(others)}")
    for name in ("layers", "width", "ffn_width"):
        if getattr(target, name) < getattr(source, name):
            raise ExpandError(f"{name} must not shrink ({getattr(source, name)} -> {getattr(target, name)})")
    head_width = source.width // source.heads
    if target.width // target.heads != head_width:
        raise ExpandError(
            f"head width (width / heads) must stay {head_width}; target has {target.width // target.heads}"
        )
    if target == source:
        raise ExpandError("target model config is the same as the source")


def _place(base: torch.Tensor, old: torch.Tensor) -> torch.Tensor:
    """``base`` の各軸の先頭に ``old`` を置く。"""
    result = base.clone()
    result[tuple(slice(0, size) for size in old.shape)] = old
    return result


def _to_residual(old: torch.Tensor, axis: int, scale: float, norm: str) -> torch.Tensor:
    if scale == 1.0:
        return old
    if norm == "rmsnorm":
        return old * scale
    return (old - old.mean(dim=axis, keepdim=True)) * scale


def _map_parameter(
    name: str, old: torch.Tensor | None, fresh: torch.Tensor, source: ModelConfig, scale: float
) -> torch.Tensor:
    block = _BLOCK.fullmatch(name)
    if block is not None and int(block.group(1)) >= source.layers:
        return torch.zeros_like(fresh) if block.group(2) in _BLOCK_WRITERS else fresh
    local = block.group(2) if block is not None else name
    if local in _RESIDUAL_WRITERS:
        return _place(torch.zeros_like(fresh), _to_residual(old, _RESIDUAL_WRITERS[local], scale, source.norm))
    if local in _BLOCK_WRITERS:
        return _place(torch.zeros_like(fresh), _to_residual(old, 0, scale, source.norm))
    norm, _, kind = local.rpartition(".")
    if norm in (*_NORMS, "final_norm"):
        if kind == "weight":
            return _place(torch.ones_like(fresh), old / scale)
        return _place(torch.zeros_like(fresh), old)
    if local in _HEAD_OUTPUTS:
        return _place(torch.zeros_like(fresh), old)
    if local in ("attention.qkv.weight", "attention.qkv.bias"):
        # Q | K | V を縦に連結しているので、3 つに分けてそれぞれの先頭に置く。
        return torch.cat([_place(part, old_part) for part, old_part in zip(fresh.chunk(3), old.chunk(3), strict=True)])
    if local in _READERS:
        return _place(fresh, old)
    # 写し方を決めていない parameter は、出力を保てるか分からないので写さない。
    raise ExpandError(f"no expansion rule for parameter {name}")


def expand_model(source: SquareTransformer, target_config: ModelConfig, *, seed: int) -> SquareTransformer:
    """``source`` の重みを ``target_config`` のモデルに写して返す。

    増えた部分の乱数は ``seed`` で決まる。返すモデルの dtype は ``source`` と同じ。
    """
    check_expansion(source.config, target_config)
    # CPU の乱数列だけを使って戻し、呼び出し側の CPU・CUDA の乱数列を変えない。
    with torch.random.fork_rng(devices=[]):
        torch.random.default_generator.manual_seed(seed)
        target = SquareTransformer(target_config)
    target.to(source.token_embedding.weight.dtype)
    old_state = source.state_dict()
    fresh_state = target.state_dict()
    scale = math.sqrt(target_config.width / source.config.width)
    missing = old_state.keys() - fresh_state.keys()
    if missing:
        raise ExpandError(f"target has no parameter {', '.join(sorted(missing))}")
    state = {}
    for name, fresh in fresh_state.items():
        old = old_state.get(name)
        block = _BLOCK.fullmatch(name)
        if old is None and (block is None or int(block.group(1)) < source.config.layers):
            raise ExpandError(f"source has no parameter {name}")
        # 平均のずらしと倍率は float64 で計算し、元の dtype に戻す。
        mapped = _map_parameter(
            name, None if old is None else old.double(), fresh.double(), source.config, scale
        )
        state[name] = mapped.to(fresh.dtype)
    target.load_state_dict(state)
    return target.eval()


def _target_config(source: ModelConfig, args: argparse.Namespace) -> ModelConfig:
    sizes = {name: getattr(args, name) for name in _SIZES if getattr(args, name) is not None}
    if args.heads is None and "width" in sizes:
        sizes["heads"] = sizes["width"] // (source.width // source.heads)
    try:
        return replace(source, **sizes)
    except ValueError as error:
        raise ExpandError(f"invalid target model config: {error}") from error


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m rshogi_dl.expand",
        description="export checkpoint の重みを、層・幅・FFN 幅を増やした構成の export checkpoint に写す。"
        "出力は trainer の --init-weights に渡せる。",
    )
    parser.add_argument("--checkpoint", required=True, help="写す元の export checkpoint (checkpoint.pt など)")
    parser.add_argument(
        "--output", required=True,
        help="新規に作る checkpoint の絶対 path。$SHOGI_DATA/runs/rshogi-dl/ か "
        "$SHOGI_DATA/dl/transformer-v1-validation/ の下",
    )
    parser.add_argument("--layers", type=int, help="層の数 (省略時は元と同じ)")
    parser.add_argument("--width", type=int, help="残差の幅 (省略時は元と同じ)")
    parser.add_argument("--heads", type=int, help="頭の数 (省略時は頭の幅を元と同じにする数)")
    parser.add_argument("--ffn-width", dest="ffn_width", type=int, help="FFN の中間の幅 (省略時は元と同じ)")
    parser.add_argument("--seed", type=int, default=0, help="増えた部分の初期値の乱数の種")
    args = parser.parse_args(argv)
    try:
        # checkpoint の読み込みより先に出力先を確かめる。
        output_path = resolve_new_artifact(args.output)
        checkpoint = load_checkpoint(args.checkpoint)
        target_config = _target_config(checkpoint.model.config, args)
        model = expand_model(checkpoint.model, target_config, seed=args.seed)
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output = export_checkpoint(output_path, model, None, step=0, seed=args.seed)
    # 出力先・checkpoint・構成の誤りはどれも ValueError の派生。壊れた入力は torch.load と pickle が投げる。
    except (ValueError, OSError, RuntimeError, EOFError, TypeError, pickle.UnpicklingError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    print(json.dumps({
        "source": str(Path(args.checkpoint).resolve()), "output": str(output), "seed": args.seed,
        "source_model_config": checkpoint.model.config.to_dict(), "model_config": target_config.to_dict(),
    }, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
