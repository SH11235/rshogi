"""教師データを有限回学習し、保持した cursor と optimizer 状態から再開する。"""

from __future__ import annotations

import argparse
from collections import deque
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, nullcontext
from dataclasses import asdict, dataclass, fields, replace
from hashlib import file_digest
from itertools import islice
import json
import math
import os
from pathlib import Path
import pickle
import random
import sys
import time

import numpy as np
import torch

from . import hcpe3_stream, psv_stream, sharded
from .checkpoint import load_checkpoint
from .contract import TRAINING_STATUS
from .data import Batch, mirror_batch
from .hcpe3_stream import hcpe3_dataset_info, is_hcpe3_manifest, iter_hcpe3_batches
from .loss import AUXILIARY_LOSSES, exit_loss, game_end_targets, policy_value_loss, soft_policy_loss
from .model import ATTENTION_BACKENDS, NAMED_CONFIGS, ModelConfig, SquareTransformer
from .paths import ArtifactPathError, resolve_new_artifact, shogi_data_root
from .psv_stream import FORMAT as PSV_STREAM_FORMAT, is_psv_manifest, iter_psv_batches, psv_cursor, psv_dataset_info
from ._norm_statistics import RecentTokens, recompute_batch_norm
from ._optimizers import (
    NADAM_MOMENTUM_DECAY, MuonAdamW, decay_groups, TrainerSGD, load_nadam_state, validate_adamw_state, validate_nadam_state,
    validate_optimizer_groups,
)
from ._policy_grad import clear_unused_policy_head_gradients, has_policy_targets
from ._residual_norm import RESIDUAL_NORM_WIDTHS, compiled_residual_forward
from ._step_graph import _WARMUP_STEPS as _GRAPH_WARMUP_STEPS
from ._step_graph import AccumulatingStepGraph, StepGraph, tensor_norm
from ._tuned_blocks import tuned_training_forward
from ._weight_average import WeightAverage
from .sharded import DatasetError, dataset_info, iter_batches
from . import token_features
from .trainer_checkpoint import (
    CONTRACT, ResumeError, atomic_save, capture_rng, export_checkpoint, load_resume, restore_rng,
    SCALER_BACKOFF_FACTOR, SCALER_GROWTH_FACTOR, SCALER_GROWTH_INTERVAL,
    sync_directory,
    validate_scaler_state,
)

_OPTIONAL_SETTINGS = {
    "gradient_accumulation_steps": 1,
    "policy_loss_weight": 1.0,
    "soft_policy_weight_scale": 8.0,
    "opponent_policy_loss_weight": 0.15,
    "moves_left_loss_weight": 0.1,
    "game_end_loss_weight": 0.1,
    "policy_entropy_weight": 0.0,
    "value_loss_weight": 1.0,
    "adamw_betas": (0.9, 0.999),
    "adamw_epsilon": 1e-8,
    "clip_grad_norm": 0.0,
    "weight_average": None,
    "weight_average_start_step": 1,
    "weight_average_every": 1,
    "ema_decay": 0.999,
    "sgd_momentum": 0.0,
    "sgd_nesterov": False,
    "checkpoint_keep_latest": None,
    "checkpoint_pin_steps": (),
    "mirror_augmentation": False,
    "selective_weight_decay": False,
    "max_game_ply": token_features.DEFAULT_MAX_GAME_PLY,
    "entering_king_rule": token_features.DEFAULT_ENTERING_KING_RULE,
}
_OPTIMIZERS = ("adamw", "nadam", "sgd", "muon", "batched-muon")
COMPILE_MODES = ("default", "reduce-overhead", "max-autotune", "max-autotune-no-cudagraphs")
_CUDAGRAPH_MODES = ("reduce-overhead", "max-autotune")
_STEP_GRAPH_EXECUTIONS = ("cuda-graph", "cuda-graph-fused-norm")
_GRAPH_CHECK_STEPS = 256
_MIN_GRAPH_REPLAY_FRACTION = 0.5
_EXECUTIONS = ("eager", "compile", *_STEP_GRAPH_EXECUTIONS)


class TrainingError(RuntimeError):
    """実行条件・学習状態が不正。"""


@dataclass(frozen=True)
class TrainerConfig:
    """max_steps は AMP skip を含む有限の更新試行数。

    再開で変更できるのは総試行数、保存・保持・記録の設定と入力先読み。
    他の設定は更新列・評価条件を固定する。枝分かれでは学習率の予定と重みの平均の設定も変更できる。
    """

    max_steps: int
    batch_size: int = 128
    learning_rate: float = 1e-3
    weight_decay: float = 0.0
    seed: int = 0
    threads: int = 1
    device: str = "cpu"
    attention_backend: str = "explicit"
    execution: str = "eager"
    compile_mode: str = "default"
    precision: str = "fp32"
    fused_optimizer: bool = False
    deterministic: bool = False
    validation_only: bool = False
    validation_batches: int = 32
    checkpoint_every: int = 0
    log_every: int = 100
    optimizer: str = "adamw"
    muon_learning_rate: float | None = None
    compile_ffn: bool = False
    fuse_norm_cast: bool = False
    prefetch_input: bool = False
    save_input_state: bool = False
    compile_attention: bool = False
    fuse_ffn_residual_norm: bool = False
    fuse_packed_attention: bool = False
    fuse_packed_attention_backward: bool = False
    fuse_ffn_residual_norm_backward: bool = False
    tile_packed_attention_backward: bool = False
    fuse_muon_symmetric_polynomial: bool = False
    tile_packed_attention_forward: bool = False
    fuse_attention_residual_norm: bool = False
    fuse_final_residual_norm: bool = False
    fuse_smolgen_projection: bool = False
    fuse_packed_qkv_bias_gradient: bool = False
    fuse_ffn_expand_bias_gradient: bool = False
    tile_packed_attention_short_key_first: bool = False
    lookup_ffn_gelu_derivative: bool = False
    learning_rate_steps: tuple[tuple[int, float], ...] = ()
    policy_loss_weight: float = 1.0
    policy_entropy_weight: float = 0.0
    value_loss_weight: float = 1.0
    adamw_betas: tuple[float, float] = (0.9, 0.999)
    adamw_epsilon: float = 1e-8
    clip_grad_norm: float = 0.0
    warmup_steps: int = 0
    cosine_end_step: int = 0
    cosine_min_ratio: float = 0.1
    linear_decay_start_step: int = 0
    linear_decay_end_step: int = 0
    weight_average: str | None = None
    weight_average_start_step: int = 1
    weight_average_every: int = 1
    ema_decay: float = 0.999
    sgd_momentum: float = 0.0
    sgd_nesterov: bool = False
    checkpoint_keep_latest: int | None = None
    checkpoint_pin_steps: tuple[int, ...] = ()
    mirror_augmentation: bool = False
    selective_weight_decay: bool = False
    soft_policy_weight_scale: float = _OPTIONAL_SETTINGS["soft_policy_weight_scale"]
    opponent_policy_loss_weight: float = _OPTIONAL_SETTINGS["opponent_policy_loss_weight"]
    moves_left_loss_weight: float = _OPTIONAL_SETTINGS["moves_left_loss_weight"]
    game_end_loss_weight: float = _OPTIONAL_SETTINGS["game_end_loss_weight"]
    gradient_accumulation_steps: int = 1
    max_game_ply: int = _OPTIONAL_SETTINGS["max_game_ply"]
    entering_king_rule: str = _OPTIONAL_SETTINGS["entering_king_rule"]
    compile_residual_conv: bool = False

    def __post_init__(self) -> None:
        limits = {
            "max_steps": (1, 10_000_000), "batch_size": (1, 4096), "seed": (0, 2**63 - 1),
            "gradient_accumulation_steps": (1, 64),
            "threads": (1, 256), "validation_batches": (0, 1_000_000),
            "warmup_steps": (0, 9_999_999), "cosine_end_step": (0, 10_000_000),
            "linear_decay_start_step": (0, 9_999_999), "linear_decay_end_step": (0, 10_000_000),
            "checkpoint_every": (0, 10_000_000), "log_every": (1, 1_000_000),
            "weight_average_start_step": (1, 10_000_000), "weight_average_every": (1, 10_000_000),
            "max_game_ply": (1, 100_000),
        }
        for name, (low, high) in limits.items():
            value = getattr(self, name)
            if type(value) is not int or not low <= value <= high:
                raise ValueError(f"{name} must be an integer in {low}..{high}")
        if self.entering_king_rule not in token_features.ENTERING_KING_RULES:
            raise ValueError(f"entering_king_rule must be one of {sorted(token_features.ENTERING_KING_RULES)}")
        if self.batch_size % self.gradient_accumulation_steps:
            raise ValueError("batch_size must be divisible by gradient_accumulation_steps")
        for name in (
            "fused_optimizer", "deterministic", "validation_only", "selective_weight_decay", "mirror_augmentation",
            "compile_ffn", "compile_attention", "compile_residual_conv", "fuse_norm_cast", "prefetch_input",
            "save_input_state", "fuse_ffn_residual_norm",
            "fuse_packed_attention", "fuse_packed_attention_backward",
            "fuse_ffn_residual_norm_backward", "tile_packed_attention_backward",
            "fuse_muon_symmetric_polynomial",
            "tile_packed_attention_forward", "fuse_attention_residual_norm", "fuse_final_residual_norm",
            "fuse_smolgen_projection", "fuse_packed_qkv_bias_gradient", "fuse_ffn_expand_bias_gradient",
            "tile_packed_attention_short_key_first", "lookup_ffn_gelu_derivative",
        ):
            if type(getattr(self, name)) is not bool:
                raise ValueError(f"{name} must be boolean")
        for name, choices in {
            "device": ("cpu", "cuda"), "attention_backend": ATTENTION_BACKENDS,
            "execution": _EXECUTIONS, "precision": ("fp32", "tf32", "fp16", "bf16"),
            "compile_mode": COMPILE_MODES, "optimizer": _OPTIMIZERS,
        }.items():
            if getattr(self, name) not in choices:
                raise ValueError(f"{name} must be one of {choices}")
        for name in (
            "learning_rate", "weight_decay", "policy_loss_weight", "value_loss_weight",
            "adamw_epsilon", "clip_grad_norm", "policy_entropy_weight", "soft_policy_weight_scale",
            *(f"{name}_loss_weight" for name in AUXILIARY_LOSSES),
        ):
            value = getattr(self, name)
            if type(value) not in (int, float) or not math.isfinite(value):
                raise ValueError(f"{name} must be finite")
            if value < 0 or (value == 0 and name in (
                "learning_rate", "adamw_epsilon", "value_loss_weight", "soft_policy_weight_scale",
            )):
                raise ValueError(f"invalid {name}")
        if (
            type(self.adamw_betas) not in (list, tuple) or len(self.adamw_betas) != 2
            or any(type(beta) not in (int, float) or not 0 <= beta < 1 for beta in self.adamw_betas)
        ):
            raise ValueError("adamw_betas must contain two values in [0,1)")
        object.__setattr__(self, "adamw_betas", tuple(float(beta) for beta in self.adamw_betas))
        if self.weight_average not in (None, "swa", "ema"):
            raise ValueError("weight_average must be swa or ema")
        if type(self.ema_decay) not in (int, float) or not 0 <= self.ema_decay < 1:
            raise ValueError("ema_decay must be in [0,1)")
        if self.weight_average != "ema" and self.ema_decay != _OPTIONAL_SETTINGS["ema_decay"]:
            raise ValueError("ema_decay requires EMA")
        if self.weight_average is None and (self.weight_average_start_step, self.weight_average_every) != (1, 1):
            raise ValueError("weight averaging cadence requires SWA or EMA")
        if type(self.sgd_momentum) not in (int, float) or not 0 <= self.sgd_momentum < 1:
            raise ValueError("sgd_momentum must be in [0,1)")
        if type(self.sgd_nesterov) is not bool:
            raise ValueError("sgd_nesterov must be boolean")
        if self.sgd_nesterov and not self.sgd_momentum:
            raise ValueError("SGD Nesterov acceleration requires positive momentum")
        if self.optimizer != "sgd" and (self.sgd_momentum or self.sgd_nesterov):
            raise ValueError("SGD momentum settings require the SGD optimizer")
        if self.optimizer == "sgd" and (
            self.adamw_betas != _OPTIONAL_SETTINGS["adamw_betas"]
            or self.adamw_epsilon != _OPTIONAL_SETTINGS["adamw_epsilon"]
        ):
            raise ValueError("betas and epsilon require an adaptive optimizer")
        if type(self.learning_rate_steps) not in (tuple, list):
            raise ValueError("learning_rate_steps must be a sequence")
        previous_step, previous_rate = 0, self.learning_rate
        steps = []
        for entry in self.learning_rate_steps:
            if type(entry) not in (tuple, list) or len(entry) != 2:
                raise ValueError("learning rate steps require STEP:RATE")
            step, rate = entry
            if type(step) is not int or not previous_step < step < 10_000_000:
                raise ValueError("learning rate steps must be strictly increasing in 1..9999999")
            if type(rate) not in (int, float) or not 0 < rate < previous_rate:
                raise ValueError("scheduled learning rates must be positive and strictly decreasing")
            steps.append((step, float(rate)))
            previous_step, previous_rate = step, rate
        object.__setattr__(self, "learning_rate_steps", tuple(steps))
        if self.cosine_end_step and self.cosine_end_step <= self.warmup_steps:
            raise ValueError("cosine_end_step must follow warmup")
        if (
            type(self.cosine_min_ratio) not in (int, float)
            or not 0 < self.cosine_min_ratio < 1
            or (not self.cosine_end_step and self.cosine_min_ratio != 0.1)
        ):
            raise ValueError("cosine_min_ratio must be in (0, 1) and requires cosine decay when customized")
        if self.linear_decay_end_step:
            if not self.warmup_steps <= self.linear_decay_start_step < self.linear_decay_end_step:
                raise ValueError("linear decay must start after warmup and before its end step")
            if self.max_steps > self.linear_decay_end_step:
                raise ValueError("max_steps must not exceed linear_decay_end_step")
        elif self.linear_decay_start_step:
            raise ValueError("linear_decay_start_step requires linear_decay_end_step")
        if (
            (self.warmup_steps or self.cosine_end_step or self.linear_decay_end_step)
            and self.execution in _STEP_GRAPH_EXECUTIONS and self.optimizer not in ("adamw", "batched-muon")
        ):
            raise ValueError("continuous learning rate under CUDA Graph requires AdamW or batched Muon")
        if sum(map(bool, (self.learning_rate_steps, self.cosine_end_step, self.linear_decay_end_step))) > 1:
            raise ValueError("cosine decay, linear decay and explicit learning rate steps are mutually exclusive")
        if self.learning_rate_steps and self.learning_rate_steps[0][0] < self.warmup_steps:
            raise ValueError("learning rate decay steps must follow warmup")
        if (
            (self.warmup_steps or self.cosine_end_step or self.linear_decay_end_step)
            and self.execution in _STEP_GRAPH_EXECUTIONS
        ):
            decay_steps = self.linear_decay_end_step - self.linear_decay_start_step
            minimum = min(
                self.learning_rate / max(1, self.warmup_steps),
                self.learning_rate * self.cosine_min_ratio if self.cosine_end_step else self.learning_rate,
                self.learning_rate / decay_steps if decay_steps else self.learning_rate,
                self.learning_rate_steps[-1][1] if self.learning_rate_steps else self.learning_rate,
            )
            bounds = torch.finfo(torch.float32)
            if not bounds.tiny <= minimum <= self.learning_rate <= bounds.max:
                raise ValueError("continuous CUDA Graph learning rates must be normal FP32 values")
            if self.optimizer == "batched-muon" and (
                type(self.muon_learning_rate) not in (int, float)
                or not bounds.tiny <= self.muon_learning_rate * (minimum / self.learning_rate)
                or not self.muon_learning_rate <= bounds.max
            ):
                raise ValueError("continuous CUDA Graph Muon learning rates must be normal FP32 values")
        if self.selective_weight_decay and (self.optimizer in ("nadam", "sgd") or not self.weight_decay):
            raise ValueError("selective_weight_decay requires AdamW or Muon with positive weight_decay")
        if self.optimizer in ("adamw", "nadam", "sgd"):
            if self.muon_learning_rate is not None:
                raise ValueError("muon_learning_rate requires a Muon optimizer")
            if self.optimizer in ("nadam", "sgd") and (self.fused_optimizer or self.execution != "eager"):
                name = "NAdam" if self.optimizer == "nadam" else "SGD"
                raise ValueError(f"{name} requires eager execution without a fused optimizer")
        else:
            rate = self.muon_learning_rate
            if type(rate) not in (int, float) or not math.isfinite(rate) or rate <= 0:
                raise ValueError("Muon requires a positive finite muon_learning_rate")
            if self.device != "cuda" or self.precision != "bf16" or not self.fused_optimizer:
                raise ValueError("Muon requires CUDA, BF16 and fused AdamW")
        if self.fuse_muon_symmetric_polynomial and self.optimizer != "batched-muon":
            raise ValueError("fuse_muon_symmetric_polynomial requires batched-muon")
        if self.device == "cpu" and (self.precision != "fp32" or self.fused_optimizer):
            raise ValueError("CPU requires fp32 and an unfused optimizer")
        if self.execution != "compile" and self.compile_mode != "default":
            raise ValueError("non-default compile_mode requires compiled execution")
        for name in ("compile_ffn", "compile_attention", "compile_residual_conv", "prefetch_input", "fuse_packed_attention"):
            if getattr(self, name) and self.execution not in _STEP_GRAPH_EXECUTIONS:
                raise ValueError(f"{name} requires whole-step CUDA Graph execution")
        if self.fuse_packed_attention and self.attention_backend != "sdpa":
            raise ValueError("fuse_packed_attention requires the sdpa attention backend")
        if self.fuse_packed_attention_backward and not self.fuse_packed_attention:
            raise ValueError("fuse_packed_attention_backward requires fuse_packed_attention")
        if self.tile_packed_attention_backward and not self.fuse_packed_attention_backward:
            raise ValueError("tile_packed_attention_backward requires fuse_packed_attention_backward")
        if self.tile_packed_attention_short_key_first and not self.tile_packed_attention_backward:
            raise ValueError("tile_packed_attention_short_key_first requires tile_packed_attention_backward")
        if self.tile_packed_attention_forward and not self.fuse_packed_attention:
            raise ValueError("tile_packed_attention_forward requires fuse_packed_attention")
        if self.fuse_smolgen_projection and (not self.compile_attention or self.fuse_packed_qkv_bias_gradient):
            raise ValueError("fuse_smolgen_projection requires compile_attention without fuse_packed_qkv_bias_gradient")
        if self.fuse_packed_qkv_bias_gradient and not (
            self.tile_packed_attention_forward and self.tile_packed_attention_backward
            and self.fuse_ffn_residual_norm and self.compile_attention
        ):
            raise ValueError(
                "fuse_packed_qkv_bias_gradient requires tiled attention forward and backward, "
                "fuse_ffn_residual_norm and compile_attention"
            )
        for name in ("fuse_norm_cast", "fuse_ffn_residual_norm"):
            if getattr(self, name) and self.execution != "cuda-graph-fused-norm":
                raise ValueError(f"{name} requires cuda-graph-fused-norm execution")
        if self.fuse_ffn_residual_norm_backward and not self.fuse_ffn_residual_norm:
            raise ValueError("fuse_ffn_residual_norm_backward requires fuse_ffn_residual_norm")
        if self.fuse_attention_residual_norm and not self.fuse_norm_cast:
            raise ValueError("fuse_attention_residual_norm requires fuse_norm_cast")
        if self.fuse_final_residual_norm and not self.fuse_norm_cast:
            raise ValueError("fuse_final_residual_norm requires fuse_norm_cast")
        if self.fuse_ffn_expand_bias_gradient and not (self.compile_ffn and self.fuse_norm_cast):
            raise ValueError("fuse_ffn_expand_bias_gradient requires compile_ffn and fuse_norm_cast")
        if self.lookup_ffn_gelu_derivative and not self.fuse_ffn_expand_bias_gradient:
            raise ValueError("lookup_ffn_gelu_derivative requires fuse_ffn_expand_bias_gradient")
        if self.execution in _STEP_GRAPH_EXECUTIONS and (
            self.device != "cuda" or self.precision != "bf16" or not self.fused_optimizer
        ):
            raise ValueError("CUDA Graph execution requires CUDA, BF16 and fused AdamW")
        if self.device == "cpu" and self.compile_mode in _CUDAGRAPH_MODES:
            raise ValueError("CUDA graph compile modes require a CUDA device")
        if self.checkpoint_keep_latest is not None:
            if type(self.checkpoint_keep_latest) is not int or self.checkpoint_keep_latest < 1:
                raise ValueError("checkpoint_keep_latest must be a positive integer")
            if not self.checkpoint_every:
                raise ValueError("checkpoint_keep_latest requires checkpoint_every")
        elif self.checkpoint_every and self.max_steps // self.checkpoint_every > 8:
            raise ValueError("at most eight intermediate checkpoints per run are allowed")
        if type(self.checkpoint_pin_steps) is not tuple:
            raise ValueError("checkpoint_pin_steps must be a tuple")
        if self.checkpoint_pin_steps and self.checkpoint_keep_latest is None:
            raise ValueError("checkpoint_pin_steps requires checkpoint_keep_latest")
        if any(
            type(step) is not int or not 0 < step < self.max_steps or step % self.checkpoint_every
            for step in self.checkpoint_pin_steps
        ):
            raise ValueError("pinned checkpoint steps must be checkpoint_every multiples below max_steps")
        if len(set(self.checkpoint_pin_steps)) != len(self.checkpoint_pin_steps):
            raise ValueError("pinned checkpoint steps must be unique")

    @property
    def micro_batch_size(self) -> int:
        """一度の forward/backward に使う最大行数。"""
        return self.batch_size // self.gradient_accumulation_steps


def _config_dict(config: TrainerConfig) -> dict:
    payload = asdict(config)
    for name, default in _OPTIONAL_SETTINGS.items():
        if payload[name] == default:
            del payload[name]
    if not config.warmup_steps:
        del payload["warmup_steps"]
    if not config.cosine_end_step:
        del payload["cosine_end_step"], payload["cosine_min_ratio"]
    if not config.linear_decay_end_step:
        del payload["linear_decay_start_step"], payload["linear_decay_end_step"]
    if not config.learning_rate_steps:
        del payload["learning_rate_steps"]
    if config.optimizer == "adamw":
        del payload["optimizer"], payload["muon_learning_rate"]
    for name in ("compile_ffn", "compile_attention", "compile_residual_conv", "fuse_norm_cast", "prefetch_input",
                 "save_input_state", "fuse_ffn_residual_norm",
                 "fuse_packed_attention", "fuse_packed_attention_backward",
                 "fuse_ffn_residual_norm_backward", "tile_packed_attention_backward",
                 "fuse_muon_symmetric_polynomial", "tile_packed_attention_forward", "fuse_attention_residual_norm",
                 "fuse_final_residual_norm", "fuse_smolgen_projection",
                 "fuse_packed_qkv_bias_gradient", "fuse_ffn_expand_bias_gradient",
                 "tile_packed_attention_short_key_first", "lookup_ffn_gelu_derivative"):
        if not payload[name]:
            del payload[name]
    return payload


def _identity(config: TrainerConfig) -> dict:
    return {
        name: value for name, value in _config_dict(config).items()
        if name not in (
            "max_steps", "checkpoint_every", "checkpoint_keep_latest", "checkpoint_pin_steps",
            "log_every", "prefetch_input", "save_input_state",
        )
    }


def _transfer(batch: Batch, device: torch.device) -> Batch:
    return Batch(**{
        field.name: value.to(device) if isinstance(value := getattr(batch, field.name), torch.Tensor) else value
        for field in fields(Batch)
    })


def _model_batches(batches: Iterator[Batch], model_config: ModelConfig, config: TrainerConfig) -> Iterator[Batch]:
    """局面全体の特徴を持つモデルでは、token の後ろに対局規則と手数から作る 3 列を足す。"""
    if not model_config.position_features:
        yield from batches
        return
    for batch in batches:
        plies = batch.plies if batch.plies is not None else torch.zeros(batch.tokens.shape[0], dtype=torch.int64)
        context = token_features.context_columns(
            batch.tokens, plies, max_game_ply=config.max_game_ply, entering_king_rule=config.entering_king_rule,
        )
        yield replace(batch, tokens=torch.cat((batch.tokens, context), dim=1))


_AUXILIARY_FIELDS = ("opponent_label", "moves_left", "end_flags")


def _auxiliary_target_counts(batch: Batch, heads: tuple[str, ...]) -> tuple[int, ...]:
    """補助の出力ごとの、教師のある行の数。"""
    if batch.moves_left is None:
        return (0,) * len(heads)
    games = int((batch.moves_left > 0).sum())
    return tuple(int((batch.opponent_label >= 0).sum()) if head == "opponent_policy" else games for head in heads)


def _micro_batches(batch: Batch, size: int) -> Iterator[Batch]:
    for start in range(0, batch.tokens.shape[0], size):
        rows = slice(start, start + size)
        policy_present = batch.policy_present[rows]
        yield Batch(
            tokens=batch.tokens[rows], legal_index=batch.legal_index[rows], legal_mask=batch.legal_mask[rows],
            policy_target=batch.policy_target[rows], policy_present=policy_present, value=batch.value[rows],
            policy_rows=policy_present.nonzero(as_tuple=True)[0],
            **{name: getattr(batch, name)[rows] for name in (*_AUXILIARY_FIELDS, "plies") if getattr(batch, name) is not None},
        )


def _read_ahead(source: Iterator[Batch], executor: ThreadPoolExecutor) -> Iterator[Batch]:
    pending = executor.submit(next, source, None)
    try:
        batch = pending.result()
        while batch is not None:
            pending = executor.submit(next, source, None)
            yield batch
            batch = pending.result()
    finally:
        pending.cancel()


def _autocast(config: TrainerConfig):
    if config.precision in ("fp16", "bf16"):
        dtype = torch.float16 if config.precision == "fp16" else torch.bfloat16
        return torch.autocast("cuda", dtype=dtype)
    return nullcontext()


def _sync(device: torch.device) -> None:
    if device.type == "cuda":
        torch.cuda.synchronize(device)


@contextmanager
def _settings(config: TrainerConfig) -> Iterator[torch.device]:
    device = torch.device(config.device)
    if device.type == "cuda":
        if not torch.cuda.is_available():
            raise TrainingError("CUDA is unavailable; no CPU fallback")
        if config.precision == "bf16" and not torch.cuda.is_bf16_supported(including_emulation=False):
            raise TrainingError("CUDA device does not support BF16")
        if config.precision == "tf32" and torch.cuda.get_device_capability()[0] < 8:
            raise TrainingError("CUDA device does not support TF32")
        if config.deterministic and os.environ.get("CUBLAS_WORKSPACE_CONFIG") not in (":16:8", ":4096:8"):
            raise TrainingError("deterministic CUDA requires CUBLAS_WORKSPACE_CONFIG before startup")
    previous = {
        "threads": torch.get_num_threads(),
        "precision": torch.get_float32_matmul_precision(),
        "cudnn_tf32": torch.backends.cudnn.allow_tf32,
        "deterministic": torch.are_deterministic_algorithms_enabled(),
        "rng": capture_rng(cuda=device.type == "cuda"),
    }
    try:
        torch.set_num_threads(config.threads)
        torch.set_float32_matmul_precision("high" if config.precision == "tf32" else "highest")
        torch.backends.cudnn.allow_tf32 = config.precision == "tf32"
        torch.use_deterministic_algorithms(config.deterministic)
        random.seed(config.seed)
        np.random.seed(config.seed % 2**32)
        torch.random.default_generator.manual_seed(config.seed)
        if device.type == "cuda":
            torch.cuda.manual_seed_all(config.seed)
        yield device
    finally:
        restore_rng(previous["rng"], cuda=device.type == "cuda")
        torch.set_num_threads(previous["threads"])
        torch.set_float32_matmul_precision(previous["precision"])
        torch.backends.cudnn.allow_tf32 = previous["cudnn_tf32"]
        torch.use_deterministic_algorithms(previous["deterministic"])


def _datasets(train: str | Path, validation: str | Path, config: TrainerConfig, *, check_dump=True) -> dict:
    if is_psv_manifest(train):
        train_info = psv_dataset_info(train, check_dump=check_dump)
    elif is_hcpe3_manifest(train):
        train_info = hcpe3_dataset_info(train)
    else:
        train_info = dataset_info(train)
    information = {"train": train_info, "validation": dataset_info(validation)}
    left, right = information.values()
    if (
        left["path"] == right["path"] or left["fingerprint"] == right["fingerprint"]
        or left["manifest"]["dataset_content_sha256"] == right["manifest"]["dataset_content_sha256"]
    ):
        raise TrainingError("train and validation must be distinct datasets")
    for kind, info in information.items():
        manifest = info["manifest"]
        if not config.validation_only and (
            manifest["training_status"] == "validation-only"
            or manifest["teacher_kind"] == "unknown"
            or manifest["split"] in ("unknown", "fixture-only")
        ):
            raise TrainingError(f"{kind} needs explicit teacher provenance/split or --validation-only")
    return information


def _has_auxiliary_targets(train: str | Path) -> bool:
    if is_psv_manifest(train):
        return psv_stream.has_auxiliary_targets(train)
    if is_hcpe3_manifest(train):
        return hcpe3_stream.has_auxiliary_targets(train)
    return sharded.has_auxiliary_targets(train)


def _input_state_path(checkpoint: Path) -> Path:
    return checkpoint.with_suffix(".input-state")


def _remove_partial_input_states(directory: Path) -> None:
    # 書き出しの途中でプロセスが止まると、置き場の大きさ (数 GB になり得る) の一時 file が残る。
    for partial in directory.glob(".resume-*.input-state.*"):
        partial.unlink(missing_ok=True)


def _load_input_state(checkpoint: str | Path | None):
    if checkpoint is None or not (path := _input_state_path(Path(checkpoint))).exists():
        return None
    try:
        return hcpe3_stream.load_input_state(path)
    except (DatasetError, OSError, ValueError) as error:
        print(f"warning: ignoring the saved input state: {error}", file=sys.stderr)
        return None


def _input_state_marks(config: TrainerConfig, train: dict, progress: dict):
    """この区間で checkpoint を書く各 step の、HCPE3 側の読み出しの行の位置で状態を控える。"""
    every = config.checkpoint_every
    steps = [*range((progress["step"] // every + 1) * every, config.max_steps, every)] if every else []
    positions = []
    for step in (*steps, config.max_steps):
        rows = progress["sample_cursor"] + (step - progress["step"]) * config.batch_size
        if "psv_cursor" in progress:
            rows -= psv_cursor(train["manifest"]["psv_fraction"], rows)
        positions.append(rows)
    return hcpe3_stream.InputStateMarks(positions)


def _save_input_state(checkpoint: Path, marks, progress) -> None:
    """checkpoint の位置まで学習が使った行に合う読み出しの状態があれば、checkpoint の横に書く。

    状態は再開を速めるだけなので、書けなくても警告して学習と checkpoint を続ける。
    """
    path = _input_state_path(checkpoint)
    state = None
    if marks is not None and not progress["epoch"]:
        state = marks.capture(progress["sample_cursor"] - progress.get("psv_cursor", 0))
    try:
        _remove_partial_input_states(path.parent)
        path.unlink(missing_ok=True)
        if state is not None:
            hcpe3_stream.save_input_state(path, state)
    except OSError as error:
        print(f"warning: could not save the input state for {checkpoint.name}: {error}", file=sys.stderr)


def _training_stream(train, batch_size, progress, state=None, marks=None):
    options = {
        "start_row": progress["sample_cursor"],
        "expected_fingerprint": train["fingerprint"],
    }
    options["state"] = state
    options["marks"] = marks
    if train["manifest"]["format"] == PSV_STREAM_FORMAT:
        return iter_psv_batches(train["path"], batch_size, start_psv=progress["psv_cursor"], **options)
    return iter_hcpe3_batches(train["path"], batch_size, **options)


def _optimizer_updates(optimizer, model) -> int:
    if isinstance(optimizer, TrainerSGD):
        return optimizer.updates
    state = optimizer.state.get(model.value_head[-1].weight, {})
    return int(state["step"].item()) if "step" in state else 0


def _update_progress(optimizer, model, progress) -> None:
    progress["optimizer_updates"] = _optimizer_updates(optimizer, model)
    if isinstance(optimizer, TrainerSGD):
        progress["policy_optimizer_updates"] = optimizer.policy_updates
        return
    policy = optimizer.state.get(model.policy_progress_parameter(), {})
    progress["policy_optimizer_updates"] = int(policy["step"].item()) if "step" in policy else 0


def _runtime() -> dict:
    return {"python": sys.version, "torch": str(torch.__version__), "numpy": str(np.__version__)}


_BRANCH_SETTINGS = (
    "learning_rate_steps", "warmup_steps", "cosine_end_step", "cosine_min_ratio",
    "linear_decay_start_step", "linear_decay_end_step",
    "weight_average", "weight_average_start_step", "weight_average_every", "ema_decay",
)


def _validate_resume(payload, config, model_config, datasets, *, branch=False) -> tuple[dict, TrainerConfig]:
    try:
        expected = {field.name for field in fields(TrainerConfig)}
        optimizer_fields = {"optimizer", "muon_learning_rate"}
        required = expected - optimizer_fields - _OPTIONAL_SETTINGS.keys() - {
            "learning_rate_steps", "warmup_steps", "cosine_end_step", "cosine_min_ratio",
            "linear_decay_start_step", "linear_decay_end_step",
            "compile_ffn", "compile_attention", "compile_residual_conv", "fuse_norm_cast", "prefetch_input",
            "save_input_state", "fuse_ffn_residual_norm",
            "fuse_packed_attention", "fuse_packed_attention_backward",
            "fuse_ffn_residual_norm_backward", "tile_packed_attention_backward",
            "fuse_muon_symmetric_polynomial",
            "tile_packed_attention_forward", "fuse_attention_residual_norm", "fuse_final_residual_norm",
            "fuse_smolgen_projection", "fuse_packed_qkv_bias_gradient", "fuse_ffn_expand_bias_gradient",
            "tile_packed_attention_short_key_first", "lookup_ffn_gelu_derivative",
        }
        saved_config = payload["trainer_config"]
        if (
            type(saved_config) is not dict or not required <= saved_config.keys() <= expected
            or len(optimizer_fields & saved_config.keys()) == 1
        ):
            raise ResumeError("unexpected saved trainer configuration fields")
        saved = TrainerConfig(**saved_config)
        previous_model = ModelConfig.from_dict(payload["model_config"])
    except (TypeError, ValueError) as error:
        raise ResumeError(f"invalid saved configuration: {error}") from error
    saved_identity, identity = _identity(saved), _identity(config)
    if branch:
        for name in _BRANCH_SETTINGS:
            saved_identity.pop(name, None)
            identity.pop(name, None)
    if saved_identity != identity or previous_model != model_config:
        raise ResumeError("training or model configuration differs from checkpoint")
    if payload["datasets"] != datasets:
        raise ResumeError("dataset identity differs from checkpoint")
    if payload["runtime"] != _runtime():
        raise ResumeError("runtime version differs from checkpoint")
    progress = payload["progress"]
    expected = {"step", "optimizer_updates", "policy_optimizer_updates", "epoch", "sample_cursor", "samples_seen"}
    train = datasets["train"]
    manifest = train["manifest"]
    if manifest["format"] == PSV_STREAM_FORMAT:
        expected.add("psv_cursor")
    if type(progress) is not dict or set(progress) != expected:
        raise ResumeError("unexpected training progress")
    if any(type(value) is not int or value < 0 for value in progress.values()):
        raise ResumeError("invalid training progress counters")
    count = manifest["source_records"]
    if count is None:
        cursor_matches = (
            progress["epoch"] <= 1
            and progress["sample_cursor"] == progress["samples_seen"]
            and (progress["sample_cursor"] + config.batch_size - 1) // config.batch_size == progress["step"]
            and (progress["step"] > 0 if progress["epoch"] else progress["sample_cursor"] % config.batch_size == 0)
        )
        if "psv_cursor" in progress:
            cursor_matches = cursor_matches and (
                progress["psv_cursor"] <= manifest["psv_records"]
                and progress["psv_cursor"] == psv_cursor(manifest["psv_fraction"], progress["sample_cursor"])
            )
        if cursor_matches and progress["epoch"]:
            with closing(_training_stream(train, config.batch_size, progress)) as rows:
                cursor_matches = next(rows, None) is None
    else:
        steps_per_epoch = (count + config.batch_size - 1) // config.batch_size
        cursor_matches = (
            progress["epoch"] == progress["step"] // steps_per_epoch
            and progress["sample_cursor"] == (progress["step"] % steps_per_epoch) * config.batch_size
            and progress["samples_seen"] == progress["epoch"] * count + progress["sample_cursor"]
        )
    if (
        progress["step"] > config.max_steps
        or progress["step"] > saved.max_steps
        or progress["optimizer_updates"] > progress["step"]
        or progress["policy_optimizer_updates"] > progress["optimizer_updates"]
        or not cursor_matches
    ):
        raise ResumeError("checkpoint counters do not match the sequential cursor")
    return dict(progress), saved


def _parameter_update_counts(model, progress):
    policy_parameters = set(model.policy_parameters())
    return {
        parameter: progress["policy_optimizer_updates"] if parameter in policy_parameters else progress["optimizer_updates"]
        for parameter in model.parameters()
    }


def _check_optimizer(optimizer, model, progress) -> None:
    if isinstance(optimizer, TrainerSGD):
        optimizer.validate_state(_parameter_update_counts(model, progress))
        return
    if isinstance(optimizer, MuonAdamW):
        optimizer.validate_muon(progress["optimizer_updates"])
        parameters = set(optimizer.adamw_parameters)
    else:
        parameters = set(model.parameters())
    nadam = isinstance(optimizer, torch.optim.NAdam)
    name = "NAdam" if nadam else "AdamW"
    policy_parameters = set(model.policy_parameters())
    if not set(optimizer.state).issubset(parameters):
        raise ResumeError(f"unexpected {name} parameter state")
    policy_presence = [parameter in optimizer.state for parameter in policy_parameters]
    if any(policy_presence) and not all(policy_presence):
        raise ResumeError(f"policy head {name} state is incomplete")
    update_counts = _parameter_update_counts(model, progress)
    for parameter in parameters:
        updates = update_counts[parameter]
        state = optimizer.state.get(parameter)
        if state is None:
            if updates:
                raise ResumeError(f"missing {name} state for updated parameter")
            continue
        if nadam:
            validate_nadam_state(state, parameter, updates, optimizer.param_groups[0]["betas"][0])
        else:
            validate_adamw_state(state, parameter, updates)


def _learning_rate_for_checkpoint(config: TrainerConfig, completed_steps: int) -> float:
    if completed_steps <= 0:
        return config.learning_rate
    if config.warmup_steps and completed_steps <= config.warmup_steps:
        return config.learning_rate * (completed_steps / config.warmup_steps)
    if config.cosine_end_step:
        fraction = min(1.0, (completed_steps - config.warmup_steps) / (config.cosine_end_step - config.warmup_steps))
        blend = 0.5 * (1.0 + math.cos(math.pi * fraction))
        return config.learning_rate * (config.cosine_min_ratio + (1.0 - config.cosine_min_ratio) * blend)
    if config.linear_decay_end_step and completed_steps > config.linear_decay_start_step:
        # completed_steps 回目の更新の学習率。最後の更新 (linear_decay_end_step) でも 0 にせず 1 区間分を残す。
        remaining = config.linear_decay_end_step - completed_steps + 1
        return config.learning_rate * (remaining / (config.linear_decay_end_step - config.linear_decay_start_step))
    for step, rate in reversed(config.learning_rate_steps):
        if step < completed_steps:
            return rate
    return config.learning_rate


def _set_learning_rate(optimizer, config: TrainerConfig, rate: float) -> None:
    if isinstance(optimizer, MuonAdamW):
        optimizer.set_learning_rates(rate, config.muon_learning_rate * (rate / config.learning_rate))
    else:
        for group in optimizer.param_groups:
            group["lr"] = rate


def _parse_learning_rate_step(argument: str) -> tuple[int, float]:
    try:
        step, rate = argument.split(":")
        return int(step), float(rate)
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected STEP:RATE") from error


def _checkpoint(path, model, optimizer, scaler, config, datasets, progress, average, recent) -> None:
    scaler_state = scaler.state_dict()
    validate_scaler_state(scaler_state, enabled=config.precision == "fp16")
    payload = {
        **CONTRACT,
        "model_config": model.config.to_dict(), "trainer_config": _config_dict(config),
        "datasets": datasets, "model_state": model.state_dict(),
        "optimizer_state": optimizer.state_dict(), "scaler_state": scaler_state,
        "scheduler_state": None, "progress": dict(progress),
        "rng": capture_rng(cuda=config.device == "cuda"), "runtime": _runtime(),
    }
    if average is not None:
        payload["averaging_state"] = average.state_dict()
    if recent is not None:
        payload["norm_statistics_tokens"] = recent.snapshot()
    atomic_save(path, payload)


def _policy_scores(policy, batch):
    rows = batch.policy_rows
    if rows is None:
        rows = batch.policy_present.nonzero(as_tuple=True)[0]
    logits = policy.index_select(0, rows)
    labels = batch.legal_index[rows]
    mask = batch.legal_mask[rows]
    target = batch.policy_target[rows]

    def best_label(scores):
        scores = scores.masked_fill(~mask, -torch.inf)
        return labels.masked_fill(scores != scores.amax(dim=1, keepdim=True), policy.shape[1]).amin(dim=1)

    legal_logits = logits.gather(1, labels)
    log_prob = legal_logits.float().masked_fill(~mask, -torch.inf).log_softmax(dim=1).masked_fill(~mask, 0)
    teacher = best_label(target)
    return (
        (logits.argmax(dim=1) == teacher).sum(),
        (best_label(legal_logits) == teacher).sum(),
        torch.special.entr(target).sum(dtype=torch.float64),
        -(log_prob.exp() * log_prob).sum(dtype=torch.float64),
        (target * (target.masked_fill(target == 0, 1).log() - log_prob)).sum(dtype=torch.float64),
        (~torch.isfinite(logits)).any(),
    )


def _auxiliary_sums(outputs, batch) -> torch.Tensor:
    """有効な補助出力ごとの (誤差の和, 教師のある行数) を並べる。無効な出力の欄は 0。"""
    sums = torch.zeros(6, dtype=torch.float64, device=batch.tokens.device)
    opponent = batch.opponent_label >= 0
    games = batch.moves_left > 0
    if "opponent_policy" in outputs:
        log_prob = outputs["opponent_policy"].float().log_softmax(dim=1)
        picked = log_prob.gather(1, batch.opponent_label.clamp_min(0).unsqueeze(1)).squeeze(1)
        sums[0], sums[1] = -(picked * opponent).sum(dtype=torch.float64), opponent.sum()
    if "moves_left" in outputs:
        error = (outputs["moves_left"].float() - batch.moves_left).abs()
        sums[2], sums[3] = (error * games).sum(dtype=torch.float64), games.sum()
    if "game_end" in outputs:
        losses = torch.nn.functional.binary_cross_entropy_with_logits(
            outputs["game_end"].float(), game_end_targets(batch), reduction="none",
        ).mean(dim=1)
        sums[4], sums[5] = (losses * games).sum(dtype=torch.float64), games.sum()
    return sums


def evaluate(model, data_path, config: TrainerConfig, device: torch.device, *, extra_metrics: bool = False) -> dict:
    """held-out の policy 行数と全行数を分けて CE / BCE / Brier を集計する。"""
    previous_mode = model.training
    model.eval()
    measure_soft = extra_metrics and getattr(model, "soft_policy_head", None) is not None
    heads = tuple(name for name in AUXILIARY_LOSSES if getattr(model, f"{name}_head", None) is not None)
    totals = torch.zeros(4 if measure_soft else 3, dtype=torch.float64, device=device)
    primary_totals = totals[:3] if measure_soft else totals
    # 相手の次の手の交差エントロピー・終局までの手数の絶対誤差・終局理由の BCE と、それぞれの行数。
    auxiliary_totals = torch.zeros(6, dtype=torch.float64, device=device)
    scores = torch.zeros(9, dtype=torch.float64, device=device) if extra_metrics else None
    rows = 0
    policy_rows = 0
    started = time.perf_counter()
    batches = _model_batches(iter_batches(data_path, config.batch_size), model.config, config)
    if config.validation_batches:
        batches = islice(batches, config.validation_batches)
    if config.gradient_accumulation_steps > 1:
        batches = (micro for batch in batches for micro in _micro_batches(batch, config.micro_batch_size))
    try:
        with torch.no_grad():
            for batch in batches:
                count = batch.tokens.shape[0]
                policies = int(batch.policy_present.sum().item())
                batch = _transfer(batch, device)
                with _autocast(config):
                    if heads and batch.moves_left is not None:
                        policy, value, outputs = model.forward_with_auxiliary(batch.tokens)
                        auxiliary_totals += _auxiliary_sums(outputs, batch)
                        if measure_soft:
                            totals[3] += soft_policy_loss(outputs["soft_policy"], batch).double() * policies
                    elif measure_soft:
                        policy, value, soft = model.forward_with_soft_policy(batch.tokens)
                        totals[3] += soft_policy_loss(soft, batch).double() * policies
                    else:
                        policy, value = model(batch.tokens)
                    loss = policy_value_loss(policy, value, batch)
                prediction = torch.sigmoid(value.float()).squeeze(1)
                brier = (prediction - batch.value).square().sum()
                if scores is not None:
                    scores += torch.stack((
                        *_policy_scores(policy, batch),
                        ((prediction >= 0.5) == (batch.value >= 0.5)).sum(),
                        (torch.special.entr(prediction) + torch.special.entr(1 - prediction)).sum(dtype=torch.float64),
                        (torch.special.entr(batch.value) + torch.special.entr(1 - batch.value)).sum(dtype=torch.float64),
                    ))
                primary_totals += torch.stack((
                    loss.policy.double() * policies, loss.value.double() * count, brier.double()
                ))
                rows += count
                policy_rows += policies
        _sync(device)
        values = totals.cpu().tolist()
        if not rows or not all(math.isfinite(value) for value in values):
            raise TrainingError("held-out evaluation is empty or non-finite")
        result = {
            "rows": rows, "policy_rows": policy_rows,
            "policy_ce": values[0] / policy_rows if policy_rows else None,
            "value_bce": values[1] / rows, "value_brier": values[2] / rows,
            "seconds": time.perf_counter() - started,
        }
        if measure_soft:
            result["soft_policy_ce"] = values[3] / policy_rows if policy_rows else None
        if heads:
            sums = auxiliary_totals.cpu().tolist()
            metrics = {"opponent_policy": "opponent_policy_ce", "moves_left": "moves_left_mae", "game_end": "game_end_bce"}
            for index, (name, key) in enumerate(metrics.items()):
                if name in heads:
                    total, count = sums[2 * index:2 * index + 2]
                    result[key] = total / count if count else None
        if scores is not None:
            (top1, legal_top1, target_entropy, entropy, kl, invalid,
             correct, value_entropy, value_target_entropy) = scores.tolist()
            if invalid:
                raise TrainingError("non-finite held-out policy logits")
            result.update({
                "policy_accuracy": top1 / policy_rows if policy_rows else None,
                "legal_policy_accuracy": legal_top1 / policy_rows if policy_rows else None,
                "policy_entropy": entropy / policy_rows if policy_rows else None,
                "policy_target_entropy": target_entropy / policy_rows if policy_rows else None,
                "policy_kl": kl / policy_rows if policy_rows else None,
                "value_accuracy": correct / rows,
                "value_entropy": value_entropy / rows, "value_target_entropy": value_target_entropy / rows,
            })
        return result
    finally:
        model.train(previous_mode)


def _write_json(path: Path, value: dict) -> None:
    temporary = path.with_name(f".{path.name}.tmp")
    with temporary.open("x", encoding="utf-8") as stream:
        json.dump(value, stream, sort_keys=True, allow_nan=False)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    if path.exists():
        raise TrainingError("refusing to overwrite JSON artifact")
    temporary.rename(path)
    sync_directory(path.parent)


def _initialize_weights(model: SquareTransformer, checkpoint_path: str | Path) -> dict[str, str]:
    path = Path(checkpoint_path).resolve()
    try:
        # 読み込み時に一時モデルを作るため、新規 run の乱数列を保存する。
        with torch.random.fork_rng(devices=[]):
            checkpoint = load_checkpoint(path)
        with path.open("rb") as stream:
            digest = file_digest(stream, "sha256").hexdigest()
    except (OSError, RuntimeError, ValueError, EOFError, pickle.UnpicklingError, TypeError) as error:
        raise TrainingError(f"cannot load init_weights checkpoint {path}: {error}") from error
    # 入力の特徴だけを足した構成では元の重みをそのまま読み、新しい射影は 0 のまま始める。
    without_features = replace(model.config, attack_features=False, position_features=False, hand_count_broadcast=False)
    if checkpoint.model.config not in (model.config, without_features):
        raise TrainingError(f"init_weights checkpoint model config differs from the run model config: {path}")
    missing, unexpected = model.load_state_dict(checkpoint.model.state_dict(), strict=False)
    if unexpected or any(not name.endswith("_feature_projection.weight") for name in missing):
        raise TrainingError(f"init_weights checkpoint parameters do not match the run model: {path}")
    return {"path": str(path), "sha256": digest}


def _graph_replay_warning(replays: int, steps: int) -> str | None:
    if replays >= (steps - _GRAPH_WARMUP_STEPS) * _MIN_GRAPH_REPLAY_FRACTION:
        return None
    return (
        f"CUDA graph replayed only {replays} of the first {steps} updates in this run. "
        "Batch size, missing policy targets or too many legal moves may have caused eager fallback."
    )


def _model_is_finite(model: SquareTransformer) -> bool:
    return all(bool(torch.isfinite(tensor).all()) for tensor in model.state_dict().values())


def _resolved_execution(model: ModelConfig, config: TrainerConfig, optimizer) -> dict:
    """検証済みの CUDA Graph 設定から指定サイズの micro-batch で使う経路を求める。"""
    compiled = config.execution == "cuda-graph-fused-norm"
    attention = config.attention_backend
    packed_elements = config.micro_batch_size * model.encoder_tokens * 3 * model.attention_width
    if config.fuse_packed_attention and packed_elements < 2**31:
        attention = "packed-kernel"
        if (config.fuse_packed_qkv_bias_gradient and not model.qk_norm
                and any(i not in model.ffn_only_layers for i in range(0 if model.smolgen else 1, model.layers))):
            attention = "packed-kernel-bias-gradient"
    norm = "compiled" if compiled else "native"
    result = {
        "attention": attention,
        "attention_compiled": config.compile_attention,
        "ffn_compiled": config.compile_ffn,
        "ffn": "bias-gradient-kernel" if config.fuse_ffn_expand_bias_gradient else "native",
        "attention_residual_norm": "kernel" if config.fuse_attention_residual_norm else norm,
        "ffn_residual_norm": "kernel" if config.fuse_ffn_residual_norm and model.layers > 1 else "native",
        "final_residual_norm": "kernel" if config.fuse_final_residual_norm else "native",
    } if model.layers else {}
    if model.residual_conv_blocks:
        result["residual_conv_compiled"] = config.compile_residual_conv
    if config.fuse_smolgen_projection:
        result["smolgen_projection"] = "joint-qkv"
    if model.norm_placement == "post":
        result["ffn_residual_norm"] = norm
    if model.nested_blocks:
        result["attention_residual_norm"] = "native"
        result["inner_attention_residual_norm"] = norm
    if isinstance(optimizer, MuonAdamW):
        result["muon_matrices"], result["muon_symmetric_matrices"] = optimizer.matrix_counts()
    return result


def run_training(
    train_path: str | Path,
    validation_path: str | Path,
    run_dir: str | Path,
    model_config: ModelConfig,
    config: TrainerConfig,
    *,
    resume: str | Path | None = None,
    branch_from: str | Path | None = None,
    init_weights: str | Path | None = None,
    extra_metrics: bool = False,
) -> dict:
    """有限回だけ更新し、再開状態・v1 export checkpoint・held-out report を新規 run に保存する。

    branch_from は再開用ファイルの重み・optimizer・入力位置から、学習率の予定と重みの平均を変えて続ける。
    重みの平均は引き継がず、新しい設定で始め直す。
    init_weights は export checkpoint の重みから、入力の先頭で新しい学習を始める。
    """
    if config.compile_residual_conv and not model_config.residual_conv_blocks:
        raise TrainingError("compile_residual_conv requires residual_conv_blocks")
    if model_config.residual_conv_blocks:
        for name in ("fuse_packed_attention", "fuse_ffn_expand_bias_gradient"):
            if getattr(config, name):
                raise TrainingError(f"residual_conv_blocks cannot be combined with {name}")
        if config.execution == "cuda-graph-fused-norm":
            raise TrainingError("residual_conv_blocks cannot be combined with cuda-graph-fused-norm")
        if not model_config.layers and (config.compile_attention or config.compile_ffn):
            raise TrainingError("layers=0 cannot be combined with compile_attention or compile_ffn")
    if resume is not None and branch_from is not None:
        raise TrainingError("resume and branch_from are mutually exclusive")
    if init_weights is not None and (resume is not None or branch_from is not None):
        raise TrainingError("init_weights is mutually exclusive with resume and branch_from")
    if not model_config.position_features and any(
        getattr(config, name) != _OPTIONAL_SETTINGS[name] for name in ("max_game_ply", "entering_king_rule")
    ):
        raise TrainingError("max_game_ply and entering_king_rule require position_features")
    if not model_config.soft_policy_head and config.soft_policy_weight_scale != _OPTIONAL_SETTINGS["soft_policy_weight_scale"]:
        raise TrainingError("soft_policy_weight_scale requires soft_policy_head")
    for name in AUXILIARY_LOSSES:
        setting = f"{name}_loss_weight"
        if not getattr(model_config, f"{name}_head") and getattr(config, setting) != _OPTIONAL_SETTINGS[setting]:
            raise TrainingError(f"{setting} requires {name}_head")
    use_exits = bool(model_config.loop_steps or model_config.hl_gauss)
    if use_exits and (model_config.soft_policy_head or model_config.auxiliary_heads()):
        raise TrainingError("loop_steps and hl_gauss require main heads only")
    for option in (
        "soft_policy_head", "loop_steps", "hl_gauss", "move_geometry_bias",
        *model_config.auxiliary_heads(),
    ):
        if getattr(model_config, option) and (
            config.execution == "cuda-graph-fused-norm" or config.compile_ffn or config.compile_residual_conv
            or config.compile_attention or config.fuse_packed_attention
        ):
            raise TrainingError(
                f"{option} does not support block compilation or fused forward passes; "
                "use eager, compile, or plain cuda-graph"
            )
    if model_config.norm == "rmsnorm":
        for option in ("fuse_ffn_residual_norm", "fuse_attention_residual_norm", "fuse_final_residual_norm"):
            if getattr(config, option):
                raise TrainingError(f"{option} cannot be used with rmsnorm")
    if config.fuse_smolgen_projection and not (model_config.smolgen and model_config.packed_qkv):
        raise TrainingError("fuse_smolgen_projection requires smolgen and packed_qkv")
    if config.fuse_packed_attention and model_config.smolgen and not (
        config.tile_packed_attention_forward and config.tile_packed_attention_backward
    ):
        raise TrainingError("smolgen requires tile_packed_attention_forward and tile_packed_attention_backward "
                            "when fuse_packed_attention is enabled")
    if model_config.nested_blocks:
        if config.fuse_attention_residual_norm:
            raise TrainingError("fuse_attention_residual_norm requires FP32 residuals, but nested_blocks "
                                "runs attention only inside blocks with BF16 residuals")
        if config.fuse_ffn_residual_norm and model_config.layers == 1:
            raise TrainingError("fuse_ffn_residual_norm requires at least two outer layers with nested_blocks")
        for option in ("fuse_packed_qkv_bias_gradient", "fuse_ffn_expand_bias_gradient"):
            if getattr(config, option):
                raise TrainingError(f"{option} cannot be used with nested_blocks")
    if config.fuse_packed_qkv_bias_gradient:
        for option in ("rotary_position_2d", "gated_attention"):
            if getattr(model_config, option):
                raise TrainingError(f"fuse_packed_qkv_bias_gradient cannot be used with {option}")
    if model_config.norm_placement == "post" and (
        config.fuse_norm_cast or config.fuse_attention_residual_norm
        or config.fuse_ffn_residual_norm or config.fuse_final_residual_norm
    ):
        raise TrainingError("post-norm cannot be combined with fuse_norm_cast or fuse_*_residual_norm")
    if config.fuse_ffn_expand_bias_gradient and model_config.ffn_activation != "gelu":
        raise TrainingError(f"fuse_ffn_expand_bias_gradient does not support {model_config.ffn_activation}")
    if model_config.whole_board_channels and (config.fuse_packed_attention or config.fuse_ffn_expand_bias_gradient):
        raise TrainingError("whole_board_channels cannot be combined with fuse_packed_attention or fuse_ffn_expand_bias_gradient")
    if not model_config.linear_bias:
        for option in ("fuse_packed_qkv_bias_gradient", "fuse_ffn_expand_bias_gradient"):
            if getattr(config, option):
                raise TrainingError(f"{option} requires linear_bias")
    if model_config.hand_token_pool and (config.fuse_packed_attention or config.fuse_ffn_expand_bias_gradient):
        raise TrainingError("hand_token_pool cannot be combined with fuse_packed_attention or fuse_ffn_expand_bias_gradient")
    if config.fuse_packed_attention and model_config.relative_position_bias:
        raise TrainingError("fuse_packed_attention cannot be used with relative_position_bias")
    if config.fuse_ffn_expand_bias_gradient and model_config.ffn_depthwise_conv_kernel:
        raise TrainingError("fuse_ffn_expand_bias_gradient computes the FFN without the board convolution")
    if config.fuse_packed_qkv_bias_gradient and (
        model_config.width != 256 or config.micro_batch_size != 256 or model_config.layers < 2
    ):
        raise TrainingError("fuse_packed_qkv_bias_gradient requires width 256, micro-batch size 256 and at least two layers")
    if config.fuse_ffn_expand_bias_gradient:
        if model_config.width != 256 or model_config.ffn_width != 1024 or config.micro_batch_size != 256:
            raise TrainingError("fuse_ffn_expand_bias_gradient requires width 256, FFN width 1024 and micro-batch size 256")
        if torch.version.cuda is None:
            raise TrainingError("fuse_ffn_expand_bias_gradient requires NVIDIA CUDA")
    widths = ", ".join(map(str, RESIDUAL_NORM_WIDTHS[:-1])) + f" or {RESIDUAL_NORM_WIDTHS[-1]}"
    if config.fuse_ffn_residual_norm:
        if model_config.width not in RESIDUAL_NORM_WIDTHS or not model_config.packed_qkv:
            raise TrainingError(f"fuse_ffn_residual_norm requires width {widths} and packed QKV")
        if torch.version.cuda is None:
            raise TrainingError("fuse_ffn_residual_norm requires NVIDIA CUDA")
    if config.fuse_attention_residual_norm:
        if model_config.width not in RESIDUAL_NORM_WIDTHS:
            raise TrainingError(f"fuse_attention_residual_norm requires width {widths}")
        if torch.version.cuda is None:
            raise TrainingError("fuse_attention_residual_norm requires NVIDIA CUDA")
    if config.fuse_final_residual_norm:
        if model_config.width not in RESIDUAL_NORM_WIDTHS:
            raise TrainingError(f"fuse_final_residual_norm requires width {widths}")
        if torch.version.cuda is None:
            raise TrainingError("fuse_final_residual_norm requires NVIDIA CUDA")
    if config.fuse_packed_attention:
        if not model_config.packed_qkv or model_config.attention_width != 32 * model_config.heads:
            raise TrainingError("fuse_packed_attention requires packed QKV with a head width of 32")
        if torch.version.cuda is None:
            raise TrainingError("fuse_packed_attention requires NVIDIA CUDA")
    output = resolve_new_artifact(run_dir)
    if not output.is_relative_to(shogi_data_root() / "runs" / "rshogi-dl"):
        raise ArtifactPathError("training runs must be below $SHOGI_DATA/runs/rshogi-dl")
    setup_started = time.perf_counter()
    source_checkpoint = resume if resume is not None else branch_from
    datasets = _datasets(train_path, validation_path, config, check_dump=source_checkpoint is None)
    if model_config.auxiliary_heads() and not _has_auxiliary_targets(train_path):
        raise TrainingError(f"{', '.join(model_config.auxiliary_heads())} require training data with auxiliary targets")
    payload = load_resume(source_checkpoint) if source_checkpoint is not None else None
    saved_config = config
    if payload:
        progress, saved_config = _validate_resume(
            payload, config, model_config, datasets, branch=branch_from is not None,
        )
        if branch_from is not None and config.weight_average and config.weight_average_start_step <= progress["step"]:
            # 平均の状態は最初の採取が weight_average_start_step だった前提で保存・照合される。
            raise TrainingError("a branch must start weight averaging after the branch step")
    else:
        progress = {
            "step": 0, "optimizer_updates": 0, "policy_optimizer_updates": 0,
            "epoch": 0, "sample_cursor": 0, "samples_seen": 0,
        }
        if datasets["train"]["manifest"]["format"] == PSV_STREAM_FORMAT:
            progress["psv_cursor"] = 0
    initial_rate = _learning_rate_for_checkpoint(config, progress["step"])
    if payload:
        validate_scaler_state(payload["scaler_state"], enabled=config.precision == "fp16")
    initial_samples = progress["samples_seen"]
    initial_step = progress["step"]
    initial_updates = progress["optimizer_updates"]
    with _settings(config) as device:
        if config.fuse_ffn_expand_bias_gradient and torch.cuda.get_device_capability(device)[0] < 8:
            raise TrainingError("fuse_ffn_expand_bias_gradient requires NVIDIA CUDA compute capability 8.0 or later")
        if config.fuse_packed_attention_backward:
            properties = torch.cuda.get_device_properties(device)
            if properties.major < 8 or properties.shared_memory_per_block_optin < 64 * 1024:
                raise TrainingError("fuse_packed_attention_backward requires Ampere or newer and 64 KiB shared memory per block")
        if config.fuse_muon_symmetric_polynomial and (
            torch.version.hip is not None or torch.cuda.get_device_capability(device)[0] < 8
        ):
            raise TrainingError("fuse_muon_symmetric_polynomial requires NVIDIA CUDA compute capability 8.0 or later")
        uses_step_graph = config.execution in _STEP_GRAPH_EXECUTIONS
        model = SquareTransformer(model_config, attention_backend=config.attention_backend).to(device)
        init_weights_info = _initialize_weights(model, init_weights) if init_weights is not None else None
        average = None
        recent = None
        if model_config.residual_conv_blocks and config.weight_average:
            recent = RecentTokens.for_training(config.micro_batch_size, model_config.input_width)
        if config.weight_average is not None:
            average = WeightAverage(
                model, start_step=config.weight_average_start_step, every=config.weight_average_every,
                decay=config.ema_decay if config.weight_average == "ema" else None,
            )
        if config.optimizer == "adamw":
            optimizer = torch.optim.AdamW(
                decay_groups(model, model.parameters(), config.weight_decay, selective=config.selective_weight_decay),
                lr=config.learning_rate, weight_decay=config.weight_decay,
                betas=config.adamw_betas, eps=config.adamw_epsilon, fused=config.fused_optimizer,
                capturable=uses_step_graph,
            )
        elif config.optimizer == "nadam":
            optimizer = torch.optim.NAdam(
                model.parameters(), lr=config.learning_rate, weight_decay=config.weight_decay,
                betas=config.adamw_betas, eps=config.adamw_epsilon, momentum_decay=NADAM_MOMENTUM_DECAY,
                decoupled_weight_decay=True, foreach=False,
            )
        elif config.optimizer == "sgd":
            optimizer = TrainerSGD(
                model, lr=config.learning_rate, weight_decay=config.weight_decay,
                momentum=config.sgd_momentum, nesterov=config.sgd_nesterov,
            )
        else:
            optimizer = MuonAdamW(
                model, lr=config.learning_rate, muon_lr=config.muon_learning_rate,
                weight_decay=config.weight_decay, capturable=uses_step_graph,
                selective_weight_decay=config.selective_weight_decay,
                adamw_betas=config.adamw_betas, adamw_epsilon=config.adamw_epsilon, batched=config.optimizer == "batched-muon",
                fuse_symmetric_polynomial=config.fuse_muon_symmetric_polynomial,
            )
        scaler = torch.amp.GradScaler(
            "cuda", enabled=config.precision == "fp16",
            growth_factor=SCALER_GROWTH_FACTOR,
            backoff_factor=SCALER_BACKOFF_FACTOR,
            growth_interval=SCALER_GROWTH_INTERVAL,
        )
        if payload:
            try:
                model.load_state_dict(payload["model_state"], strict=True)
                if branch_from is None:
                    if ("averaging_state" in payload) != (average is not None):
                        raise ResumeError("weight average state differs from trainer configuration")
                    if average is not None:
                        average.load_state_dict(payload["averaging_state"], progress["step"])
                    if ("norm_statistics_tokens" in payload) != (recent is not None):
                        raise ResumeError("norm_statistics_tokens differs from trainer configuration")
                    if recent is not None:
                        recent.restore(
                            payload["norm_statistics_tokens"], samples_seen=progress["samples_seen"],
                            average_samples=average.samples,
                        )
                saved_optimizer = payload["optimizer_state"]
                # 保存された optimizer の param group は保存時の学習率と一致しないと読み込めない。
                saved_rate = _learning_rate_for_checkpoint(saved_config, progress["step"])
                if saved_rate != config.learning_rate:
                    _set_learning_rate(optimizer, config, saved_rate)
                if config.optimizer == "nadam":
                    load_nadam_state(optimizer, saved_optimizer, _parameter_update_counts(model, progress))
                elif config.optimizer == "sgd":
                    optimizer.load_training_state(saved_optimizer, _parameter_update_counts(model, progress))
                else:
                    if config.optimizer == "adamw":
                        validate_optimizer_groups(saved_optimizer, optimizer, "AdamW")
                    optimizer.load_state_dict(saved_optimizer)
                scaler.load_state_dict(payload["scaler_state"])
                _check_optimizer(optimizer, model, progress)
                if initial_rate != saved_rate:
                    _set_learning_rate(optimizer, config, initial_rate)
                restore_rng(payload["rng"], cuda=device.type == "cuda")
            except (TypeError, ValueError, RuntimeError, KeyError) as error:
                raise ResumeError(f"invalid training state: {error}") from error
        continuous_rate = bool(config.warmup_steps or config.cosine_end_step or config.linear_decay_end_step)
        rate_tensor = muon_rate_tensor = None
        if continuous_rate and uses_step_graph:
            rate_tensor = torch.tensor(initial_rate, dtype=torch.float32, device=device)
            if isinstance(optimizer, MuonAdamW):
                muon_rate_tensor = torch.tensor(
                    config.muon_learning_rate * (initial_rate / config.learning_rate), dtype=torch.float32, device=device,
                )

                def serialized_rates():
                    rate = _learning_rate_for_checkpoint(config, progress["step"])
                    return rate, config.muon_learning_rate * (rate / config.learning_rate)

                optimizer.use_rate_tensors(rate_tensor, muon_rate_tensor, serialized_rates)
            else:
                for group in optimizer.param_groups:
                    group["lr"] = rate_tensor

                def serialize_rate(_optimizer, state):
                    for group in state["param_groups"]:
                        group["lr"] = _learning_rate_for_checkpoint(config, progress["step"])
                    return state

                optimizer.register_state_dict_post_hook(serialize_rate)

        def fill_rate(rate: float) -> None:
            rate_tensor.fill_(rate)
            if muon_rate_tensor is not None:
                muon_rate_tensor.fill_(config.muon_learning_rate * (rate / config.learning_rate))
        if not _model_is_finite(model):
            raise TrainingError("model parameters are non-finite")
        auxiliary_heads = tuple(name.removesuffix("_head") for name in model_config.auxiliary_heads())
        if use_exits:
            forward = model.training_exits
        elif auxiliary_heads:
            forward = model.forward_with_auxiliary
        else:
            forward = model.forward_with_soft_policy if model_config.soft_policy_head else model
        if config.execution == "compile":
            execution = torch.compile(forward, backend="inductor", mode=config.compile_mode)
        elif config.compile_residual_conv or config.compile_ffn or config.compile_attention or config.fuse_packed_attention:
            execution = tuned_training_forward(
                model, config.micro_batch_size, fused_norm=config.execution == "cuda-graph-fused-norm",
                cast_norm=config.fuse_norm_cast, compile_ffn=config.compile_ffn, compile_attention=config.compile_attention,
                compile_residual_conv=config.compile_residual_conv,
                fuse_ffn_residual_norm=config.fuse_ffn_residual_norm,
                fuse_ffn_residual_norm_backward=config.fuse_ffn_residual_norm_backward,
                fuse_packed_attention=config.fuse_packed_attention,
                fuse_packed_attention_backward=config.fuse_packed_attention_backward,
                tile_packed_attention_backward=config.tile_packed_attention_backward,
                tile_packed_attention_forward=config.tile_packed_attention_forward,
                fuse_attention_residual_norm=config.fuse_attention_residual_norm,
                fuse_final_residual_norm=config.fuse_final_residual_norm,
                fuse_smolgen_projection=config.fuse_smolgen_projection,
                fuse_packed_qkv_bias_gradient=config.fuse_packed_qkv_bias_gradient,
                fuse_ffn_expand_bias_gradient=config.fuse_ffn_expand_bias_gradient,
                tile_packed_attention_short_key_first=config.tile_packed_attention_short_key_first,
                lookup_ffn_gelu_derivative=config.lookup_ffn_gelu_derivative,
            )
        elif config.execution == "cuda-graph-fused-norm":
            execution = compiled_residual_forward(
                model, cast_output=config.fuse_norm_cast, fuse_ffn_residual_norm=config.fuse_ffn_residual_norm,
                fuse_ffn_residual_norm_backward=config.fuse_ffn_residual_norm_backward,
                fuse_attention_residual_norm=config.fuse_attention_residual_norm,
                fuse_final_residual_norm=config.fuse_final_residual_norm,
            )
        else:
            execution = forward
        if uses_step_graph:
            resolved_execution = _resolved_execution(model_config, config, optimizer)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.mkdir()
        parent = output.parent
        data_root = shogi_data_root()
        while parent.is_relative_to(data_root):
            sync_directory(parent)
            if parent == data_root:
                break
            parent = parent.parent
        _write_json(output / "run.json", {
            "model_config": model_config.to_dict(), "trainer_config": _config_dict(config),
            "datasets": datasets, "resume": str(Path(resume).resolve()) if resume else None,
            **({"branch_from": str(Path(branch_from).resolve())} if branch_from else {}),
            **({"init_weights": init_weights_info} if init_weights_info is not None else {}),
            "training_status": TRAINING_STATUS,
        })
        setup_seconds = time.perf_counter() - setup_started
        model.train()
        train = datasets["train"]
        count = train["manifest"]["source_records"]
        mixed_policy = (
            train["manifest"]["format"] == PSV_STREAM_FORMAT and train["manifest"]["teacher_kind"] == "train-visits"
        )
        stream = count is None
        source = None
        log_soft = extra_metrics and model_config.soft_policy_head
        rolling = torch.zeros(3 + log_soft + len(auxiliary_heads), device=device)
        rolling_steps = 0
        finite = torch.ones((), dtype=torch.bool, device=device)
        recent_checkpoints: deque[tuple[int, Path]] = deque()
        pinned_steps = set(config.checkpoint_pin_steps)

        weighted_loss = (config.policy_loss_weight, config.value_loss_weight) != (1.0, 1.0)
        entropy_weight = config.policy_loss_weight * config.policy_entropy_weight
        parameters = tuple(model.parameters())
        gradient_norm = None

        def forward_loss(
            batch: Batch, *, fractions: tuple[float, float] | None = None,
            auxiliary_fractions: tuple[float, ...] | None = None,
            policy_weights: torch.Tensor | None = None,
        ) -> tuple[torch.Tensor, ...]:
            if config.mirror_augmentation:
                batch = mirror_batch(batch, torch.rand(batch.tokens.shape[0], device=batch.tokens.device) < 0.5)
            with _autocast(config):
                head_losses = []
                if use_exits:
                    loss = exit_loss(
                        execution(batch.tokens), batch, compute_policy_entropy=bool(entropy_weight),
                        policy_weights=policy_weights,
                    )
                elif auxiliary_heads:
                    if batch.moves_left is None:
                        raise TrainingError("training batch has no auxiliary targets")
                    policy, value, outputs = execution(batch.tokens)
                    if model_config.soft_policy_head:
                        auxiliary_loss = soft_policy_loss(outputs["soft_policy"], batch, policy_weights=policy_weights)
                    head_losses = [AUXILIARY_LOSSES[name](outputs[name], batch) for name in auxiliary_heads]
                elif model_config.soft_policy_head:
                    policy, value, soft = execution(batch.tokens)
                    auxiliary_loss = soft_policy_loss(soft, batch, policy_weights=policy_weights)
                else:
                    policy, value = execution(batch.tokens)
                if not use_exits:
                    loss = policy_value_loss(
                        policy, value, batch, compute_policy_entropy=bool(entropy_weight), policy_weights=policy_weights,
                    )
                policy_loss, value_loss, entropy = loss.policy, loss.value, loss.policy_entropy
                if fractions is not None:
                    policy_fraction, value_fraction = fractions
                    policy_loss = policy_loss * policy_fraction
                    value_loss = value_loss * value_fraction
                    if model_config.soft_policy_head:
                        auxiliary_loss = auxiliary_loss * policy_fraction
                    head_fractions = auxiliary_fractions or (value_fraction,) * len(head_losses)
                    head_losses = [loss * fraction for loss, fraction in zip(head_losses, head_fractions, strict=True)]
                    if entropy is not None:
                        entropy = entropy * policy_fraction
                if weighted_loss:
                    total = config.policy_loss_weight * policy_loss + config.value_loss_weight * value_loss
                else:
                    total = loss.total if fractions is None else policy_loss + value_loss
                if model_config.soft_policy_head:
                    total = total + (config.policy_loss_weight * config.soft_policy_weight_scale) * auxiliary_loss
                for name, head_loss in zip(auxiliary_heads, head_losses, strict=True):
                    total = total + getattr(config, f"{name}_loss_weight") * head_loss
                if entropy is not None:
                    total = total - entropy_weight * entropy
            parts = (total, policy_loss, value_loss)
            if log_soft:
                parts += (auxiliary_loss,)
            return parts + tuple(head_losses)

        def step_optimizer(has_policy: bool, measure_gradient: bool) -> torch.Tensor | None:
            clear_unused_policy_head_gradients(model, has_policy and config.policy_loss_weight > 0)
            norm = None
            if config.clip_grad_norm:
                scaler.unscale_(optimizer)
            if measure_gradient:
                norm = tensor_norm(p.grad for p in parameters if p.grad is not None)
                if config.precision == "fp16" and not config.clip_grad_norm:
                    norm = norm / scaler.get_scale()
            if config.clip_grad_norm:
                torch.nn.utils.clip_grad_norm_(parameters, config.clip_grad_norm)
            scaler.step(optimizer)
            scaler.update()
            return norm

        def update(
            batch: Batch, has_policy: bool, measure_gradient: bool = False, *,
            policy_weights: torch.Tensor | None = None,
        ) -> torch.Tensor | None:
            optimizer.zero_grad(set_to_none=True)
            parts = forward_loss(batch, policy_weights=policy_weights)
            finite.logical_and_(torch.isfinite(parts[0].detach()))
            scaler.scale(parts[0]).backward()
            norm = step_optimizer(has_policy, measure_gradient)
            rolling.add_(torch.stack([part.detach() for part in parts]))
            return norm

        def backward_graph_micro(
            batch: Batch, weight: float, policy_scale: torch.Tensor | None,
        ) -> torch.Tensor:
            if policy_scale is None:
                parts = forward_loss(batch)
                objective = parts[0] * weight
            else:
                parts = forward_loss(
                    batch, fractions=(1.0, weight), policy_weights=batch.policy_present * policy_scale,
                )
                objective = parts[0]
            scaler.scale(objective).backward()
            return torch.stack([part.detach() for part in parts])

        def finish_accumulation(totals: torch.Tensor, has_policy: bool, measure_gradient: bool) -> torch.Tensor | None:
            finite.logical_and_(torch.isfinite(totals[0]))
            norm = step_optimizer(has_policy, measure_gradient)
            rolling.add_(totals)
            return norm

        def accumulated_update(
            batches: tuple[Batch, ...], has_policy: bool, measure_gradient: bool,
        ) -> torch.Tensor | None:
            optimizer.zero_grad(set_to_none=True)
            samples = sum(batch.tokens.shape[0] for batch in batches)
            policy_counts = [batch.policy_rows.numel() for batch in batches]
            policy_samples = sum(policy_counts)
            totals = torch.zeros_like(rolling)
            # 補助の損失は教師のある行だけの平均なので、micro-batch ごとの教師のある行数の比で重み付けする。
            target_counts = [_auxiliary_target_counts(batch, auxiliary_heads) for batch in batches]
            target_totals = [sum(column) for column in zip(*target_counts, strict=True)]
            for batch, policy_count, counts in zip(batches, policy_counts, target_counts, strict=True):
                if config.execution == "compile" and config.compile_mode in _CUDAGRAPH_MODES:
                    torch.compiler.cudagraph_mark_step_begin()
                policy_fraction = policy_count / policy_samples if policy_samples else 0.0
                value_fraction = batch.tokens.shape[0] / samples
                auxiliary_fractions = tuple(
                    count / total if total else 0.0 for count, total in zip(counts, target_totals, strict=True)
                )
                parts = forward_loss(
                    _transfer(batch, device), fractions=(policy_fraction, value_fraction),
                    auxiliary_fractions=auxiliary_fractions,
                )
                scaler.scale(parts[0]).backward()
                totals.add_(torch.stack([part.detach() for part in parts]))
            return finish_accumulation(totals, has_policy, measure_gradient)

        # replay 後はクリップ前の勾配を読めないため、クリップする場合だけ graph 内で測る。
        graph_measures_gradient = extra_metrics and bool(config.clip_grad_norm)

        def graph_update(batch: Batch, policy_scale: torch.Tensor | None) -> torch.Tensor | None:
            policy_weights = None if policy_scale is None else batch.policy_present * policy_scale
            return update(batch, True, graph_measures_gradient, policy_weights=policy_weights)

        def make_graph():
            if not uses_step_graph:
                return None
            if config.gradient_accumulation_steps > 1:
                return AccumulatingStepGraph(
                    config.micro_batch_size, device, _transfer, parameters,
                    mixed_policy=mixed_policy,
                    accumulation_steps=config.gradient_accumulation_steps, prefetch_input=config.prefetch_input,
                    warm_update=lambda batches: accumulated_update(batches, True, graph_measures_gradient),
                    backward_micro=backward_graph_micro,
                    finish_update=lambda totals: finish_accumulation(totals, True, graph_measures_gradient),
                    metric_count=rolling.numel(),
                )
            return StepGraph(
                config.micro_batch_size, device, graph_update, _transfer, parameters,
                mixed_policy=mixed_policy, prefetch_input=config.prefetch_input,
            )

        graph = make_graph()
        graph_replays = 0
        active_rate = initial_rate
        pending_rates = iter(pair for pair in config.learning_rate_steps if pair[0] >= progress["step"])
        next_rate = next(pending_rates, None)
        _sync(device)
        started = time.perf_counter()
        reader = ThreadPoolExecutor(max_workers=1) if config.prefetch_input else nullcontext()
        input_marks = (
            _input_state_marks(config, train, progress) if config.save_input_state and stream and not progress["epoch"]
            else None
        )
        direct_source = (
            _training_stream(
                train, config.batch_size, progress, _load_input_state(resume) if stream else None, input_marks,
            )
            if stream and not progress["epoch"] else None
        )
        with (
            closing(direct_source) if direct_source is not None else nullcontext(),
            (output / "metrics.jsonl").open("x", encoding="utf-8") as metrics,
            reader as executor,
        ):
            def write_metrics() -> None:
                values = (rolling / rolling_steps).cpu().tolist()
                event = {
                    **progress, "amp_skipped_steps": progress["step"] - progress["optimizer_updates"],
                    "loss": values[0], "policy_loss": values[1], "value_loss": values[2],
                    "seconds": time.perf_counter() - started,
                }
                if log_soft:
                    event["soft_policy_loss"] = values[3]
                for index, name in enumerate(auxiliary_heads, start=3 + log_soft):
                    event[f"{name}_loss"] = values[index]
                if extra_metrics:
                    weight_norm = tensor_norm(p.detach() for p in parameters).item()
                    event["weight_norm"] = weight_norm if math.isfinite(weight_norm) else None
                if measure_gradient and gradient_norm is not None:
                    measured = gradient_norm.item()
                    event["gradient_norm"] = measured if math.isfinite(measured) else None
                if config.learning_rate_steps or continuous_rate:
                    event["learning_rate"] = active_rate
                metrics.write(json.dumps(event, sort_keys=True, allow_nan=False) + "\n")
                metrics.flush()
                rolling.zero_()

            while progress["step"] < config.max_steps:
                if stream and progress["epoch"]:
                    break
                if source is None:
                    source = _model_batches(direct_source if stream else iter_batches(
                        train["path"], config.batch_size, start_record=progress["sample_cursor"],
                    ), model_config, config)
                    if executor is not None:
                        source = _read_ahead(islice(source, config.max_steps - progress["step"]), executor)
                try:
                    batch = next(source)
                except StopIteration:
                    if not stream:
                        raise TrainingError("sharded dataset ended before its declared row count") from None
                    if not progress["samples_seen"]:
                        kind = "PSV" if "psv_cursor" in progress else "HCPE3"
                        raise TrainingError(f"{kind} manifest has no accepted training rows") from None
                    progress["epoch"] = 1
                    if rolling_steps:
                        _update_progress(optimizer, model, progress)
                        if not bool(finite.item()):
                            raise TrainingError("non-finite training loss")
                        write_metrics()
                    break
                samples = batch.tokens.shape[0]
                if recent is not None:
                    recent.append(batch.tokens)
                if config.cosine_end_step or config.linear_decay_end_step or progress["step"] < config.warmup_steps:
                    rate = _learning_rate_for_checkpoint(config, progress["step"] + 1)
                    if rate != active_rate:
                        active_rate = rate
                        if rate_tensor is None:
                            _set_learning_rate(optimizer, config, rate)
                        else:
                            fill_rate(rate)
                elif next_rate is not None and progress["step"] == next_rate[0]:
                    active_rate = next_rate[1]
                    next_rate = next(pending_rates, None)
                    if rate_tensor is not None:
                        fill_rate(active_rate)
                    else:
                        _set_learning_rate(optimizer, config, active_rate)
                    if graph is not None and rate_tensor is None:
                        # AdamW と Muon の scalar 学習率は capture 時の値が埋め込まれる。
                        _sync(device)
                        optimizer.zero_grad(set_to_none=True)
                        graph_replays += graph.replays
                        del graph
                        graph = make_graph()
                measure_gradient = extra_metrics and (progress["step"] + 1) % config.log_every == 0
                if config.gradient_accumulation_steps > 1:
                    micros = tuple(_micro_batches(batch, config.micro_batch_size))
                    if graph is None or not graph.try_update(micros):
                        gradient_norm = accumulated_update(micros, has_policy_targets(batch), measure_gradient)
                    elif measure_gradient:
                        gradient_norm = graph.gradient_norm()
                elif graph is None or not graph.try_update(batch):
                    has_policy = has_policy_targets(batch)
                    batch = _transfer(batch, device)
                    if config.execution == "compile" and config.compile_mode in _CUDAGRAPH_MODES:
                        torch.compiler.cudagraph_mark_step_begin()
                    gradient_norm = update(batch, has_policy, measure_gradient)
                elif measure_gradient:
                    gradient_norm = graph.gradient_norm()
                rolling_steps += 1
                progress["step"] += 1
                if graph is not None and progress["step"] - initial_step == _GRAPH_CHECK_STEPS:
                    warning = _graph_replay_warning(graph_replays + graph.replays, _GRAPH_CHECK_STEPS)
                    if warning:
                        print(f"warning: {warning}", file=sys.stderr)
                if average is not None:
                    average.sample(progress["step"])
                progress["sample_cursor"] += samples
                progress["samples_seen"] += samples
                if "psv_cursor" in progress:
                    progress["psv_cursor"] = psv_cursor(train["manifest"]["psv_fraction"], progress["sample_cursor"])
                if progress["sample_cursor"] == count:
                    progress["epoch"] += 1
                    progress["sample_cursor"] = 0
                    source = None
                if stream and samples < config.batch_size:
                    progress["epoch"] = 1
                log = progress["step"] % config.log_every == 0 or progress["step"] == config.max_steps or (
                    stream and progress["epoch"]
                )
                checkpoint = (
                    config.checkpoint_every
                    and progress["step"] % config.checkpoint_every == 0
                    and progress["step"] < config.max_steps
                )
                if log or checkpoint:
                    _update_progress(optimizer, model, progress)
                    if not bool(finite.item()):
                        raise TrainingError("non-finite training loss")
                if log:
                    write_metrics()
                    rolling_steps = 0
                if checkpoint:
                    if not _model_is_finite(model):
                        raise TrainingError("non-finite model parameters at checkpoint")
                    _check_optimizer(optimizer, model, progress)
                    step = progress["step"]
                    path = output / f"resume-{step:010d}.pt"
                    if input_marks is not None:
                        _save_input_state(path, input_marks, progress)
                    _checkpoint(path, model, optimizer, scaler, config, datasets, progress, average, recent)
                    if config.checkpoint_keep_latest is not None:
                        recent_checkpoints.append((step, path))
                        if len(recent_checkpoints) > config.checkpoint_keep_latest:
                            oldest_step, oldest_path = recent_checkpoints.popleft()
                            if oldest_step not in pinned_steps:
                                oldest_path.unlink()
                                _input_state_path(oldest_path).unlink(missing_ok=True)
                                sync_directory(output)
        _sync(device)
        training_seconds = time.perf_counter() - started
        if graph is not None:
            graph_replays += graph.replays
            optimizer.zero_grad(set_to_none=True)
            del graph
        _update_progress(optimizer, model, progress)
        if progress["step"] > initial_step and progress["optimizer_updates"] == initial_updates:
            raise TrainingError("no optimizer update completed in this segment")
        if not bool(finite.item()) or not _model_is_finite(model):
            raise TrainingError("final loss or model parameters are non-finite")
        _check_optimizer(optimizer, model, progress)
        if input_marks is not None:
            _save_input_state(output / "resume-final.pt", input_marks, progress)
        _checkpoint(output / "resume-final.pt", model, optimizer, scaler, config, datasets, progress, average, recent)
        export_checkpoint(output / "checkpoint.pt", model, optimizer, step=progress["step"], seed=config.seed)
        validation = evaluate(model, datasets["validation"]["path"], config, device, extra_metrics=extra_metrics)
        segment_samples = progress["samples_seen"] - initial_samples
        report = {
            "training_status": TRAINING_STATUS, "dataset_validation_only": config.validation_only,
            "cudagraphs_requested": (
                uses_step_graph
                or (config.execution == "compile" and config.compile_mode in _CUDAGRAPH_MODES)
            ),
            "trainer_config": _config_dict(config), "model_config": model_config.to_dict(),
            "datasets": datasets, "progress": progress,
            "amp_skipped_steps": progress["step"] - progress["optimizer_updates"],
            "setup_seconds": setup_seconds, "training_seconds": training_seconds,
            "segment_samples": segment_samples,
            "samples_per_second": segment_samples / training_seconds,
            **({"branch_from": str(Path(branch_from).resolve())} if branch_from else {}),
            **({"init_weights": init_weights_info} if init_weights_info is not None else {}),
            "validation": validation, "resume_checkpoint": "resume-final.pt",
            "export_checkpoint": "checkpoint.pt",
        }
        if uses_step_graph:
            report["cuda_graph_replayed_steps"] = graph_replays
            report["resolved_execution"] = resolved_execution
        if average is not None:
            report["weight_average_samples"] = average.samples
            if average.samples:
                model.load_state_dict(average.weights)
                if recent is not None:
                    recompute_batch_norm(
                        model, recent.snapshot(), config.micro_batch_size, _autocast(config),
                        mirror=config.mirror_augmentation,
                    )
                    if not _model_is_finite(model):
                        raise TrainingError("averaged model parameters or statistics are non-finite")
                export_checkpoint(output / "checkpoint-averaged.pt", model, None, step=average.last_step,
                                  seed=config.seed)
                report["averaged_checkpoint"] = "checkpoint-averaged.pt"
                report["averaged_validation"] = evaluate(
                    model, datasets["validation"]["path"], config, device, extra_metrics=extra_metrics,
                )
        _write_json(output / "report.json", report)
        return report


def main(argv: list[str] | None = None) -> int:
    """有限学習と再開の CLI を実行し、条件違反は終了 code 2 で返す。"""
    parser = argparse.ArgumentParser(description="教師データの有限学習・held-out評価・再開。")
    parser.add_argument("--train", required=True, help="sharded dataset directory または HCPE3 manifest file（1 pass）")
    parser.add_argument("--validation", required=True)
    parser.add_argument("--run-dir", required=True)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--resume")
    source.add_argument(
        "--branch-from", metavar="RESUME_CHECKPOINT",
        help="再開用ファイルから学習率の予定と重みの平均を変えて新しい run を始める",
    )
    source.add_argument(
        "--init-weights", metavar="CHECKPOINT",
        help="export checkpoint の重みから、入力の先頭で新しい run を始める",
    )
    parser.add_argument("--config", choices=sorted(NAMED_CONFIGS), default="initial")
    parser.add_argument("--model-config", help="layers/width/heads/ffn_width と任意のモデル設定（soft_policy_head など）を含む JSON object")
    parser.add_argument("--max-steps", type=int, required=True)
    parser.add_argument("--warmup-steps", type=int, default=0)
    parser.add_argument("--cosine-end-step", type=int, default=0)
    parser.add_argument("--cosine-min-ratio", type=float, default=0.1)
    parser.add_argument("--linear-decay-start-step", type=int, default=0)
    parser.add_argument(
        "--linear-decay-end-step", type=int, default=0,
        help="開始の試行数の後から学習率を線形に下げ、この試行数で learning_rate/(終了−開始) の更新を最後にする",
    )
    parser.add_argument("--batch-size", type=int, default=128, help="更新試行あたりの行数")
    parser.add_argument("--gradient-accumulation-steps", type=int, default=1, metavar="N",
                        help="1 回の更新試行に使う micro-batch 数（1..64、batch-size を割り切る値）")
    parser.add_argument("--learning-rate", type=float, default=1e-3)
    parser.add_argument("--learning-rate-step", dest="learning_rate_steps", action="append",
                        default=[], type=_parse_learning_rate_step, metavar="STEP:RATE",
                        help="STEP 回の更新試行後に RATE に下げる。複数指定可")
    parser.add_argument("--weight-decay", type=float, default=0.0)
    parser.add_argument(
        "--selective-weight-decay", action="store_true",
        help="bias・正規化の重み・位置埋め込みなど 1 次元以下の parameter と位置埋め込みには weight decay を掛けない",
    )
    parser.add_argument("--adamw-betas", "--betas", type=float, nargs=2, default=(0.9, 0.999), metavar=("BETA1", "BETA2"))
    parser.add_argument("--adamw-epsilon", "--epsilon", type=float, default=1e-8)
    parser.add_argument("--sgd-momentum", type=float, default=0.0)
    parser.add_argument("--sgd-nesterov", action="store_true")
    parser.add_argument("--clip-grad-norm", type=float, default=0.0)
    parser.add_argument("--soft-policy-weight-scale", type=float, default=_OPTIONAL_SETTINGS["soft_policy_weight_scale"],
                        help="主方策に対する補助方策の損失係数")
    for name, help_text in (
        ("opponent_policy", "相手の次の手の補助出力 (opponent_policy_head) の損失係数"),
        ("moves_left", "終局までの手数の補助出力 (moves_left_head) の損失係数"),
        ("game_end", "千日手・入玉宣言の補助出力 (game_end_head) の損失係数"),
    ):
        setting = f"{name}_loss_weight"
        parser.add_argument(
            f"--{setting.replace('_', '-')}", type=float, default=_OPTIONAL_SETTINGS[setting], help=help_text,
        )
    parser.add_argument("--policy-loss-weight", type=float, default=1.0)
    parser.add_argument("--policy-entropy-weight", type=float, default=0.0)
    parser.add_argument("--value-loss-weight", type=float, default=1.0)
    parser.add_argument("--weight-average", choices=("swa", "ema"))
    parser.add_argument("--weight-average-start-step", type=int, default=1)
    parser.add_argument("--weight-average-every", type=int, default=1)
    parser.add_argument("--ema-decay", type=float, default=0.999)
    parser.add_argument("--mirror-augmentation", action="store_true")
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--threads", type=int, default=1)
    parser.add_argument("--device", choices=("cpu", "cuda"), default="cpu")
    parser.add_argument("--attention-backend", choices=ATTENTION_BACKENDS, default="explicit")
    parser.add_argument("--execution", choices=_EXECUTIONS, default="eager")
    parser.add_argument("--compile-mode", choices=COMPILE_MODES, default="default")
    parser.add_argument("--compile-ffn", action="store_true")
    parser.add_argument("--compile-residual-conv", action="store_true")
    parser.add_argument("--fuse-ffn-expand-bias-gradient", action="store_true")
    parser.add_argument("--lookup-ffn-gelu-derivative", action="store_true")
    parser.add_argument("--compile-attention", action="store_true")
    parser.add_argument("--fuse-norm-cast", action="store_true")
    parser.add_argument("--fuse-ffn-residual-norm", action="store_true")
    parser.add_argument("--fuse-ffn-residual-norm-backward", action="store_true")
    parser.add_argument("--fuse-attention-residual-norm", action="store_true")
    parser.add_argument("--fuse-final-residual-norm", action="store_true")
    parser.add_argument("--fuse-packed-attention", action="store_true")
    parser.add_argument("--fuse-packed-attention-backward", action="store_true")
    parser.add_argument("--tile-packed-attention-backward", action="store_true")
    parser.add_argument("--tile-packed-attention-short-key-first", action="store_true")
    parser.add_argument("--tile-packed-attention-forward", action="store_true")
    parser.add_argument("--fuse-smolgen-projection", action="store_true")
    parser.add_argument("--fuse-packed-qkv-bias-gradient", action="store_true")
    parser.add_argument("--prefetch-input", action="store_true")
    parser.add_argument(
        "--save-input-state", action="store_true",
        help="比例混合の HCPE3 を読む学習で、checkpoint の横に読み出しの状態を書き、再開時の読み捨てを省く",
    )
    parser.add_argument("--precision", choices=("fp32", "tf32", "fp16", "bf16"), default="fp32")
    parser.add_argument("--fused-optimizer", action="store_true")
    parser.add_argument("--optimizer", choices=_OPTIMIZERS, default="adamw")
    parser.add_argument("--muon-learning-rate", type=float)
    parser.add_argument("--fuse-muon-symmetric-polynomial", action="store_true")
    parser.add_argument("--deterministic", action="store_true")
    parser.add_argument("--validation-only", action="store_true")
    parser.add_argument("--validation-batches", type=int, default=32, help="0 で全 held-out dataset")
    parser.add_argument("--checkpoint-every", type=int, default=0)
    parser.add_argument("--checkpoint-keep-latest", type=int, help="保持する直近の中間 checkpoint 数")
    parser.add_argument(
        "--checkpoint-pin-step", dest="checkpoint_pin_steps", action="append", type=int,
        help="直近の範囲を外れても保持する中間 checkpoint の試行数（複数指定可）",
    )
    parser.add_argument("--log-every", type=int, default=100)
    parser.add_argument("--extra-metrics", action="store_true", help="検証の追加指標と学習ログのノルムを記録する")
    parser.add_argument(
        "--max-game-ply", type=int, default=_OPTIONAL_SETTINGS["max_game_ply"],
        help="position_features の引き分けまでの手数に使う、引き分けになる手数の上限",
    )
    parser.add_argument(
        "--entering-king-rule", choices=sorted(token_features.ENTERING_KING_RULES),
        default=_OPTIONAL_SETTINGS["entering_king_rule"], help="position_features の入玉宣言に要る点数の規則",
    )
    args = parser.parse_args(argv)
    try:
        options = {field.name: getattr(args, field.name) for field in fields(TrainerConfig)}
        options["checkpoint_pin_steps"] = tuple(args.checkpoint_pin_steps or ())
        config = TrainerConfig(**options)
        model_config = (
            ModelConfig.from_dict(json.loads(args.model_config))
            if args.model_config else NAMED_CONFIGS[args.config]
        )
        report = run_training(
            args.train, args.validation, args.run_dir, model_config, config,
            resume=args.resume, branch_from=args.branch_from, init_weights=args.init_weights,
            extra_metrics=args.extra_metrics,
        )
        print(json.dumps(report, sort_keys=True, allow_nan=False))
    except (ArtifactPathError, DatasetError, ResumeError, TrainingError, ValueError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
