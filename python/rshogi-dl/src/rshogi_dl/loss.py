"""policy / value の loss。"""

from __future__ import annotations

from dataclasses import dataclass

import torch
from torch.nn import functional

from .data import Batch


@dataclass(frozen=True)
class LossParts:
    """``total = policy + value``。"""

    total: torch.Tensor
    policy: torch.Tensor
    value: torch.Tensor
    policy_entropy: torch.Tensor | None = None


def _policy_inputs(logits, batch, rows, policy_weights):
    if policy_weights is not None:
        # 教師なし行にも有限の正規化項が必要。損失と勾配は行重み 0 で除外する。
        missing = ~batch.policy_present[:, None]
        legal = logits.gather(1, batch.legal_index).masked_fill(missing, 0.0)
        return legal, batch.legal_mask | missing, batch.policy_target
    return (
        logits.index_select(0, rows).gather(1, batch.legal_index.index_select(0, rows)),
        batch.legal_mask.index_select(0, rows),
        batch.policy_target.index_select(0, rows),
    )


def _policy_mean(losses, policy_weights):
    return losses.mean() if policy_weights is None else (losses * policy_weights).sum()


def soft_policy_loss(
    logits: torch.Tensor, batch: Batch, *, policy_weights: torch.Tensor | None = None,
) -> torch.Tensor:
    """方策教師のある行で、合法手 i の目標 q_i = (p_i + 1e-7)^(1/4) / Σ合法手 (p_j + 1e-7)^(1/4) との交差エントロピーを平均する。"""
    rows = batch.policy_rows
    if policy_weights is None and rows is None:
        rows = batch.policy_present.nonzero(as_tuple=True)[0]
    if policy_weights is None and rows.numel() == 0:
        return logits.new_zeros(())
    legal, mask, target = _policy_inputs(logits, batch, rows, policy_weights)
    log_prob = functional.log_softmax(legal.float().masked_fill(~mask, float("-inf")), dim=1)
    weights = (target + 1e-7).masked_fill(~mask, 0).pow(0.25)
    target = weights / weights.sum(dim=1, keepdim=True)
    return -_policy_mean((target * log_prob.masked_fill(~mask, 0)).sum(dim=1), policy_weights)


def policy_value_loss(
    policy_logits: torch.Tensor, value_logits: torch.Tensor, batch: Batch, *, compute_policy_entropy: bool = False,
    policy_weights: torch.Tensor | None = None,
) -> LossParts:
    """合法手内の soft-target cross entropy と、value logit への BCE を足す。

    policy は ``policy_present`` の行だけで平均する。該当行がなければ policy loss は 0。
    """
    if value_logits.size(1) == 81:
        # 区間外の質量を除き、端の教師でも重みの和を 1 に保つ。標準偏差は 0.75 区間。
        edges = torch.arange(82, device=batch.value.device, dtype=torch.float32)
        cdf = torch.special.ndtr((edges - batch.value[:, None].float() * 81) / 0.75)
        target = cdf.diff(dim=-1) / (cdf[:, -1:] - cdf[:, :1])
        value_loss = functional.cross_entropy(value_logits.float(), target)
    else:
        value_loss = functional.binary_cross_entropy_with_logits(value_logits.squeeze(1), batch.value)
    rows = batch.policy_rows
    if policy_weights is None and rows is None:
        rows = batch.policy_present.nonzero(as_tuple=True)[0]
    entropy = None
    if policy_weights is None and rows.numel() == 0:
        policy_loss = policy_logits.new_zeros(())
        if compute_policy_entropy:
            entropy = policy_loss
    else:
        legal_logits, mask, target = _policy_inputs(policy_logits, batch, rows, policy_weights)
        # 2187 全体へ -inf の mask を掛けて log_softmax すると、重み 0 との積が NaN になる。
        # 正規化項だけを mask 付きで求め、引かれる側は gather した有限の logit のままにする。
        log_normalizer = torch.logsumexp(legal_logits.masked_fill(~mask, float("-inf")), dim=1)
        log_probabilities = legal_logits - log_normalizer.unsqueeze(1)
        policy_loss = -_policy_mean((target * log_probabilities).sum(dim=1), policy_weights)
        if compute_policy_entropy:
            legal_log_prob = functional.log_softmax(
                legal_logits.float().masked_fill(~mask, float("-inf")), dim=1,
            ).masked_fill(~mask, 0.0)
            entropy = -_policy_mean((legal_log_prob.exp() * legal_log_prob).sum(dim=1), policy_weights)
    return LossParts(total=policy_loss + value_loss, policy=policy_loss, value=value_loss, policy_entropy=entropy)


# 終局までの手数は 20 手を 1 とする尺度で Huber 損失を取り、10 手より大きい外れを線形に抑える。
MOVES_LEFT_SCALE = 20.0
MOVES_LEFT_HUBER_DELTA = 10.0 / MOVES_LEFT_SCALE
# 終局の補助出力の並び: 千日手、入玉宣言。
GAME_END_FLAGS = (0x4, 0x8)


def _masked_mean(losses: torch.Tensor, present: torch.Tensor) -> torch.Tensor:
    # 行数で割る前に 1 以上へ丸め、教師の無い batch でも graph の形を変えずに 0 を返す。
    weights = present.to(losses.dtype)
    return (losses * weights).sum() / weights.sum().clamp_min(1.0)


def _require_auxiliary(batch: Batch) -> None:
    if batch.opponent_label is None or batch.moves_left is None or batch.end_flags is None:
        raise ValueError("auxiliary heads require training rows with auxiliary targets")


def opponent_policy_loss(logits: torch.Tensor, batch: Batch) -> torch.Tensor:
    """相手の次の手がある行で、2187 ラベル全体の softmax と次の手の交差エントロピーを平均する。"""
    _require_auxiliary(batch)
    labels = batch.opponent_label
    log_prob = functional.log_softmax(logits.float(), dim=1)
    picked = log_prob.gather(1, labels.clamp_min(0).unsqueeze(1)).squeeze(1)
    return _masked_mean(-picked, labels >= 0)


def moves_left_loss(prediction: torch.Tensor, batch: Batch) -> torch.Tensor:
    """対局の情報がある行で、終局までの手数を ``MOVES_LEFT_SCALE`` で割った Huber 損失を平均する。"""
    _require_auxiliary(batch)
    losses = functional.huber_loss(
        prediction.float() / MOVES_LEFT_SCALE, batch.moves_left / MOVES_LEFT_SCALE,
        reduction="none", delta=MOVES_LEFT_HUBER_DELTA,
    )
    return _masked_mean(losses, batch.moves_left > 0)


def game_end_targets(batch: Batch) -> torch.Tensor:
    """``[B, 2]`` の千日手・入玉宣言で終わった対局か。"""
    return torch.stack([(batch.end_flags & flag) != 0 for flag in GAME_END_FLAGS], dim=1).float()


def game_end_loss(logits: torch.Tensor, batch: Batch) -> torch.Tensor:
    """対局の情報がある行で、千日手・入玉宣言で終わるかの 2 つの BCE の平均を取る。"""
    _require_auxiliary(batch)
    losses = functional.binary_cross_entropy_with_logits(
        logits.float(), game_end_targets(batch), reduction="none",
    ).mean(dim=1)
    return _masked_mean(losses, batch.moves_left > 0)


AUXILIARY_LOSSES = {
    "opponent_policy": opponent_policy_loss,
    "moves_left": moves_left_loss,
    "game_end": game_end_loss,
}


def exit_loss(exits, batch: Batch, **options) -> LossParts:
    losses = [policy_value_loss(policy, value, batch, **options) for policy, value in exits]
    policy = torch.stack([loss.policy for loss in losses]).mean()
    value = torch.stack([loss.value for loss in losses]).mean()
    entropy = None
    if losses[0].policy_entropy is not None:
        entropy = torch.stack([loss.policy_entropy for loss in losses]).mean()
    return LossParts(policy + value, policy, value, entropy)
