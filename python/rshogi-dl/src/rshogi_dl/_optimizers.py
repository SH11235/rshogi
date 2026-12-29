"""Muon updates for hidden linear weights with AdamW for the remainder."""

from collections import Counter, defaultdict

from functools import lru_cache
from struct import Struct

import torch

from .trainer_checkpoint import ResumeError


def _symmetric_shape(shape, count):
    return min(shape) == 256 and max(shape) % 32 == 0 and count * 256 * 256 < 2**31


class BatchedMuon(torch.optim.Muon):
    def __init__(self, params, *, lr, weight_decay, fuse_symmetric_polynomial=False):
        super().__init__(params, lr=lr, weight_decay=weight_decay, nesterov=True, adjust_lr_fn="match_rms_adamw")
        self._symmetric_polynomial = None
        if fuse_symmetric_polynomial:
            try:
                from ._muon_symmetric import symmetric_polynomial
            except ImportError as error:
                raise ValueError("fuse_muon_symmetric_polynomial requires CUDA Triton") from error
            self._symmetric_polynomial = symmetric_polynomial

    @torch.no_grad()
    def step(self, closure=None):
        if closure is not None:
            raise ValueError("batched Muon does not take a closure")
        for group in self.param_groups:
            shapes = defaultdict(list)
            for parameter in group["params"]:
                if parameter.grad is not None:
                    shapes[parameter.shape].append(parameter)
            a, b, c = group["ns_coefficients"]
            momentum = group["momentum"]
            for shape, parameters in shapes.items():
                gradients = [p.grad for p in parameters]
                buffers = []
                for parameter in parameters:
                    state = self.state[parameter]
                    if "momentum_buffer" not in state:
                        state["momentum_buffer"] = torch.zeros_like(parameter)
                    buffers.append(state["momentum_buffer"])
                torch._foreach_lerp_(buffers, gradients, 1 - momentum)
                update = torch.stack(torch._foreach_lerp(gradients, buffers, momentum)).bfloat16()
                if shape[0] > shape[1]:
                    update = update.mT
                norm = torch.linalg.vector_norm(update, dim=(-2, -1), keepdim=True)
                update.div_(norm.clamp_min_(group["eps"]))
                symmetric = self._symmetric_polynomial
                if symmetric is not None and (
                    not update.is_cuda or not _symmetric_shape(shape, len(parameters))
                ):
                    symmetric = None
                for _ in range(group["ns_steps"]):
                    gram = torch.bmm(update, update.mT)
                    if symmetric is None:
                        polynomial = torch.baddbmm(gram, gram, gram, beta=b, alpha=c)
                    else:
                        polynomial = symmetric(gram, linear=b, quadratic=c)
                    update = torch.baddbmm(update, polynomial, update, beta=a)
                if shape[0] > shape[1]:
                    update = update.mT
                lr = group["lr"]
                if group["weight_decay"]:
                    torch._foreach_mul_(parameters, 1 - lr * group["weight_decay"])
                rate = lr * (0.2 * max(shape) ** 0.5)
                if isinstance(rate, torch.Tensor):
                    # CUDA Graph で学習率を tensor にしたときは alpha に渡せないので更新量へ掛ける。
                    torch._foreach_add_(parameters, tuple(update.float().mul_(-rate).unbind()))
                else:
                    torch._foreach_add_(parameters, tuple(update.float().unbind()), alpha=-rate)


def validate_optimizer_groups(saved, optimizer, label) -> None:
    expected = optimizer.state_dict()["param_groups"]
    if (
        type(saved) is not dict or set(saved) != {"state", "param_groups"}
        or type(saved["state"]) is not dict or saved["param_groups"] != expected
    ):
        raise ResumeError(f"{label} parameter groups differ from configuration")
    indices = {index for group in expected for index in group["params"]}
    if any(type(index) is not int or index not in indices for index in saved["state"]):
        raise ResumeError(f"unknown {label} parameter in optimizer state")


def _validate_momentum(state, parameter, *, optimizer) -> None:
    if type(state) is not dict or set(state) != {"momentum_buffer"}:
        raise ResumeError(f"invalid {optimizer} state fields")
    buffer = state["momentum_buffer"]
    if (
        not isinstance(buffer, torch.Tensor) or buffer.shape != parameter.shape
        or buffer.dtype != parameter.dtype or not bool(torch.isfinite(buffer).all())
    ):
        raise ResumeError(f"invalid {optimizer} momentum buffer")


def _validate_adaptive_moments(state, parameter, updates, *, optimizer, serialized):
    for name in ("exp_avg", "exp_avg_sq"):
        value = state[name]
        if (
            not isinstance(value, torch.Tensor) or value.shape != parameter.shape
            or value.dtype != parameter.dtype or not bool(torch.isfinite(value).all())
        ):
            raise ResumeError(f"invalid {optimizer} moments")
        if name == "exp_avg_sq" and bool((value < 0).any()):
            raise ResumeError(f"{optimizer} second moments must be non-negative")
        if updates == 0 and bool((value != 0).any()):
            raise ResumeError(f"unupdated {optimizer} moments must be zero")
    step = state["step"]
    if (
        not isinstance(step, torch.Tensor) or step.numel() != 1
        or not bool(torch.isfinite(step).all())
        or (serialized and (step.ndim != 0 or step.dtype != torch.float32))
    ):
        raise ResumeError(f"invalid {optimizer} step")
    value = step.item()
    if value < 0 or value != int(value):
        raise ResumeError(f"invalid {optimizer} step")
    if updates is not None and int(value) != updates:
        raise ResumeError(f"{optimizer} step differs from recorded parameter update count")


def validate_adamw_state(state, parameter, updates=None, *, serialized=False) -> None:
    if type(state) is not dict or set(state) != {"step", "exp_avg", "exp_avg_sq"}:
        raise ResumeError("unexpected AdamW state")
    _validate_adaptive_moments(state, parameter, updates, optimizer="AdamW", serialized=serialized)


_FLOAT32 = Struct("=f")
NADAM_MOMENTUM_DECAY = 0.004


@lru_cache(maxsize=16)
def _nadam_momentum_product(beta1, updates):
    def round_f32(value):
        return _FLOAT32.unpack(_FLOAT32.pack(value))[0]

    product = 1.0
    for step in range(1, updates + 1):
        factor = beta1 * (1.0 - 0.5 * 0.96 ** (step * NADAM_MOMENTUM_DECAY))
        next_product = round_f32(product * round_f32(factor))
        # The factor is nondecreasing and at most 1, so a rounded fixed point persists.
        if next_product == product:
            break
        product = next_product
    return product


def validate_nadam_state(state, parameter, updates, beta1):
    if type(state) is not dict or set(state) != {"step", "exp_avg", "exp_avg_sq", "mu_product"}:
        raise ResumeError("unexpected NAdam state")
    _validate_adaptive_moments(state, parameter, updates, optimizer="NAdam", serialized=True)
    product = state["mu_product"]
    if (
        state["step"].device.type != "cpu"
        or not isinstance(product, torch.Tensor) or product.device.type != "cpu"
        or product.layout != torch.strided or product.ndim != 0 or product.dtype != torch.float32
        or product.item() != _nadam_momentum_product(beta1, updates)
    ):
        raise ResumeError("NAdam momentum product differs from recorded parameter update count")


def load_nadam_state(optimizer, saved, updates_by_parameter):
    validate_optimizer_groups(saved, optimizer, "NAdam")
    products = {}
    for saved_group, live_group in zip(saved["param_groups"], optimizer.param_groups, strict=True):
        for index, parameter in zip(saved_group["params"], live_group["params"], strict=True):
            if index in saved["state"]:
                state = saved["state"][index]
                validate_nadam_state(state, parameter, updates_by_parameter[parameter], live_group["betas"][0])
                products[parameter] = state["mu_product"].clone()
    optimizer.load_state_dict(saved)
    # The generic loader moves mu_product to the parameter device, unlike eager NAdam initialization.
    for parameter, product in products.items():
        optimizer.state[parameter]["mu_product"] = product


class TrainerSGD(torch.optim.SGD):
    def __init__(self, model, *, lr, weight_decay, momentum, nesterov):
        super().__init__(
            model.parameters(), lr=lr, weight_decay=weight_decay, momentum=momentum,
            nesterov=nesterov, fused=False,
        )
        self._value_parameter = model.value_head[-1].weight
        self._policy_parameter = model.policy_progress_parameter()
        self.updates = 0
        self.policy_updates = 0

    def step(self, closure=None):
        loss = super().step(closure)
        self.updates += self._value_parameter.grad is not None
        self.policy_updates += self._policy_parameter.grad is not None
        return loss

    def state_dict(self):
        return {
            **super().state_dict(),
            "updates": self.updates, "policy_updates": self.policy_updates,
        }

    def _validate_buffers(self, states, group_parameters, updates_by_parameter):
        expected = {
            key for key, parameter in group_parameters.items()
            if self.param_groups[0]["momentum"] and updates_by_parameter[parameter]
        }
        if states.keys() != expected:
            raise ResumeError("SGD momentum coverage differs from recorded update counts")
        for key, state in states.items():
            _validate_momentum(state, group_parameters[key], optimizer="SGD")

    def validate_state(self, updates_by_parameter):
        parameters = self.param_groups[0]["params"]
        self._validate_buffers(self.state, {parameter: parameter for parameter in parameters}, updates_by_parameter)

    def load_training_state(self, saved, updates_by_parameter):
        if type(saved) is not dict:
            raise ResumeError("invalid SGD optimizer state")
        state = {key: value for key, value in saved.items() if key not in ("updates", "policy_updates")}
        validate_optimizer_groups(state, self, "SGD")
        for key, parameter in (("updates", self._value_parameter), ("policy_updates", self._policy_parameter)):
            if type(saved.get(key)) is not int or saved[key] != updates_by_parameter[parameter]:
                raise ResumeError("SGD optimizer receipts differ from recorded update counts")
        indices = state["param_groups"][0]["params"]
        parameters = self.param_groups[0]["params"]
        self._validate_buffers(state["state"], dict(zip(indices, parameters, strict=True)), updates_by_parameter)
        super().load_state_dict(state)
        self.updates = saved["updates"]
        self.policy_updates = saved["policy_updates"]


def decay_groups(model, parameters, weight_decay, *, selective):
    """selective では 1 次元以下の parameter と位置の parameter、盤上の畳み込みの重みを weight decay 0 の群に分ける。

    畳み込みの重みは恒等写像から始めるので、0 へ引くと畳み込みの無い MLP からも離れてしまう。
    """
    parameters = list(parameters)
    if not selective:
        return parameters
    positional = {id(p) for p in (*model.no_weight_decay_parameters(), *model.board_conv_parameters())}
    exempt = [p for p in parameters if p.ndim < 2 or id(p) in positional]
    exempt_ids = {id(p) for p in exempt}
    return [
        {"params": [p for p in parameters if id(p) not in exempt_ids], "weight_decay": weight_decay},
        {"params": exempt, "weight_decay": 0.0},
    ]


class MuonAdamW:
    def __init__(
        self, model, *, lr, muon_lr, weight_decay, capturable, batched, fuse_symmetric_polynomial=False,
        adamw_betas=(0.9, 0.999), adamw_epsilon=1e-8, selective_weight_decay=False,
    ):
        groups = model.parameter_groups()
        selected = {p for key in ("attention", "ffn") for p in groups[key] if p.ndim == 2}
        selected.update(p for p in groups.get("residual_conv", []) if p.ndim == 2)
        adamw, muon = [], []
        for name, parameter in model.named_parameters():
            (muon if parameter in selected else adamw).append((name, parameter))
        self._names = {"adamw": [name for name, _ in adamw], "muon": [name for name, _ in muon]}
        self.adamw_parameters = tuple(p for _, p in adamw)
        self._muon_parameters = tuple(p for _, p in muon)
        self._adamw = torch.optim.AdamW(
            decay_groups(model, self.adamw_parameters, weight_decay, selective=selective_weight_decay),
            lr=lr, weight_decay=weight_decay, betas=adamw_betas, eps=adamw_epsilon,
            fused=True, capturable=capturable,
        )
        # state_dict は param group の順に番号を振るので、名前もその順に並べる。
        names = {id(parameter): name for name, parameter in adamw}
        self._names["adamw"] = [names[id(p)] for group in self._adamw.param_groups for p in group["params"]]
        if batched:
            self._muon = BatchedMuon(
                self._muon_parameters, lr=muon_lr, weight_decay=weight_decay,
                fuse_symmetric_polynomial=fuse_symmetric_polynomial,
            )
        else:
            self._muon = torch.optim.Muon(
                self._muon_parameters, lr=muon_lr, weight_decay=weight_decay, adjust_lr_fn="match_rms_adamw",
            )

    @property
    def state(self):
        return self._adamw.state

    def matrix_counts(self) -> tuple[int, int]:
        """Muon の対象行列数と対称行列カーネルで更新する行列数を返す。"""
        total = len(self._muon_parameters)
        if not isinstance(self._muon, BatchedMuon) or self._muon._symmetric_polynomial is None:
            return total, 0
        shapes = Counter(p.shape for p in self._muon_parameters if p.is_cuda)
        return total, sum(count for shape, count in shapes.items() if _symmetric_shape(shape, count))

    def set_learning_rates(self, adamw_rate, muon_rate):
        for optimizer, rate in ((self._adamw, adamw_rate), (self._muon, muon_rate)):
            for group in optimizer.param_groups:
                group["lr"] = rate

    def use_rate_tensors(self, adamw_rate, muon_rate, serialized_rates):
        """学習率を device 上の tensor で与え、保存時は serialized_rates() の (AdamW, Muon) の値を書く。"""
        if not isinstance(self._muon, BatchedMuon):
            raise ValueError("tensor learning rates require batched Muon")
        for index, (optimizer, rate) in enumerate(((self._adamw, adamw_rate), (self._muon, muon_rate))):
            for group in optimizer.param_groups:
                group["lr"] = rate

            def serialize(_optimizer, state, index=index):
                for group in state["param_groups"]:
                    group["lr"] = serialized_rates()[index]
                return state

            optimizer.register_state_dict_post_hook(serialize)

    def zero_grad(self, *, set_to_none):
        self._adamw.zero_grad(set_to_none=set_to_none)
        self._muon.zero_grad(set_to_none=set_to_none)

    def step(self):
        self._adamw.step()
        self._muon.step()

    def state_dict(self):
        return {"parameter_names": self._names, "adamw": self._adamw.state_dict(), "muon": self._muon.state_dict()}

    def load_state_dict(self, saved):
        if type(saved) is not dict or set(saved) != {"parameter_names", "adamw", "muon"}:
            raise ResumeError("invalid hybrid optimizer state fields")
        if saved["parameter_names"] != self._names:
            raise ResumeError("hybrid optimizer parameter order differs")
        validate_optimizer_groups(saved["adamw"], self._adamw, "AdamW")
        validate_optimizer_groups(saved["muon"], self._muon, "Muon")
        # state_dict の番号は param group の順に振り直される。
        ordered = [parameter for group in self._adamw.param_groups for parameter in group["params"]]
        for index, state in saved["adamw"]["state"].items():
            validate_adamw_state(state, ordered[index], serialized=True)
        for index, state in saved["muon"]["state"].items():
            _validate_momentum(state, self._muon_parameters[index], optimizer="Muon")
        self._adamw.load_state_dict(saved["adamw"])
        self._muon.load_state_dict(saved["muon"])

    def validate_muon(self, updates):
        expected = set(self._muon_parameters) if updates else set()
        if set(self._muon.state) != expected:
            raise ResumeError("Muon momentum coverage differs from training progress")
        for parameter, state in self._muon.state.items():
            _validate_momentum(state, parameter, optimizer="Muon")
