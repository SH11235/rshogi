"""96 token を入力にする Transformer encoder。"""

from __future__ import annotations

from dataclasses import asdict, dataclass, replace
import math

import torch
from torch import nn
from torch.nn import functional

from . import token_features
from ._residual_conv import NormalizedConv, ResidualConvStage, SquareReadout
from .contract import (
    CONTEXT_POSITION,
    CONTEXT_WHITE_TO_MOVE,
    HAND_MAX_COUNTS,
    HAND_OFFSETS,
    OPPONENT_HAND_BASE,
    OWN_HAND_BASE,
    SQUARE_ID_MAX,
    INPUT_FORMAT,
    OPPONENT_HAND_POSITION,
    OWN_HAND_POSITION,
    POLICY_CHANNELS,
    POLICY_SIZE,
    SQUARE_COUNT,
    TOKEN_COUNT,
    VOCAB_SIZE,
)


# 学習だけで使い、配備する ONNX には出さない出力。
AUXILIARY_HEADS = ("opponent_policy_head", "moves_left_head", "game_end_head")
_OPTIONAL_FLAGS = (
    "packed_qkv", "qk_norm", "relative_position_bias", "rotary_position_2d", "soft_policy_head", *AUXILIARY_HEADS,
    "attack_features", "position_features", "move_geometry_bias", "hl_gauss",
    "value_mean_readout", "policy_hidden_layer", "smolgen", "gated_attention", "hand_token_pool",
    "hand_count_broadcast", "residual_depth_scaling", "smolgen_norm", "smolgen_shared_projection", "from_to_policy",
)
_OPTIONAL_INTS = ("ffn_depthwise_conv_kernel", "loop_steps", "input_conv_kernel", "nested_blocks", "residual_conv_blocks")
_SMOLGEN_SIZES = {"smolgen_channels": 4, "smolgen_hidden": 64, "smolgen_codes": 16}
_ARCH_DEFAULTS = {
    "ffn_activation": "gelu", "norm": "layernorm", "linear_bias": True, **_SMOLGEN_SIZES,
    "dense_activation": "gelu", "norm_placement": "pre", "norm_epsilon": 1e-5,
    "weight_init": "fan_in_uniform", "whole_board_channels": 0, "value_square_channels": 0,
}
MAX_DEPTHWISE_CONV_KERNEL = 17
MAX_INPUT_CONV_KERNEL = 9


@dataclass(frozen=True)
class ModelConfig:
    """モデルの大きさ。接続確認用の構成であり、強さや速度で選んだ値ではない。"""

    layers: int
    width: int
    heads: int
    ffn_width: int
    packed_qkv: bool = False
    qk_norm: bool = False
    relative_position_bias: bool = False
    rotary_position_2d: bool = False
    soft_policy_head: bool = False
    ffn_depthwise_conv_kernel: int = 0
    opponent_policy_head: bool = False
    moves_left_head: bool = False
    game_end_head: bool = False
    attack_features: bool = False
    position_features: bool = False
    move_geometry_bias: bool = False
    hl_gauss: bool = False
    loop_steps: int = 0
    value_mean_readout: bool = False
    policy_hidden_layer: bool = False
    input_conv_kernel: int = 0
    smolgen: bool = False
    gated_attention: bool = False
    nested_blocks: int = 0
    ffn_activation: str = "gelu"
    norm: str = "layernorm"
    linear_bias: bool = True
    ffn_only_layers: tuple[int, ...] = ()
    hand_token_pool: bool = False
    hand_count_broadcast: bool = False
    dense_activation: str = "gelu"
    norm_placement: str = "pre"
    norm_epsilon: float = 1e-5
    residual_depth_scaling: bool = False
    weight_init: str = "fan_in_uniform"
    whole_board_channels: int = 0
    smolgen_channels: int = 4
    smolgen_hidden: int = 64
    smolgen_codes: int = 16
    smolgen_norm: bool = False
    smolgen_shared_projection: bool = False
    value_square_channels: int = 0
    from_to_policy: bool = False
    residual_conv_blocks: int = 0

    @property
    def update_scale(self) -> float:
        return (2 * self.layers) ** -0.25 if self.residual_depth_scaling else 1.0

    @property
    def attention_width(self) -> int:
        """入れ子の内側を含めた attention の射影幅。"""
        return self.width // 2 if self.nested_blocks else self.width

    @property
    def encoder_tokens(self) -> int:
        if self.whole_board_channels or self.residual_conv_blocks:
            return SQUARE_COUNT
        return SQUARE_COUNT + 3 if self.hand_token_pool else TOKEN_COUNT

    def __post_init__(self) -> None:
        if type(self.residual_conv_blocks) is not int or self.residual_conv_blocks < 0:
            raise ValueError("residual_conv_blocks must be a non-negative integer")
        if type(self.layers) is not int or self.layers < 0 or (not self.layers and not self.residual_conv_blocks):
            raise ValueError("layers must be a positive integer unless residual_conv_blocks is enabled")
        for name in ("width", "heads", "ffn_width", *_SMOLGEN_SIZES):
            value = getattr(self, name)
            if type(value) is not int or value <= 0:
                raise ValueError(f"{name} must be a positive integer")
        if any(type(getattr(self, name)) is not bool for name in _OPTIONAL_FLAGS):
            raise ValueError(f"{', '.join(_OPTIONAL_FLAGS)} must be booleans")
        for name in ("whole_board_channels", "value_square_channels"):
            if type(getattr(self, name)) is not int or getattr(self, name) < 0:
                raise ValueError(f"{name} must be a nonnegative integer")
        if type(self.norm_epsilon) is not float or not 0 < self.norm_epsilon < 1:
            raise ValueError("norm_epsilon must be a float in (0, 1)")
        if self.norm_epsilon != 1e-5 and self.norm == "rmsnorm":
            raise ValueError("norm_epsilon requires layernorm")
        for name, choices in (
            ("ffn_activation", ("gelu", "swiglu", "mish")), ("dense_activation", ("gelu", "mish")),
            ("norm_placement", ("pre", "post")), ("weight_init", ("fan_in_uniform", "fan_avg")),
        ):
            if type(getattr(self, name)) is not str or getattr(self, name) not in choices:
                raise ValueError(f"{name} must be one of {choices}")
        if not self.smolgen and (self.smolgen_norm or self.smolgen_shared_projection or any(
            getattr(self, name) != size for name, size in _SMOLGEN_SIZES.items()
        )):
            raise ValueError("smolgen options require smolgen")
        if self.residual_depth_scaling and self.weight_init != "fan_avg":
            raise ValueError("residual_depth_scaling requires fan_avg")
        if (self.nested_blocks or self.loop_steps) and (
            self.norm_placement == "post" or self.residual_depth_scaling or self.smolgen_shared_projection
        ):
            raise ValueError("nested_blocks and loop_steps exclude post, residual_depth_scaling and smolgen_shared_projection")
        if self.whole_board_channels:
            for name in ("attack_features", "position_features", "hand_token_pool", "hand_count_broadcast",
                         "input_conv_kernel", "relative_position_bias", "rotary_position_2d", "move_geometry_bias",
                         "moves_left_head", "game_end_head", "nested_blocks", "loop_steps"):
                if getattr(self, name):
                    raise ValueError(f"whole_board_channels cannot be combined with {name}")
            if not (self.value_square_channels or self.value_mean_readout):
                raise ValueError("whole_board_channels requires value_square_channels or value_mean_readout")
        if self.value_square_channels and self.value_mean_readout:
            raise ValueError("value_square_channels cannot be combined with value_mean_readout")
        if self.from_to_policy and self.policy_hidden_layer:
            raise ValueError("from_to_policy cannot be combined with policy_hidden_layer")
        indices = self.ffn_only_layers
        if not isinstance(indices, (list, tuple)) or any(
            type(i) is not int or not 0 <= i < self.layers for i in indices
        ):
            raise ValueError("ffn_only_layers must contain integer indices in [0, layers)")
        if any(a >= b for a, b in zip(indices, indices[1:])):
            raise ValueError("ffn_only_layers must be strictly increasing")
        if indices and len(indices) == self.layers:
            raise ValueError("ffn_only_layers must leave at least one attention layer")
        object.__setattr__(self, "ffn_only_layers", tuple(indices))
        if self.residual_conv_blocks:
            if self.layers and self.residual_conv_blocks % self.layers:
                raise ValueError("residual_conv_blocks must be divisible by layers")
            for name in ("input_conv_kernel", "ffn_depthwise_conv_kernel", "hand_token_pool", "value_mean_readout",
                         "whole_board_channels", "value_square_channels", "nested_blocks", "loop_steps", "ffn_only_layers"):
                if getattr(self, name):
                    raise ValueError(f"residual_conv_blocks cannot be combined with {name}")
            if self.dense_activation != "gelu" and not (
                self.from_to_policy or self.policy_hidden_layer or self.moves_left_head or self.game_end_head
            ):
                raise ValueError("dense_activation requires a head with a configurable activation")
            if not self.layers:
                if self.heads != 1 or self.ffn_width != 1:
                    raise ValueError("layers=0 requires heads=1 and ffn_width=1")
                for name in ("packed_qkv", "qk_norm", "relative_position_bias", "rotary_position_2d",
                             "move_geometry_bias", "smolgen", "gated_attention", "ffn_activation", "norm",
                             "norm_placement", "norm_epsilon", "residual_depth_scaling"):
                    if getattr(self, name) != _ARCH_DEFAULTS.get(name, False):
                        raise ValueError(f"layers=0 cannot be combined with {name}")
        if indices and (self.nested_blocks or self.loop_steps):
            raise ValueError("ffn_only_layers cannot be combined with nested_blocks or loop_steps")
        if self.hand_token_pool:
            for name in ("relative_position_bias", "rotary_position_2d", "move_geometry_bias",
                         "smolgen", "nested_blocks", "loop_steps"):
                if getattr(self, name):
                    raise ValueError(f"hand_token_pool cannot be combined with {name}")
        if self.width % self.heads != 0:
            raise ValueError("width must be divisible by heads")
        if type(self.linear_bias) is not bool:
            raise ValueError("linear_bias must be boolean")
        if self.norm not in ("layernorm", "rmsnorm"):
            raise ValueError("norm must be layernorm or rmsnorm")
        if type(self.nested_blocks) is not int or self.nested_blocks not in (0, 2, 3):
            raise ValueError("nested_blocks must be 0, 2 or 3")
        if self.nested_blocks and (self.width % (2 * self.heads) or self.ffn_width % 2):
            raise ValueError("nested_blocks requires even FFN and per-head widths")
        if type(self.loop_steps) is not int or not 0 <= self.loop_steps <= 5 or (self.loop_steps and self.layers != 8):
            raise ValueError("loop_steps must be 0 (disabled) or 1..5 with layers=8")
        if self.move_geometry_bias and self.relative_position_bias:
            raise ValueError("choose either move_geometry_bias or relative_position_bias")
        kernel = self.ffn_depthwise_conv_kernel
        if type(kernel) is not int or kernel < 0 or kernel > MAX_DEPTHWISE_CONV_KERNEL or (kernel and kernel % 2 == 0):
            raise ValueError(
                f"ffn_depthwise_conv_kernel must be 0 (disabled) or an odd integer up to {MAX_DEPTHWISE_CONV_KERNEL}"
            )
        kernel = self.input_conv_kernel
        if type(kernel) is not int or kernel < 0 or kernel > MAX_INPUT_CONV_KERNEL or (kernel and kernel % 2 == 0):
            raise ValueError(f"input_conv_kernel must be 0 (disabled) or an odd integer up to {MAX_INPUT_CONV_KERNEL}")
        if self.rotary_position_2d and (self.attention_width // self.heads) % 4 != 0:
            raise ValueError("rotary_position_2d requires a head width divisible by 4")

    @property
    def input_format(self) -> str:
        """ONNX metadata に書く入力形式名。追加特徴が無ければ stm-tokens-v1。"""
        groups = [name for name, enabled in (("attacks", self.attack_features),
                                             ("position", self.position_features)) if enabled]
        return "-".join(["stm-tokens-v2", *groups]) if groups else INPUT_FORMAT

    @property
    def input_width(self) -> int:
        """学習時の入力の列数。局面全体の特徴では token の後ろに対局規則と手数の 3 列が付く。"""
        return TOKEN_COUNT + (token_features.CONTEXT_COLUMNS if self.position_features else 0)

    @property
    def row_width(self) -> int:
        """engine が ONNX へ渡す u8 の行の列数。"""
        return (
            TOKEN_COUNT
            + (token_features.POSITION_FEATURES if self.position_features else 0)
            + (token_features.SQUARE_BLOCK if self.attack_features else 0)
        )

    def to_dict(self) -> dict[str, float | int | bool | str | list[int]]:
        """checkpoint と ONNX metadata に入れる dict を返す。"""
        result = asdict(self)
        if self.ffn_only_layers:
            result["ffn_only_layers"] = list(self.ffn_only_layers)
        else:
            del result["ffn_only_layers"]
        for name in (*_OPTIONAL_FLAGS, *_OPTIONAL_INTS):
            if not result[name]:
                del result[name]
        for name, default in _ARCH_DEFAULTS.items():
            if result[name] == default:
                del result[name]
        return result

    def auxiliary_heads(self) -> tuple[str, ...]:
        """有効にした学習だけで使う補助の出力 (補助方策を除く)。"""
        return tuple(name for name in AUXILIARY_HEADS if getattr(self, name))

    @classmethod
    def from_dict(cls, raw: object) -> ModelConfig:
        """:meth:`to_dict` の出力から復元する。過不足のある key は拒否する。"""
        required = {"layers", "width", "heads", "ffn_width"}
        optional = (*_OPTIONAL_FLAGS, *_OPTIONAL_INTS, *_ARCH_DEFAULTS, "ffn_only_layers")
        if type(raw) is not dict or not required <= raw.keys() <= required | set(optional):
            raise ValueError(
                f"model config requires layers, width, heads, ffn_width with optional {', '.join(optional)}"
            )
        return cls(**raw)


INITIAL_CONFIG = ModelConfig(layers=4, width=128, heads=4, ffn_width=512)
TEST_CONFIG = ModelConfig(layers=2, width=32, heads=4, ffn_width=128)
NAMED_CONFIGS = {"initial": INITIAL_CONFIG, "test": TEST_CONFIG}
ATTENTION_BACKENDS = ("explicit", "sdpa")


GAME_END_OUTPUTS = 2


def _activation(name: str) -> nn.Module:
    return nn.Mish() if name == "mish" else nn.GELU()


def _context_head(config: ModelConfig, outputs: int) -> nn.Sequential:
    return nn.Sequential(
        nn.Linear(config.width, config.width, bias=config.linear_bias), _activation(config.dense_activation),
        nn.Linear(config.width, outputs, bias=config.linear_bias),
    )


def flatten_policy(per_square: torch.Tensor) -> torch.Tensor:
    """``[B, 81, 27]`` (マスごとの channel) を ``81 * channel + マス`` の ``[B, 2187]`` に並べる。"""
    return per_square.transpose(1, 2).reshape(-1, POLICY_SIZE)


def _rms_normalize(x: torch.Tensor, weight: torch.Tensor) -> torch.Tensor:
    widened = x.to(torch.promote_types(x.dtype, torch.float32))
    normalized = widened * torch.rsqrt(widened.square().mean(dim=-1, keepdim=True) + 1e-6)
    return (normalized * weight).to(x.dtype)


# 利いている駒の種類 28、利きの数の one-hot 2 × 6、当たり・取られる・両取り 3。
_SQUARE_INPUTS = 2 * token_features.PIECE_TYPES + 2 * (token_features.ATTACKS_MAX + 1) + 3


def _square_inputs(squares: torch.Tensor) -> torch.Tensor:
    """u8 のマスの特徴 ``[B, 81, 33]`` を射影する前の 0/1 の ``[B, 81, 43]`` に広げる。"""
    squares = squares.long()
    counts = torch.arange(token_features.ATTACKS_MAX + 1, device=squares.device)
    types = squares[..., :token_features.SQUARE_OWN_ATTACKS]
    own = squares[..., token_features.SQUARE_OWN_ATTACKS, None] == counts
    opponent = squares[..., token_features.SQUARE_OPPONENT_ATTACKS, None] == counts
    threats = squares[..., token_features.SQUARE_ATTACKED:]
    return torch.cat((types.float(), own.float(), opponent.float(), threats.float()), dim=-1)


def _position_inputs(position: torch.Tensor) -> torch.Tensor:
    """u8 の局面全体の特徴 ``[B, 6]`` を、点数は 27.5 点を 0 に、手数は引き分けの直前を 1 にそろえる。"""
    values = position.float()
    points = (values[:, 1:5] - 27.5) / 10.0
    plies = 1.0 - values[:, 5:6] / token_features.PLIES_TO_DRAW_MAX
    return torch.cat((values[:, :1], points, plies), dim=1)


BOARD_SIDE = 9
RELATIVE_POSITION_SPAN = 2 * BOARD_SIDE - 1
RELATIVE_POSITION_COUNT = RELATIVE_POSITION_SPAN**2


def _move_geometry() -> torch.Tensor:
    """盤上の移動と、持駒から打てる段への対応。駒の占有や二歩は考慮しない。"""
    squares = torch.arange(SQUARE_COUNT)
    file, rank = squares // 9, squares % 9
    dx = (file[None, :] - file[:, None]).abs()
    dy = rank[None, :] - rank[:, None]
    distance = torch.maximum(dx, dy.abs())
    masks = [
        (dx == 1) & (dy == -2), (dx == 1) & (dy == 2),
        (dx == dy.abs()) & (dx > 0), (dx == 0) ^ (dy == 0),
        (dx == 0) & (dy < 0), (dx == 0) & (dy > 0), distance == 1,
    ]
    geometry = torch.zeros(len(masks) + 14, TOKEN_COUNT, TOKEN_COUNT)
    geometry[:len(masks), :81, :81] = torch.stack(masks)
    for hand in range(14):
        allowed = (rank if hand < 7 else 8 - rank) >= (1, 1, 2, 0, 0, 0, 0)[hand % 7]
        geometry[len(masks) + hand, 81 + hand, :81] = allowed
        geometry[len(masks) + hand, :81, 81 + hand] = allowed
    return geometry.flatten(1)


def _relative_position_index() -> torch.Tensor:
    """token の組 ``[96 * 96]`` ごとの表の列。盤上どうし以外は表の末尾に足す 0 の列を指す。"""
    squares = torch.arange(SQUARE_COUNT)
    coordinates = torch.stack((squares // BOARD_SIDE, squares % BOARD_SIDE), dim=1)
    offsets = coordinates[:, None] - coordinates[None] + (BOARD_SIDE - 1)
    index = torch.full((TOKEN_COUNT, TOKEN_COUNT), RELATIVE_POSITION_COUNT)
    index[:SQUARE_COUNT, :SQUARE_COUNT] = offsets[..., 0] * RELATIVE_POSITION_SPAN + offsets[..., 1]
    return index.reshape(-1)


def _rotary_coordinates() -> torch.Tensor:
    """token ごとの ``(筋, 段)`` ``[96, 2]``。盤の中央を原点にし、持駒・手番の token は原点に置く。

    マス番号は ``9 * (筋 - 1) + (段 - 1)`` なので、商が筋、余りが段になる。
    """
    squares = torch.arange(SQUARE_COUNT)
    coordinates = torch.zeros(TOKEN_COUNT, 2)
    coordinates[:SQUARE_COUNT, 0] = (squares // BOARD_SIDE - BOARD_SIDE // 2).float()
    coordinates[:SQUARE_COUNT, 1] = (squares % BOARD_SIDE - BOARD_SIDE // 2).float()
    return coordinates


def _initial_rotary_frequencies(heads: int, head_width: int) -> torch.Tensor:
    """``[heads, head_width / 2, 2]`` の周波数。最後の軸は 0 が筋方向、1 が段方向。

    回転の組の半分は大きさが幾何級数の周波数を角度 ``phi`` の向きに、残り半分は直交する向きに置く。
    ``phi`` はヘッドごとに ``[0, pi/2)`` を等分し、乱数を使わない。
    """
    magnitudes = 10.0 ** (-torch.arange(0, head_width, 4, dtype=torch.float64) / head_width)
    directions = torch.arange(heads, dtype=torch.float64) * (math.pi / 2) / heads
    angles = torch.cat((directions[:, None].expand(-1, magnitudes.numel()),
                        directions[:, None].expand(-1, magnitudes.numel()) + math.pi / 2), dim=1)
    radii = torch.cat((magnitudes, magnitudes))
    return torch.stack((radii * torch.cos(angles), radii * torch.sin(angles)), dim=-1).float()


class _RMSNorm(nn.Module):
    def __init__(self, width: int) -> None:
        super().__init__()
        self.weight = nn.Parameter(torch.ones(width))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        return _rms_normalize(x, self.weight)


def _norm(config: ModelConfig) -> nn.Module:
    return _RMSNorm(config.width) if config.norm == "rmsnorm" else nn.LayerNorm(config.width, eps=config.norm_epsilon)


class _Smolgen(nn.Module):
    def __init__(
        self, width: int, heads: int, bias: bool, token_count: int = TOKEN_COUNT, *,
        channels: int = 4, hidden: int = 64, codes: int = 16, norm: bool = False,
        epsilon: float = 1e-5, shared: bool = False,
    ) -> None:
        super().__init__()
        self.heads = heads
        self.token_count = token_count
        self.codes = codes
        self.compress = nn.Linear(width, channels, bias=False)
        self.hidden = nn.Linear(token_count * channels, hidden, bias=bias)
        self.hidden_norm = nn.LayerNorm(hidden, eps=epsilon) if norm else None
        self.generate = nn.Linear(hidden, heads * codes, bias=bias)
        self.generate_norm = nn.LayerNorm(heads * codes, eps=epsilon) if norm else None
        self.project = None if shared else nn.Linear(codes, token_count ** 2, bias=False)
        if self.project is not None:
            nn.init.zeros_(self.project.weight)

    def forward(self, x: torch.Tensor, projection: nn.Linear | None = None) -> torch.Tensor:
        return self.from_compressed(self.compress(x), projection)

    def from_compressed(self, compressed: torch.Tensor, projection: nn.Linear | None) -> torch.Tensor:
        flat = compressed.reshape(-1, self.hidden.in_features)
        hidden = functional.silu(self.hidden(flat))
        if self.hidden_norm is not None:
            hidden = self.hidden_norm(hidden)
        codes = functional.silu(self.generate(hidden))
        if self.generate_norm is not None:
            codes = self.generate_norm(codes)
        project = self.project if projection is None else projection
        return project(codes.reshape(-1, self.heads, self.codes)).reshape(
            -1, self.heads, self.token_count, self.token_count,
        )


class SelfAttention(nn.Module):
    """全 token 間の双方向 multi-head attention。

    ``qk_norm`` では内積の前に Q と K をヘッドごとに RMS で割り、ヘッド間で共有する重みを掛ける。
    ``relative_position_bias`` では盤上の 2 マスの筋の差・段の差で引くヘッドごとの学習する値を
    softmax 前のスコアに足す。持駒・手番の token との組には足さない。
    ``rotary_position_2d`` では Q と K の次元の組を、マスの (筋, 段) と学習する周波数の内積の角度だけ
    回す。持駒・手番の token は回さない (盤の中央と同じ扱い)。
    """

    def __init__(
        self, width: int, heads: int, attention_backend: str = "explicit", qk_norm: bool = False,
        relative_position_bias: bool = False, rotary_position_2d: bool = False, move_geometry_bias: bool = False,
        linear_bias: bool = True, token_count: int = TOKEN_COUNT,
    ) -> None:
        super().__init__()
        if attention_backend not in ATTENTION_BACKENDS:
            raise ValueError(f"attention_backend must be one of {ATTENTION_BACKENDS}")
        self.attention_backend = attention_backend
        self.token_count = token_count
        self.heads = heads
        self.head_width = width // heads
        self.scale = self.head_width**-0.5
        self.query = nn.Linear(width, width, bias=linear_bias)
        self.key = nn.Linear(width, width, bias=linear_bias)
        self.value = nn.Linear(width, width, bias=linear_bias)
        self.output = nn.Linear(width, width, bias=linear_bias)
        self.smolgen: _Smolgen | None = None
        self.gate: nn.Linear | None = None
        self.qkv: nn.Linear | None = None
        self.query_norm_weight = nn.Parameter(torch.ones(self.head_width)) if qk_norm else None
        self.key_norm_weight = nn.Parameter(torch.ones(self.head_width)) if qk_norm else None
        self.relative_position_bias_table: nn.Parameter | None = None
        if move_geometry_bias:
            geometry = _move_geometry().view(-1, TOKEN_COUNT, TOKEN_COUNT)
            if token_count == SQUARE_COUNT:
                geometry = geometry[:7]
            self.register_buffer("geometry", geometry[:, :token_count, :token_count].flatten(1), persistent=False)
            self.relative_position_bias_table = nn.Parameter(torch.zeros(heads, self.geometry.size(0)))
        elif relative_position_bias:
            self.relative_position_bias_table = nn.Parameter(torch.empty(heads, RELATIVE_POSITION_COUNT))
            nn.init.trunc_normal_(self.relative_position_bias_table, std=0.02)
            index = _relative_position_index().view(TOKEN_COUNT, TOKEN_COUNT)
            self.register_buffer("relative_position_index", index[:token_count, :token_count].reshape(-1), persistent=False)
        self.rotary_frequencies: nn.Parameter | None = None
        if rotary_position_2d:
            self.rotary_frequencies = nn.Parameter(_initial_rotary_frequencies(heads, self.head_width))
            self.register_buffer("rotary_coordinates", _rotary_coordinates()[:token_count], persistent=False)

    def rotary_angles(self) -> torch.Tensor:
        """``[heads, token_count, head_width / 2]`` の回転角。autocast でも FP32 のまま計算する。"""
        frequencies = self.rotary_frequencies.float()
        files = self.rotary_coordinates[:, 0, None]
        ranks = self.rotary_coordinates[:, 1, None]
        return files * frequencies[:, None, :, 0] + ranks * frequencies[:, None, :, 1]

    def _rotate(self, x: torch.Tensor, cos: torch.Tensor, sin: torch.Tensor) -> torch.Tensor:
        half = self.head_width // 2
        first, second = x[..., :half], x[..., half:]
        return torch.cat((first * cos - second * sin, first * sin + second * cos), dim=-1)

    def relative_position_bias(self) -> torch.Tensor:
        """スコアに足す ``[heads, token_count, token_count]``。"""
        table = self.relative_position_bias_table
        if hasattr(self, "geometry"):
            return (table @ self.geometry).view(self.heads, self.token_count, self.token_count)
        padded = torch.cat((table, table.new_zeros(self.heads, 1)), dim=1)
        return padded[:, self.relative_position_index].view(self.heads, self.token_count, self.token_count)

    def normalize_packed(self, packed: torch.Tensor) -> torch.Tensor:
        """連結した ``[B, T, 3 * width]`` の射影のうち Q と K を正規化する。"""
        if self.query_norm_weight is None:
            return packed
        parts = packed.view(-1, self.token_count, 3, self.heads, self.head_width)
        weight = torch.stack((self.query_norm_weight, self.key_norm_weight)).unsqueeze(1)
        normalized = _rms_normalize(parts[:, :, :2], weight)
        return torch.cat((normalized, parts[:, :, 2:]), dim=2).view(-1, self.token_count, 3 * self.heads * self.head_width)

    def rotate_packed(self, packed: torch.Tensor) -> torch.Tensor:
        """連結した射影の Q と K を回転し、V はそのまま返す。"""
        if self.rotary_frequencies is None:
            return packed
        parts = packed.view(-1, self.token_count, 3, self.heads, self.head_width)
        angles = self.rotary_angles()
        cos = angles.cos().to(packed.dtype).transpose(0, 1).unsqueeze(1)
        sin = angles.sin().to(packed.dtype).transpose(0, 1).unsqueeze(1)
        rotated = self._rotate(parts[:, :, :2], cos, sin)
        return torch.cat((rotated, parts[:, :, 2:]), dim=2).view(packed.shape)

    def pack_qkv(self) -> None:
        projections = (self.query, self.key, self.value)
        width = self.query.in_features
        bias = self.query.bias is not None
        packed = nn.Linear(width, 3 * width, bias=bias, device="meta")
        packed.weight = nn.Parameter(torch.cat([layer.weight.detach() for layer in projections]))
        if bias:
            packed.bias = nn.Parameter(torch.cat([layer.bias.detach() for layer in projections]))
        self.qkv = packed
        del self.query, self.key, self.value

    def _split_heads(self, x: torch.Tensor) -> torch.Tensor:
        # batch 軸だけを -1 にすると、export した graph に動的な shape 計算が入らない。
        return x.view(-1, self.token_count, self.heads, self.head_width).transpose(1, 2)

    def joint_projection(self, x: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        """学習時だけ QKV と smolgen の圧縮をまとめ、更新する重みは分けたままにする。"""
        qkv = self.qkv
        compress = self.smolgen.compress
        # BF16 の行列積と次のタイル読み出しのために行の長さを 16 要素に揃える。
        padding = -(qkv.out_features + compress.out_features) % 16
        weight = functional.pad(torch.cat((qkv.weight, compress.weight)), (0, 0, 0, padding))
        bias = qkv.bias
        if bias is not None:
            bias = functional.pad(bias, (0, compress.out_features + padding))
        result = functional.linear(x, weight, bias)
        packed, compressed, _ = result.split((qkv.out_features, compress.out_features, padding), dim=-1)
        return packed, compressed.contiguous()

    def forward(self, x: torch.Tensor, projection: nn.Linear | None = None, *,
                fuse_smolgen_projection: bool = False) -> torch.Tensor:
        if fuse_smolgen_projection:
            packed, compressed = self.joint_projection(x)
            projections = self.normalize_packed(packed).chunk(3, dim=-1)
        elif self.qkv is None:
            projections = self.query(x), self.key(x), self.value(x)
        else:
            projections = self.normalize_packed(self.qkv(x)).chunk(3, dim=-1)
        query, key, value = (self._split_heads(projected) for projected in projections)
        if self.qkv is None and self.query_norm_weight is not None:
            query = _rms_normalize(query, self.query_norm_weight)
            key = _rms_normalize(key, self.key_norm_weight)
        if self.rotary_frequencies is not None:
            angles = self.rotary_angles()
            cos, sin = angles.cos().to(query.dtype), angles.sin().to(query.dtype)
            query, key = self._rotate(query, cos, sin), self._rotate(key, cos, sin)
        bias = None
        if self.relative_position_bias_table is not None:
            bias = self.relative_position_bias().to(query.dtype)
        if self.smolgen is not None:
            dynamic = (self.smolgen.from_compressed(compressed, projection) if fuse_smolgen_projection
                       else self.smolgen(x, projection)).to(query.dtype)
            bias = dynamic if bias is None else bias + dynamic
        # 配備 graph は実行方式に依存させず、標準 MatMul / Softmax の ONNX 契約を保つ。
        if self.attention_backend == "sdpa" and not torch.jit.is_tracing():
            attended = functional.scaled_dot_product_attention(
                query, key, value, attn_mask=bias, dropout_p=0.0, is_causal=False, scale=self.scale
            )
        else:
            scores = torch.matmul(query, key.transpose(-2, -1)) * self.scale
            if bias is not None:
                scores = scores + bias
            weights = torch.softmax(scores, dim=-1)
            attended = torch.matmul(weights, value)
        mixed = attended.transpose(1, 2)
        mixed = mixed.reshape(-1, self.token_count, self.heads * self.head_width)
        if self.gate is not None:
            mixed = mixed * torch.sigmoid(self.gate(x))
        return self.output(mixed)


class FeedForward(nn.Module):
    """位置ごとの 2 層 MLP。

    ``depthwise_conv_kernel`` が正なら、活性化の後の中間層を 9×9 の盤に並べて channel ごとの畳み込みを
    掛けてから射影する。盤の外は 0 で埋め、持駒・手番の token の中間層はそのまま通す。
    畳み込みは恒等写像から始め、有効にした直後の出力が畳み込みの無い MLP と同じになるようにする。
    """

    def __init__(self, width: int, ffn_width: int, depthwise_conv_kernel: int = 0, *, bias: bool = True,
                 activation: str = "gelu") -> None:
        """SwiGLU は up と gate の両方に ffn_width をそのまま使う。"""
        super().__init__()
        self.expand = nn.Linear(width, ffn_width, bias=bias)
        self.gate: nn.Linear | None = None
        self.activation = _activation(activation)
        # 乱数を使わずに作り、他の重みの初期値を畳み込みの無い構成と同じに保つ。
        self.board_conv_weight: nn.Parameter | None = None
        if depthwise_conv_kernel:
            weight = torch.zeros(ffn_width, 1, depthwise_conv_kernel, depthwise_conv_kernel)
            weight[:, 0, depthwise_conv_kernel // 2, depthwise_conv_kernel // 2] = 1.0
            self.board_conv_weight = nn.Parameter(weight)
        self.project = nn.Linear(ffn_width, width, bias=bias)

    def _mix_board(self, hidden: torch.Tensor) -> torch.Tensor:
        weight = self.board_conv_weight
        channels = weight.shape[0]
        board = hidden[:, :SQUARE_COUNT].reshape(-1, BOARD_SIDE, BOARD_SIDE, channels).permute(0, 3, 1, 2)
        mixed = functional.conv2d(board, weight, padding=weight.shape[-1] // 2, groups=channels)
        mixed = mixed.permute(0, 2, 3, 1).reshape(-1, SQUARE_COUNT, channels)
        return torch.cat((mixed, hidden[:, SQUARE_COUNT:]), dim=1)

    def forward(self, x: torch.Tensor | tuple[torch.Tensor, torch.Tensor]) -> torch.Tensor:
        inputs, gate_inputs = x if isinstance(x, tuple) else (x, x)
        up = self.expand(inputs)
        hidden = self.activation(up) if self.gate is None else functional.silu(self.gate(gate_inputs)) * up
        if self.board_conv_weight is not None:
            hidden = self._mix_board(hidden)
        return self.project(hidden)


class InputConv(nn.Module):
    """埋め込みのマス token を 9×9 に並べ、全 channel の畳み込み (bias なし、盤の外は 0) を残差として足す。

    重みは 0 から始めて有効にした直後の出力を畳み込みの無い構成と同じにし、乱数を使わないので他の重みの初期値も変えない。
    持駒・手番の token はそのまま通す。
    """

    def __init__(self, width: int, kernel: int) -> None:
        super().__init__()
        self.weight = nn.Parameter(torch.zeros(width, width, kernel, kernel))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        channels = self.weight.shape[0]
        board = x[:, :SQUARE_COUNT].reshape(-1, BOARD_SIDE, BOARD_SIDE, channels).permute(0, 3, 1, 2)
        mixed = functional.conv2d(board, self.weight, padding=self.weight.shape[-1] // 2)
        mixed = mixed.permute(0, 2, 3, 1).reshape(-1, SQUARE_COUNT, channels)
        return x + functional.pad(mixed, (0, 0, 0, TOKEN_COUNT - SQUARE_COUNT))


class EncoderBlock(nn.Module):
    """Attention と FFN の残差ブロック。"""

    def __init__(
        self, config: ModelConfig, attention_backend: str = "explicit", *, defer_options: bool = False,
        ffn_only: bool = False,
    ) -> None:
        super().__init__()
        self.post_norm = config.norm_placement == "post"
        self.update_scale = config.update_scale
        self.attention_norm = None if ffn_only else _norm(config)
        self.attention = None if ffn_only else SelfAttention(
            config.width, config.heads, attention_backend, config.qk_norm, config.relative_position_bias,
            config.rotary_position_2d, config.move_geometry_bias, config.linear_bias, config.encoder_tokens,
        )
        self.ffn_norm = _norm(config)
        self.ffn = FeedForward(config.width, config.ffn_width, config.ffn_depthwise_conv_kernel,
                               bias=config.linear_bias, activation=config.ffn_activation)
        if not defer_options:
            self._init_options(config)

    def _init_options(self, config: ModelConfig) -> None:
        width = self.ffn.expand.in_features
        if config.ffn_activation == "swiglu":
            self.ffn.gate = nn.Linear(width, self.ffn.expand.out_features, bias=config.linear_bias)
        if self.attention is None:
            return
        if config.smolgen:
            self.attention.smolgen = _Smolgen(
                width, config.heads, config.linear_bias, token_count=self.attention.token_count,
                channels=config.smolgen_channels, hidden=config.smolgen_hidden, codes=config.smolgen_codes,
                norm=config.smolgen_norm, epsilon=config.norm_epsilon, shared=config.smolgen_shared_projection,
            )
        if config.gated_attention:
            self.attention.gate = nn.Linear(width, width, bias=config.linear_bias)

    def forward(self, x: torch.Tensor, projection: nn.Linear | None = None) -> torch.Tensor:
        if self.attention is not None:
            update = self.attention(x if self.post_norm else self.attention_norm(x), projection)
            x = x + _scaled(update, self.update_scale)
            if self.post_norm:
                x = self.attention_norm(x)
        update = self.ffn(x if self.post_norm else self.ffn_norm(x))
        x = x + _scaled(update, self.update_scale)
        return self.ffn_norm(x) if self.post_norm else x


def _scaled(x: torch.Tensor, scale: float) -> torch.Tensor:
    return x if scale == 1 else x * scale


class _NestedBlock(nn.Module):
    def __init__(self, config: ModelConfig, attention_backend: str) -> None:
        super().__init__()
        inner = replace(config, width=config.width // 2, ffn_width=config.ffn_width // 2, nested_blocks=0)
        self.down_norm = _norm(config)
        self.down = nn.Linear(config.width, inner.width, bias=config.linear_bias)
        self.inner = nn.Sequential(*(
            EncoderBlock(inner, attention_backend, defer_options=True) for _ in range(config.nested_blocks)
        ))
        self.up_norm = _norm(inner)
        self.up = nn.Linear(inner.width, config.width, bias=config.linear_bias)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        hidden = self.inner(self.down(self.down_norm(x)))
        return x + self.up(self.up_norm(hidden))


_HAND_FEATURES = 2 * sum(HAND_MAX_COUNTS)


class _HandCounts(nn.Module):
    def __init__(self) -> None:
        super().__init__()
        positions, thresholds = [], []
        for start, base in ((OWN_HAND_POSITION, OWN_HAND_BASE), (OPPONENT_HAND_POSITION, OPPONENT_HAND_BASE)):
            for i, (limit, offset) in enumerate(zip(HAND_MAX_COUNTS, HAND_OFFSETS, strict=True)):
                positions.extend([start + i] * limit)
                thresholds.extend(range(base + offset, base + offset + limit))
        self.register_buffer("hand_positions", torch.tensor(positions), persistent=False)
        self.register_buffer("hand_thresholds", torch.tensor(thresholds), persistent=False)

    def forward(self, tokens: torch.Tensor, dtype: torch.dtype) -> torch.Tensor:
        return (tokens.index_select(1, self.hand_positions) > self.hand_thresholds).to(dtype)


class _WholeBoardEmbedding(nn.Module):
    def __init__(self, config: ModelConfig) -> None:
        super().__init__()
        self.channels = config.whole_board_channels
        self.update_scale = config.update_scale
        self.register_buffer("piece_table", functional.pad(torch.eye(SQUARE_ID_MAX), (0, 0, 1, 0)), persistent=False)
        self.register_buffer("ones", torch.ones(1, SQUARE_COUNT, 1), persistent=False)
        self.dense = nn.Linear(
            SQUARE_COUNT * SQUARE_ID_MAX + _HAND_FEATURES, SQUARE_COUNT * self.channels, bias=config.linear_bias,
        )
        self.square = nn.Linear(SQUARE_ID_MAX + _HAND_FEATURES + 1 + self.channels, config.width, bias=config.linear_bias)
        self.activation = _activation(config.dense_activation)
        self.norm = _norm(config)
        self.mult_gate = nn.Parameter(torch.ones(SQUARE_COUNT, config.width))
        self.add_gate = nn.Parameter(torch.zeros(SQUARE_COUNT, config.width))
        self.ffn = FeedForward(config.width, config.ffn_width, bias=config.linear_bias, activation=config.ffn_activation)
        if config.ffn_activation == "swiglu":
            self.ffn.gate = nn.Linear(config.width, config.ffn_width, bias=config.linear_bias)
        self.ffn_norm = _norm(config)

    def forward(self, tokens: torch.Tensor, hand: torch.Tensor) -> torch.Tensor:
        pieces = self.piece_table[tokens[:, :SQUARE_COUNT]]
        turn = (tokens[:, CONTEXT_POSITION:CONTEXT_POSITION + 1] == CONTEXT_WHITE_TO_MOVE).to(hand.dtype)
        dense = self.dense(torch.cat((pieces.flatten(1), hand), dim=1)).reshape(-1, SQUARE_COUNT, self.channels)
        context = torch.cat((hand, turn), dim=1)[:, None] * self.ones
        x = self.norm(self.activation(self.square(torch.cat((pieces, context, dense), dim=-1))))
        x = x * self.mult_gate.relu() + self.add_gate
        return self.ffn_norm(x + _scaled(self.ffn(x), self.update_scale))


class FromToPolicyHead(nn.Module):
    """移動元と移動先の内積を方向別の方策に写す。"""

    def __init__(self, config: ModelConfig) -> None:
        super().__init__()
        self.scale = config.width ** -0.5
        self.embed = nn.Linear(config.width, config.width, bias=config.linear_bias)
        self.activation = _activation(config.dense_activation)
        self.query = nn.Linear(config.width, config.width, bias=config.linear_bias)
        self.key = nn.Linear(config.width, config.width, bias=config.linear_bias)
        self.promotion = nn.Linear(config.width, 10, bias=False)
        self.drop = None if config.encoder_tokens == TOKEN_COUNT else nn.Linear(config.width, 7, bias=False)
        directions = ((0, -1), (-1, -1), (1, -1), (-1, 0), (1, 0),
                      (0, 1), (-1, 1), (1, 1), (-1, -2), (1, -2))
        dest = torch.arange(SQUARE_COUNT)[:, None]
        distance = torch.arange(1, BOARD_SIDE)
        rays = []
        for dx, dy in directions:
            file = dest // BOARD_SIDE + dx * distance
            rank = dest % BOARD_SIDE - dy * distance
            valid = (file >= 0) & (file < BOARD_SIDE) & (rank >= 0) & (rank < BOARD_SIDE)
            if dy == -2:
                valid &= distance == 1
            rays.append(torch.where(valid, file * BOARD_SIDE + rank, SQUARE_COUNT))
        ray = torch.stack(rays)
        pair = (ray * SQUARE_COUNT + dest).clamp_max(SQUARE_COUNT ** 2)
        self.register_buffer("ray", ray, persistent=False)
        self.register_buffer("pair", pair, persistent=False)
        self.register_buffer("preceding", torch.ones(8, 8).triu(1), persistent=False)

    def _direction_scores(self, scores: torch.Tensor, tokens: torch.Tensor) -> torch.Tensor:
        occupied = (tokens[:, :SQUARE_COUNT] != 0).to(scores.dtype)
        occupied = torch.cat((occupied, torch.zeros_like(occupied[:, :1])), dim=1)
        occupied = occupied.index_select(1, self.ray.flatten()).reshape(-1, 10, SQUARE_COUNT, 8)
        first = occupied * ((occupied @ self.preceding.to(scores.dtype)) == 0)
        flat = scores.reshape(-1, SQUARE_COUNT ** 2)
        padded = torch.cat((flat, torch.zeros_like(flat[:, :1])), dim=1)
        candidates = padded.index_select(1, self.pair.flatten()).reshape(-1, 10, SQUARE_COUNT, 8)
        return (first * candidates).sum(dim=-1)

    def forward(self, x: torch.Tensor, tokens: torch.Tensor) -> torch.Tensor:
        end = OPPONENT_HAND_POSITION if self.drop is None else SQUARE_COUNT
        embedded = self.activation(self.embed(x[:, :end]))
        key = self.key(embedded[:, :SQUARE_COUNT])
        scores = (self.query(embedded) @ key.transpose(1, 2)) * self.scale
        moves = self._direction_scores(scores[:, :SQUARE_COUNT], tokens)
        promoted = moves + self.promotion(key).transpose(1, 2)
        drops = scores[:, SQUARE_COUNT:] if self.drop is None else self.drop(key).transpose(1, 2)
        return torch.cat((moves, promoted, drops), dim=1).reshape(-1, POLICY_SIZE)


class SquareTransformer(nn.Module):
    """token 列から policy logit と value logit を出す。

    既定では policy はマス token 0..80 に共有の線形層を掛け、value は最後の token (元の手番) から読む。
    残差畳み込みでは value を全マスの射影を並べたベクトルから読む。
    ``value_mean_readout`` では value を encoder の全 token の平均から読む。``policy_hidden_layer`` では policy の
    線形層の前に幅を保つ線形層と活性化を挟む。``input_conv_kernel`` が正なら、埋め込みの後のマス token を
    9×9 に並べた全 channel の畳み込みを残差として足す (重みは 0 から始め、持駒・手番の token は通さない)。
    """

    def __init__(self, config: ModelConfig, *, attention_backend: str = "explicit") -> None:
        super().__init__()
        self.config = config
        self.attention_backend = attention_backend
        self.whole_board_embedding = None
        self.hand_counts = _HandCounts() if config.whole_board_channels or config.hand_count_broadcast else None
        if config.whole_board_channels:
            self.token_embedding = self.position_embedding = None
            self.whole_board_embedding = _WholeBoardEmbedding(config)
        else:
            self.token_embedding = nn.Embedding(VOCAB_SIZE, config.width)
            self.position_embedding = nn.Parameter(torch.empty(TOKEN_COUNT, config.width))
        self.blocks = nn.ModuleList()
        groups = max(1, config.layers)
        for i in range(groups):
            if config.residual_conv_blocks:
                self.blocks.append(ResidualConvStage(config.width, config.residual_conv_blocks // groups, stem=i == 0))
            if config.layers:
                self.blocks.append(_NestedBlock(config, attention_backend) if config.nested_blocks else EncoderBlock(
                    config, attention_backend, defer_options=True, ffn_only=i in config.ffn_only_layers,
                ))
        if not config.layers:
            self.final_norm = nn.Identity()
        else:
            self.final_norm = _norm(config) if config.norm_placement == "pre" else None
        self.policy_head = (FromToPolicyHead(config) if config.from_to_policy else
                            nn.Linear(config.width, POLICY_CHANNELS, bias=config.linear_bias))
        outputs = 81 if config.hl_gauss else 1
        if config.residual_conv_blocks:
            self.value_head = nn.Sequential(
                SquareReadout(config.width),
                nn.Linear(POLICY_SIZE, 256, bias=config.linear_bias),
                nn.ReLU(),
                nn.Linear(256, outputs, bias=config.linear_bias),
            )
        elif config.value_square_channels:
            self.value_head = nn.Sequential(
                nn.Linear(config.width, config.value_square_channels, bias=config.linear_bias),
                _activation(config.dense_activation), nn.Flatten(),
                nn.Linear(SQUARE_COUNT * config.value_square_channels, 128, bias=config.linear_bias),
                _activation(config.dense_activation), nn.Linear(128, outputs, bias=config.linear_bias),
            )
        else:
            self.value_head = _context_head(config, outputs)
        if config.loop_steps:
            self.step_embedding = nn.Parameter(torch.empty(5, config.width))
            nn.init.normal_(self.step_embedding, std=0.02)
        if self.token_embedding is not None:
            nn.init.normal_(self.token_embedding.weight, std=0.02)
            nn.init.normal_(self.position_embedding, std=0.02)
        if config.packed_qkv:
            for attention in self._attentions():
                attention.pack_qkv()

        self.soft_policy_head = nn.Linear(config.width, POLICY_CHANNELS, bias=config.linear_bias) if config.soft_policy_head else None
        # 補助の出力は主の重みの後に作り、無効のときの初期値と state_dict を変えない。
        self.opponent_policy_head = (
            nn.Linear(config.width, POLICY_CHANNELS, bias=config.linear_bias) if config.opponent_policy_head else None
        )
        self.moves_left_head = _context_head(config, 1) if config.moves_left_head else None
        self.game_end_head = _context_head(config, GAME_END_OUTPUTS) if config.game_end_head else None
        # 0 から始め、有効にした直後の出力を追加特徴の無い構成と同じにする。
        self.square_feature_projection: nn.Linear | None = None
        if config.attack_features:
            self.square_feature_projection = nn.Linear(_SQUARE_INPUTS, config.width, bias=False)
            nn.init.zeros_(self.square_feature_projection.weight)
        self.position_feature_projection: nn.Linear | None = None
        if config.position_features:
            self.position_feature_projection = nn.Linear(token_features.POSITION_FEATURES, config.width, bias=False)
            nn.init.zeros_(self.position_feature_projection.weight)
        if config.attack_features or config.position_features:
            # 利きの表は device に 1 回だけ置く。重みではないので state_dict に入れない。
            reach, between = token_features.tables()
            self.register_buffer("feature_reach", reach.clone(), persistent=False)
            self.register_buffer("feature_between", between.clone(), persistent=False)
        # 既存の重みの後に作り、無効のときの初期値と state_dict を変えない。
        self.policy_hidden = (
            nn.Sequential(nn.Linear(config.width, config.width, bias=config.linear_bias), _activation(config.dense_activation))
            if config.policy_hidden_layer else None
        )
        self.input_conv = InputConv(config.width, config.input_conv_kernel) if config.input_conv_kernel else None

        # 追加の射影で既存の重みの乱数列をずらさない。
        for block in self._encoders():
            block._init_options(config)

        self.smolgen_projection = None
        if config.smolgen_shared_projection:
            self.smolgen_projection = nn.Linear(config.smolgen_codes, config.encoder_tokens ** 2, bias=False)
            nn.init.zeros_(self.smolgen_projection.weight)
        if config.weight_init == "fan_avg":
            self._initialize_fan_avg()
        self.hand_feature_projection = None
        if config.hand_count_broadcast:
            self.hand_feature_projection = nn.Linear(_HAND_FEATURES, config.width, bias=False)
            nn.init.zeros_(self.hand_feature_projection.weight)
            mask = (torch.arange(TOKEN_COUNT) < SQUARE_COUNT).float().view(1, TOKEN_COUNT, 1)
            self.register_buffer("square_mask", mask, persistent=False)

    @torch.no_grad()
    def _initialize_fan_avg(self) -> None:
        beta = (8 * self.config.layers) ** -0.25 if self.config.residual_depth_scaling else 1.0

        def normal(weight, factor=1.0):
            std = math.sqrt(factor * 2 / sum(weight.shape)) / 0.87962566
            nn.init.trunc_normal_(weight, std=std, a=-2 * std, b=2 * std)

        uniform = {self.smolgen_projection}
        if self.whole_board_embedding is not None:
            uniform.add(self.whole_board_embedding.dense)
        scaled = set()
        projections = set()
        for module in self.modules():
            if isinstance(module, _Smolgen):
                uniform.update(module.children())
            elif isinstance(module, FeedForward):
                scaled.update((module.expand, module.gate, module.project))
            elif isinstance(module, SelfAttention):
                scaled.add(module.output)
                if module.qkv is None:
                    layers = (module.query, module.key, module.value)
                    projections.update(layers)
                    weights = [layer.weight for layer in layers]
                else:
                    projections.add(module.qkv)
                    weights = module.qkv.weight.chunk(3)
                for weight, factor in zip(weights, (1.0, 1.0, beta), strict=True):
                    normal(weight, factor)
        for layer in self.modules():
            if isinstance(layer, SquareReadout):
                normal(layer.weight)
                continue
            if not isinstance(layer, nn.Linear) or layer in (self.square_feature_projection, self.position_feature_projection):
                continue
            if layer.bias is not None:
                nn.init.zeros_(layer.bias)
            if layer in uniform:
                nn.init.xavier_uniform_(layer.weight)
            elif layer not in projections:
                normal(layer.weight, beta if layer in scaled else 1.0)

    def _encoders(self):
        for block in self.blocks:
            if isinstance(block, _NestedBlock):
                yield from block.inner
            elif isinstance(block, EncoderBlock):
                yield block

    def _attentions(self):
        return (block.attention for block in self._encoders() if block.attention is not None)

    def _embed(self, tokens: torch.Tensor) -> torch.Tensor:
        if not torch.jit.is_tracing():
            if tokens.dtype != torch.int64:
                raise ValueError("tokens must be int64")
            width = self.config.input_width
            if tokens.dim() != 2 or tokens.shape[1] != width:
                raise ValueError(f"tokens must have shape [B, {width}]")
        if self.whole_board_embedding is not None:
            hand = self.hand_counts(tokens, self.whole_board_embedding.dense.weight.dtype)
            return self.whole_board_embedding(tokens, hand)
        if not (self.config.attack_features or self.config.position_features):
            return self._finish_embedding(self.token_embedding(tokens) + self.position_embedding, tokens)
        position = squares = None
        with torch.no_grad(), torch.autocast(tokens.device.type, enabled=False):
            board = tokens[:, :TOKEN_COUNT]
            attacks = token_features.attack_matrix(
                board[:, :SQUARE_COUNT], (self.feature_reach, self.feature_between),
            )
            if self.config.position_features:
                position = token_features.position_features(board, tokens[:, TOKEN_COUNT:], attacks)
            if self.config.attack_features:
                squares = token_features.square_features(board, attacks)
        return self._finish_embedding(self._embed_features(tokens[:, :TOKEN_COUNT], position, squares), tokens)

    def _finish_embedding(self, x: torch.Tensor, tokens: torch.Tensor) -> torch.Tensor:
        if self.hand_feature_projection is not None:
            counts = self.hand_counts(tokens, self.hand_feature_projection.weight.dtype)
            x = x + self.hand_feature_projection(counts)[:, None] * self.square_mask
        if self.config.residual_conv_blocks:
            return x[:, :SQUARE_COUNT] + x[:, SQUARE_COUNT:].sum(dim=1, keepdim=True)
        if self.input_conv is not None:
            x = self.input_conv(x)
        if not self.config.hand_token_pool:
            return x
        own = x[:, OWN_HAND_POSITION:OPPONENT_HAND_POSITION].sum(dim=1, keepdim=True)
        opponent = x[:, OPPONENT_HAND_POSITION:CONTEXT_POSITION].sum(dim=1, keepdim=True)
        return torch.cat((x[:, :SQUARE_COUNT], own, opponent, x[:, CONTEXT_POSITION:]), dim=1)

    def _embed_features(
        self, tokens: torch.Tensor, position: torch.Tensor | None, squares: torch.Tensor | None
    ) -> torch.Tensor:
        x = self.token_embedding(tokens) + self.position_embedding
        dtype = self.token_embedding.weight.dtype
        if squares is not None:
            board = self.square_feature_projection(_square_inputs(squares).to(dtype))
            x = x + functional.pad(board, (0, 0, 0, TOKEN_COUNT - SQUARE_COUNT))
        if position is not None:
            context = self.position_feature_projection(_position_inputs(position).to(dtype))
            x = x + functional.pad(context[:, None], (0, 0, CONTEXT_POSITION, TOKEN_COUNT - CONTEXT_POSITION - 1))
        return x

    def forward_rows(self, rows: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        """engine と同じ u8 の行 ``[B, row_width]`` から policy logit と value logit を返す。"""
        tokens = rows[:, :TOKEN_COUNT].long()
        if self.whole_board_embedding is not None:
            return self(tokens)
        offset = TOKEN_COUNT
        position = squares = None
        if self.config.position_features:
            position = rows[:, offset:offset + token_features.POSITION_FEATURES]
            offset += token_features.POSITION_FEATURES
        if self.config.attack_features:
            squares = rows[:, offset:].reshape(-1, SQUARE_COUNT, token_features.SQUARE_FEATURES)
        x = self._finish_embedding(self._embed_features(tokens, position, squares), tokens)
        return self._readout(self._run_blocks(x), tokens)

    def policy_progress_parameter(self) -> nn.Parameter:
        """方策の更新回数を読む重み。"""
        return self.policy_head.query.weight if self.config.from_to_policy else self.policy_head.weight

    def _policy_logits(self, x: torch.Tensor, tokens: torch.Tensor | None = None) -> torch.Tensor:
        if self.config.from_to_policy:
            if tokens is None:
                raise ValueError("from_to_policy requires tokens")
            return self.policy_head(x, tokens)
        squares = x if self.config.residual_conv_blocks else x[:, :SQUARE_COUNT]
        if self.policy_hidden is not None:
            squares = self.policy_hidden(squares)
        return flatten_policy(self.policy_head(squares))

    def _value_logits(self, x: torch.Tensor) -> torch.Tensor:
        """平滑化前の価値 logit。"""
        if self.config.residual_conv_blocks:
            return self.value_head(x)
        if self.config.value_square_channels:
            return self.value_head(x[:, :SQUARE_COUNT])
        return self.value_head(x.mean(dim=1) if self.config.value_mean_readout else x[:, self.config.encoder_tokens - 1])

    def _readout(self, x: torch.Tensor, tokens: torch.Tensor | None = None) -> tuple[torch.Tensor, torch.Tensor]:
        policy = self._policy_logits(x, tokens)
        value = self._value_logits(x)
        if self.config.hl_gauss:
            centers = (torch.arange(81, device=value.device, dtype=torch.float32) + 0.5) / 81
            probability = (value.float().softmax(dim=-1) * centers).sum(dim=-1, keepdim=True)
            value = probability.log() - (1 - probability).log()
        return policy, value

    def forward(self, tokens: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        """``tokens`` は int64 の ``[B, 96]``。``([B, 2187] policy logit, [B, 1] value logit)`` を返す。"""
        return self._readout(self._encode(tokens), tokens)

    def _encode(self, tokens: torch.Tensor) -> torch.Tensor:
        return self._run_blocks(self._embed(tokens))

    def _run_blocks(self, x: torch.Tensor, exits: list | None = None) -> torch.Tensor:
        if self.config.loop_steps:
            for block in self.blocks[:2]:
                x = block(x)
            for step in range(self.config.loop_steps):
                x = x + self.step_embedding[step]
                for block in self.blocks[2:6]:
                    x = block(x)
                if exits is not None or step == self.config.loop_steps - 1:
                    output = x
                    for block in self.blocks[6:]:
                        output = block(output)
                    output = self.final_norm(output)
                    if exits is not None:
                        exits.append(output)
            return output
        for block in self.blocks:
            if self.smolgen_projection is not None and isinstance(block, EncoderBlock):
                x = block(x, self.smolgen_projection)
            else:
                x = block(x)
        return x if self.final_norm is None else self.final_norm(x)

    def training_exits(self, tokens: torch.Tensor) -> list[tuple[torch.Tensor, torch.Tensor]]:
        """各出口の方策と平滑化前の価値 logit。"""
        exits = []
        last = self._run_blocks(self._embed(tokens), exits)
        return [(self._policy_logits(x, tokens), self._value_logits(x)) for x in exits or [last]]

    def forward_with_soft_policy(self, tokens: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        """主方策・価値と同じ盤面表現から補助方策の logit を返す。"""
        x = self._encode(tokens)
        policy, value = self._readout(x, tokens)
        return policy, value, flatten_policy(self.soft_policy_head(x[:, :SQUARE_COUNT]))

    def forward_with_auxiliary(
        self, tokens: torch.Tensor,
    ) -> tuple[torch.Tensor, torch.Tensor, dict[str, torch.Tensor]]:
        """主方策・価値と、有効にした補助の出力を同じ盤面表現から返す。

        ``opponent_policy`` は ``[B, 2187]``、``moves_left`` は ``[B]``、``game_end`` は千日手・入玉宣言の
        ``[B, 2]`` の logit。
        """
        x = self._encode(tokens)
        policy, value = self._readout(x, tokens)
        squares = x[:, :SQUARE_COUNT]
        context = x.mean(dim=1) if self.config.residual_conv_blocks else x[:, self.config.encoder_tokens - 1]
        outputs = {}
        if self.soft_policy_head is not None:
            outputs["soft_policy"] = flatten_policy(self.soft_policy_head(squares))
        if self.opponent_policy_head is not None:
            # ラベルのマスは相手の向き (盤を 180 度回した番号) なので、マス token を逆順に並べて揃える。
            outputs["opponent_policy"] = flatten_policy(self.opponent_policy_head(squares.flip(1)))
        if self.moves_left_head is not None:
            outputs["moves_left"] = self.moves_left_head(context).squeeze(1)
        if self.game_end_head is not None:
            outputs["game_end"] = self.game_end_head(context)
        return policy, value, outputs

    def auxiliary_parameters(self) -> list[nn.Parameter]:
        heads = (self.opponent_policy_head, self.moves_left_head, self.game_end_head)
        return [parameter for head in heads if head is not None for parameter in head.parameters()]

    def policy_parameters(self) -> list[nn.Parameter]:
        """方策教師のある更新でだけ勾配を持つ parameter。"""
        parameters = list(self.policy_head.parameters())
        if self.policy_hidden is not None:
            parameters.extend(self.policy_hidden.parameters())
        if self.soft_policy_head is not None:
            parameters.extend(self.soft_policy_head.parameters())
        return parameters

    def relative_position_parameters(self) -> list[nn.Parameter]:
        tables = (attention.relative_position_bias_table for attention in self._attentions())
        return [table for table in tables if table is not None]

    def rotary_position_parameters(self) -> list[nn.Parameter]:
        frequencies = (attention.rotary_frequencies for attention in self._attentions())
        return [frequency for frequency in frequencies if frequency is not None]

    def board_conv_parameters(self) -> list[nn.Parameter]:
        weights = (block.ffn.board_conv_weight for block in self._encoders())
        return [weight for weight in weights if weight is not None]

    def no_weight_decay_parameters(self) -> list[nn.Parameter]:
        """2 次元以上でも weight decay を掛けない位置の parameter。"""
        positions = [] if self.position_embedding is None else [self.position_embedding]
        if self.whole_board_embedding is not None:
            positions.extend((self.whole_board_embedding.mult_gate, self.whole_board_embedding.add_gate))
        if self.config.loop_steps:
            positions.append(self.step_embedding)
        return [*positions, *self.relative_position_parameters(), *self.rotary_position_parameters()]

    def parameter_groups(self) -> dict[str, list[nn.Parameter]]:
        """勾配と更新を確認する単位で parameter を分ける。全 parameter をちょうど 1 回ずつ含む。

        相対位置バイアスの表と回転の周波数は射影の行列ではないので ``attention`` に入れず、
        その構成のときだけ現れる ``relative_position`` と ``rotary_position`` に置く。
        """
        relative_position = self.relative_position_parameters()
        rotary_position = self.rotary_position_parameters()
        position_ids = {id(parameter) for parameter in (*relative_position, *rotary_position)}
        attention: list[nn.Parameter] = []
        ffn: list[nn.Parameter] = []
        norm = [] if self.final_norm is None else list(self.final_norm.parameters())
        if self.smolgen_projection is not None:
            attention.extend(self.smolgen_projection.parameters())
        for block in self.blocks:
            if isinstance(block, _NestedBlock):
                ffn.extend(block.down.parameters())
                ffn.extend(block.up.parameters())
                norm.extend(block.down_norm.parameters())
                norm.extend(block.up_norm.parameters())
        for block in self._encoders():
            if block.attention is not None:
                attention.extend(p for p in block.attention.parameters() if id(p) not in position_ids)
                norm.extend(block.attention_norm.parameters())
            ffn.extend(block.ffn.parameters())
            norm.extend(block.ffn_norm.parameters())
        groups = {}
        board = self.whole_board_embedding
        if board is None:
            groups["token_embedding"] = [self.token_embedding.weight]
            groups["position_embedding"] = [self.position_embedding] + ([self.step_embedding] if self.config.loop_steps else [])
        else:
            groups["whole_board_embedding"] = [
                *board.dense.parameters(), *board.square.parameters(), board.mult_gate, board.add_gate,
            ]
            ffn.extend(board.ffn.parameters())
            norm.extend(board.norm.parameters())
            norm.extend(board.ffn_norm.parameters())
        groups.update({
            "attention": attention,
            "ffn": ffn,
            "norm": norm,
            "policy_head": self.policy_parameters(),
            "value_head": list(self.value_head.parameters()),
        })
        if self.config.residual_conv_blocks:
            groups["residual_conv"] = []
            for layer in self.blocks.modules():
                if isinstance(layer, NormalizedConv):
                    groups["residual_conv"].append(layer.weight)
                    norm.extend(layer.norm.parameters())
        projections = (self.square_feature_projection, self.position_feature_projection, self.hand_feature_projection)
        features = [layer.weight for layer in projections if layer is not None]
        if features:
            groups["input_features"] = features
        if self.input_conv is not None:
            groups["input_conv"] = [self.input_conv.weight]
        if relative_position:
            groups["relative_position"] = relative_position
        if rotary_position:
            groups["rotary_position"] = rotary_position
        auxiliary = self.auxiliary_parameters()
        if auxiliary:
            groups["auxiliary_head"] = auxiliary
        return groups


class ExportModule(nn.Module):
    """ONNX 用の出力。学習時は logit のまま扱う value に sigmoid を付ける。"""

    def __init__(self, model: SquareTransformer) -> None:
        super().__init__()
        self.model = model

    def forward(self, tokens: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        """stm-tokens-v1 は int64 の token、stm-tokens-v2 は engine と同じ u8 の行を受け取る。"""
        config = self.model.config
        if config.attack_features or config.position_features:
            policy, value_logit = self.model.forward_rows(tokens)
        else:
            policy, value_logit = self.model(tokens)
        return policy, torch.sigmoid(value_logit)
