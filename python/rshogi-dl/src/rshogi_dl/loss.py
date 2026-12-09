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
