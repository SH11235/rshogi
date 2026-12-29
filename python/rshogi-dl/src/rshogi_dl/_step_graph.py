"""CUDA Graph replay for fixed-size training batches."""

from collections.abc import Callable, Iterable
from dataclasses import fields, replace

import torch
from torch.nn import functional

from .data import Batch


_WARMUP_STEPS = 4
_LEGAL_WIDTH = 512
_LEGAL_FIELDS = ("legal_index", "legal_mask", "policy_target")


def tensor_norm(tensors: Iterable[torch.Tensor]) -> torch.Tensor:
    """各テンソルの L2 ノルムを float64 で合算する。"""
    return torch.linalg.vector_norm(torch.stack([tensor.norm() for tensor in tensors]), dtype=torch.float64)


def _fixed_shape(batch: Batch, batch_size: int) -> bool:
    return (
        batch.tokens.shape[0] == batch_size and batch.policy_rows is not None
        and batch.legal_index.shape[1] <= _LEGAL_WIDTH
    )


def _eligible(batch: Batch, batch_size: int, mixed_policy: bool = False) -> bool:
    if not _fixed_shape(batch, batch_size):
        return False
    rows = batch.policy_rows.numel()
    return rows > 0 if mixed_policy else rows == batch_size


def _pad(batch: Batch) -> Batch:
    width = batch.legal_index.shape[1]
    if width == _LEGAL_WIDTH:
        return batch
    return replace(batch, **{
        name: functional.pad(getattr(batch, name), (0, _LEGAL_WIDTH - width))
        for name in _LEGAL_FIELDS
    })


class _InputCopies:
    def __init__(self, device: torch.device, prefetch: bool) -> None:
        self._device = device
        self._prefetch = prefetch
        self._frames: list[tuple[dict[str, torch.Tensor], torch.cuda.Event]] = []
        self._copies = 0

    def copy(self, batch: Batch, static: Batch) -> None:
        # 補助の教師の欄は入力が持たなければ None のまま。
        names = [field.name for field in fields(Batch) if getattr(batch, field.name) is not None]
        if not self._prefetch:
            for name in names:
                getattr(static, name).copy_(getattr(batch, name))
            return
        if not self._frames:
            self._frames = [
                ({name: torch.empty_like(getattr(batch, name), pin_memory=True) for name in names},
                 torch.cuda.Event())
                for _ in range(2)
            ]
        frame, copied = self._frames[self._copies % len(self._frames)]
        # A host buffer can be refilled only after its previous device copy completes.
        if self._copies >= len(self._frames):
            copied.synchronize()
        for name, host in frame.items():
            host.copy_(getattr(batch, name))
            getattr(static, name).copy_(host, non_blocking=True)
        copied.record(torch.cuda.current_stream(self._device))
        self._copies += 1


class StepGraph:
    def __init__(
        self,
        batch_size: int,
        device: torch.device,
        update: Callable[[Batch, torch.Tensor | None], torch.Tensor | None],
        transfer: Callable[[Batch, torch.device], Batch],
        parameters: tuple[torch.nn.Parameter, ...],
        *,
        mixed_policy: bool,
        prefetch_input: bool = False,
    ) -> None:
        self._batch_size = batch_size
        self._device = device
        self._update = update
        self._transfer = transfer
        self._parameters = parameters
        self._warm_stream = torch.cuda.Stream(device)
        self._warm_steps = 0
        self._policy_scale = torch.zeros((), device=device) if mixed_policy else None
        self._graph: torch.cuda.CUDAGraph | None = None
        self._static: Batch | None = None
        self._gradients: tuple[torch.Tensor | None, ...] = ()
        self._unclipped_norm: torch.Tensor | None = None
        self._inputs = _InputCopies(device, prefetch_input)
        self.replays = 0

    def gradient_norm(self) -> torch.Tensor:
        """直前に成功した try_update のクリップ前の勾配ノルムを返す。"""
        if self._unclipped_norm is not None:
            return self._unclipped_norm
        gradients = self._gradients if self._graph is not None else (p.grad for p in self._parameters)
        return tensor_norm(g for g in gradients if g is not None)

    def try_update(self, batch: Batch) -> bool:
        if not _eligible(batch, self._batch_size, mixed_policy=self._policy_scale is not None):
            return False
        batch = _pad(batch)
        if self._warm_steps < _WARMUP_STEPS:
            current = torch.cuda.current_stream(self._device)
            self._warm_stream.wait_stream(current)
            # cuDNN の実行計画はスレッドごとに保存されるため、準備と記録の逆伝播を同じスレッドで行う。
            with torch.cuda.stream(self._warm_stream), torch.autograd.set_multithreading_enabled(False):
                self._unclipped_norm = self._update(self._transfer(batch, self._device), None)
            current.wait_stream(self._warm_stream)
            self._warm_steps += 1
        else:
            if self._policy_scale is not None:
                self._policy_scale.fill_(1 / batch.policy_rows.numel())
                batch = replace(batch, policy_rows=batch.policy_rows[:0])
            if self._graph is None:
                self._static = self._transfer(batch, self._device)
                self._graph = torch.cuda.CUDAGraph()
                with (
                    torch.autograd.set_multithreading_enabled(False),
                    torch.cuda.graph(self._graph, stream=self._warm_stream),
                ):
                    self._unclipped_norm = self._update(self._static, self._policy_scale)
                # Eager fallback can replace .grad while replay still uses its captured buffers.
                self._gradients = tuple(parameter.grad for parameter in self._parameters)
            else:
                self._inputs.copy(batch, self._static)
            self._graph.replay()
            self.replays += 1
        return True


class AccumulatingStepGraph:
    def __init__(
        self,
        micro_batch_size: int,
        device: torch.device,
        transfer: Callable[[Batch, torch.device], Batch],
        parameters: tuple[torch.nn.Parameter, ...],
        *,
        mixed_policy: bool,
        accumulation_steps: int,
        prefetch_input: bool,
        warm_update: Callable[[tuple[Batch, ...]], torch.Tensor | None],
        backward_micro: Callable[[Batch, float, torch.Tensor | None], torch.Tensor],
        finish_update: Callable[[torch.Tensor], torch.Tensor | None],
        metric_count: int,
    ) -> None:
        self._micro_batch_size = micro_batch_size
        self._device = device
        self._transfer = transfer
        self._parameters = parameters
        self._steps = accumulation_steps
        self._warm_update = warm_update
        self._backward_micro = backward_micro
        self._finish_update = finish_update
        self._metric_count = metric_count
        self._inputs = _InputCopies(device, prefetch_input)
        self._warm_stream = torch.cuda.Stream(device)
        self._warm_steps = 0
        self._policy_scale = torch.zeros((), device=device) if mixed_policy else None
        self._micro_graph: torch.cuda.CUDAGraph | None = None
        self._finish_graph: torch.cuda.CUDAGraph | None = None
        self._static: Batch | None = None
        self._totals: torch.Tensor | None = None
        self._unclipped_norm: torch.Tensor | None = None
        self._buffers: list[torch.Tensor] = []
        self._micro_gradients: list[torch.Tensor] = []
        self._step_gradients: tuple[torch.Tensor | None, ...] = ()
        self.replays = 0

    def gradient_norm(self) -> torch.Tensor:
        """直前に成功した try_update のクリップ前の勾配ノルムを返す。"""
        if self._unclipped_norm is not None:
            return self._unclipped_norm
        gradients = self._step_gradients if self._finish_graph is not None else (p.grad for p in self._parameters)
        return tensor_norm(g for g in gradients if g is not None)

    def try_update(self, batches: tuple[Batch, ...]) -> bool:
        if len(batches) != self._steps or any(
            not _fixed_shape(batch, self._micro_batch_size) for batch in batches
        ):
            return False
        policy_count = sum(batch.policy_rows.numel() for batch in batches)
        if not policy_count or (self._policy_scale is None and policy_count != self._micro_batch_size * self._steps):
            return False
        if self._warm_steps < _WARMUP_STEPS:
            current = torch.cuda.current_stream(self._device)
            self._warm_stream.wait_stream(current)
            # cuDNN の実行計画はスレッドごとに保存されるため、準備と記録の逆伝播を同じスレッドで行う。
            with torch.cuda.stream(self._warm_stream), torch.autograd.set_multithreading_enabled(False):
                self._unclipped_norm = self._warm_update(tuple(_pad(batch) for batch in batches))
            current.wait_stream(self._warm_stream)
            self._warm_steps += 1
        else:
            if self._policy_scale is not None:
                self._policy_scale.fill_(1 / policy_count)
            if self._micro_graph is not None:
                # クリップなしのノルム計測に使うため、累積勾配は次の replay 直前まで残す。
                torch._foreach_zero_(self._buffers)
            for batch in batches:
                batch = _pad(batch)
                if self._policy_scale is not None:
                    batch = replace(batch, policy_rows=batch.policy_rows[:0])
                if self._micro_graph is None:
                    self._capture(batch)
                else:
                    self._inputs.copy(batch, self._static)
                self._micro_graph.replay()
            self._finish_graph.replay()
            self.replays += 1
        return True

    def _capture(self, batch: Batch) -> None:
        self._static = self._transfer(batch, self._device)
        # capture 外の領域は、両方の graph が参照する間は再利用されないよう保持する。
        self._totals = torch.zeros(self._metric_count, device=self._device)
        buffers = [torch.zeros_like(parameter) for parameter in self._parameters]
        weight = 1 / self._steps
        self._micro_graph = torch.cuda.CUDAGraph()
        for parameter in self._parameters:
            parameter.grad = None
        with (
            torch.autograd.set_multithreading_enabled(False),
            torch.cuda.graph(self._micro_graph, stream=self._warm_stream),
        ):
            parts = self._backward_micro(self._static, weight, self._policy_scale)
            for parameter, buffer in zip(self._parameters, buffers, strict=True):
                if parameter.grad is not None:
                    self._buffers.append(buffer)
                    self._micro_gradients.append(parameter.grad)
            # grad=None で capture し、各 replay の勾配を専用バッファに加える。
            torch._foreach_add_(self._buffers, self._micro_gradients)
            self._totals.add_(parts, alpha=weight if self._policy_scale is None else 1.0)
        for parameter, buffer in zip(self._parameters, buffers, strict=True):
            if parameter.grad is not None:
                parameter.grad = buffer
        # micro graph を任意回リプレイできるよう、optimizer の一時領域とは pool を共有しない。
        self._finish_graph = torch.cuda.CUDAGraph()
        with torch.cuda.graph(self._finish_graph, stream=self._warm_stream):
            self._unclipped_norm = self._finish_update(self._totals)
            self._totals.zero_()
        self._step_gradients = tuple(parameter.grad for parameter in self._parameters)
