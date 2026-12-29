"""盤上の残差畳み込みと推論用の正規化の融合。"""

from copy import deepcopy
import math

import torch
from torch import nn
from torch.nn import functional

from .contract import POLICY_CHANNELS, POLICY_SIZE, SQUARE_COUNT


class ChannelBatchNorm(nn.Module):
    def __init__(self, channels: int) -> None:
        super().__init__()
        self.weight = nn.Parameter(torch.ones(channels))
        self.bias = nn.Parameter(torch.zeros(channels))
        self.register_buffer("running_mean", torch.zeros(channels))
        self.register_buffer("running_var", torch.ones(channels))
        self.momentum = 0.1
        self.eps = 1e-5

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        return functional.batch_norm(
            x, self.running_mean, self.running_var, self.weight, self.bias, self.training, self.momentum, self.eps,
        )


class NormalizedConv(nn.Module):
    def __init__(self, width: int) -> None:
        super().__init__()
        self.width = width
        # Muon が行列として更新できるように、入力側の次元をまとめて持つ。
        self.weight = nn.Parameter(torch.empty(width, 9 * width))
        nn.init.kaiming_uniform_(self.weight, a=math.sqrt(5))
        self.norm = ChannelBatchNorm(width)
        self.folded: nn.Conv2d | None = None

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if self.folded is not None:
            return self.folded(x)
        kernel = self.weight.view(self.width, self.width, 3, 3)
        return self.norm(functional.conv2d(x, kernel, padding=1))


class ResidualConvBlock(nn.Module):
    def __init__(self, width: int) -> None:
        super().__init__()
        self.first = NormalizedConv(width)
        self.second = NormalizedConv(width)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        return torch.relu(x + self.second(torch.relu(self.first(x))))


class ResidualConvStage(nn.Module):
    def __init__(self, width: int, count: int, *, stem: bool) -> None:
        super().__init__()
        self.width = width
        self.stem = NormalizedConv(width) if stem else None
        self.blocks = nn.ModuleList(ResidualConvBlock(width) for _ in range(count))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        board = x.reshape(-1, 9, 9, self.width).permute(0, 3, 1, 2)
        if self.stem is not None:
            board = torch.relu(self.stem(board))
        for block in self.blocks:
            board = block(board)
        return board.permute(0, 2, 3, 1).reshape(-1, SQUARE_COUNT, self.width)


class SquareReadout(nn.Module):
    def __init__(self, width: int) -> None:
        super().__init__()
        self.weight = nn.Parameter(torch.empty(POLICY_CHANNELS, width))
        nn.init.kaiming_uniform_(self.weight, a=math.sqrt(5))
        self.norm = ChannelBatchNorm(POLICY_CHANNELS)
        self.folded: nn.Linear | None = None

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if self.folded is not None:
            h = self.folded(x)
        else:
            h = functional.linear(x, self.weight)
            h = self.norm(h.reshape(-1, POLICY_CHANNELS)).view(-1, SQUARE_COUNT, POLICY_CHANNELS)
        return torch.relu(h).reshape(-1, POLICY_SIZE)


@torch.no_grad()
def fold_batch_norm(model: nn.Module) -> nn.Module:
    """推論用の複製で、各投影に直後の正規化を融合する。"""
    result = deepcopy(model).eval()
    for layer in result.modules():
        if not isinstance(layer, (NormalizedConv, SquareReadout)):
            continue
        norm = layer.norm
        scale = norm.weight.double() / torch.sqrt(norm.running_var.double() + norm.eps)
        weight = (layer.weight.double() * scale[:, None]).float()
        bias = (norm.bias.double() - norm.running_mean.double() * scale).float()
        with torch.device("meta"):
            if isinstance(layer, NormalizedConv):
                folded = nn.Conv2d(layer.width, layer.width, 3, padding=1)
                weight = weight.view(layer.width, layer.width, 3, 3)
            else:
                folded = nn.Linear(weight.size(1), POLICY_CHANNELS)
        folded.weight = nn.Parameter(weight)
        folded.bias = nn.Parameter(bias)
        layer.folded = folded.eval()
    return result
