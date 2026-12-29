"""平均した重みで BatchNorm の統計を求めるための学習入力。"""

import torch

from ._residual_conv import ChannelBatchNorm
from .contract import TOKEN_COUNT, TOKEN_ID_RANGES
from .data import mirror_tokens
from .trainer_checkpoint import ResumeError


_MIN_ROWS = 65_536


class RecentTokens:
    def __init__(self, capacity: int, columns: int):
        self.rows = torch.empty((capacity, columns), dtype=torch.int32, device="cpu")
        self.size = self.end = 0

    @classmethod
    def for_training(cls, micro_batch_size: int, columns: int):
        batches = (_MIN_ROWS + micro_batch_size - 1) // micro_batch_size
        return cls(batches * micro_batch_size, columns)

    def append(self, tokens: torch.Tensor) -> None:
        capacity = len(self.rows)
        tokens = tokens[-capacity:]
        first = min(len(tokens), capacity - self.end)
        self.rows[self.end:self.end + first].copy_(tokens[:first])
        if first < len(tokens):
            self.rows[:len(tokens) - first].copy_(tokens[first:])
        self.end = (self.end + len(tokens)) % capacity
        self.size = min(self.size + len(tokens), capacity)

    def snapshot(self) -> torch.Tensor:
        if self.size < len(self.rows):
            return self.rows[:self.size].clone()
        return torch.cat((self.rows[self.end:], self.rows[:self.end]))

    def restore(self, tokens: torch.Tensor, *, samples_seen: int, average_samples: int) -> None:
        if (
            not isinstance(tokens, torch.Tensor) or tokens.device.type != "cpu"
            or tokens.layout != torch.strided or tokens.dtype != torch.int32
            or tokens.ndim != 2 or tokens.shape[1] != self.rows.shape[1]
            or len(tokens) > min(len(self.rows), samples_seen)
            or (average_samples > 0 and not len(tokens))
        ):
            raise ResumeError("invalid norm_statistics_tokens")
        ids = tokens[:, :TOKEN_COUNT]
        low, high = tokens.new_tensor(TOKEN_ID_RANGES).T
        if (ids < low).any() or (ids > high).any():
            raise ResumeError("invalid token ID in norm_statistics_tokens")
        self.append(tokens)


@torch.no_grad()
def recompute_batch_norm(model, tokens, micro_batch_size, autocast, *, mirror):
    device = next(model.parameters()).device
    norms = [layer for layer in model.modules() if isinstance(layer, ChannelBatchNorm)]
    training = model.training
    limit = len(tokens) - len(tokens) % micro_batch_size or len(tokens)
    try:
        model.train()
        with autocast:
            for i, start in enumerate(range(0, limit, micro_batch_size)):
                batch = tokens[start:start + micro_batch_size].to(device=device, dtype=torch.int64)
                if mirror:
                    indices = torch.arange(start, start + len(batch), device=device)
                    batch = mirror_tokens(batch, indices % 2 == 1)
                for layer in norms:
                    layer.momentum = 1 / (i + 1)
                model(batch)
    finally:
        for layer in norms:
            layer.momentum = 0.1
        model.train(training)
