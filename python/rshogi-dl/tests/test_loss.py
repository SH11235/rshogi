from __future__ import annotations

import math
import unittest

import torch

from rshogi_dl.contract import POLICY_SIZE
from rshogi_dl.data import RecordError, collate, validate_record
from rshogi_dl.loss import (
    game_end_loss, moves_left_loss, opponent_policy_loss, policy_value_loss, soft_policy_loss,
)

from .support import empty_board_tokens


def record(legal: list[int], policy: list[list] | None, value: float) -> dict:
    return {"tokens": empty_board_tokens(), "legal_labels": legal, "policy": policy, "value": value}


def batch_of(*records: dict):
    return collate([validate_record(raw) for raw in records])


def logits_for(rows: int) -> tuple[torch.Tensor, torch.Tensor]:
    generator = torch.Generator().manual_seed(11)
    policy = torch.randn(rows, POLICY_SIZE, generator=generator, requires_grad=True)
    value = torch.randn(rows, 1, generator=generator, requires_grad=True)
    return policy, value


def bce(logit: float, target: float) -> float:
    probability = 1.0 / (1.0 + math.exp(-logit))
    return -(target * math.log(probability) + (1.0 - target) * math.log(1.0 - probability))


class PolicyValueLossTest(unittest.TestCase):
    def test_matches_manual_computation(self) -> None:
        batch = batch_of(
            record([10, 500, 2000], [[10, 3], [2000, 1]], 0.25),
            record([7, 8], [[8, 2.0]], 1.0),
        )
        policy, value = logits_for(2)
        loss = policy_value_loss(policy, value, batch)

        first = [policy[0, label].item() for label in (10, 500, 2000)]
        first_norm = math.log(sum(math.exp(x) for x in first))
        first_loss = -(0.75 * (first[0] - first_norm) + 0.25 * (first[2] - first_norm))
        second = [policy[1, label].item() for label in (7, 8)]
        second_loss = -(second[1] - math.log(sum(math.exp(x) for x in second)))
        expected_policy = (first_loss + second_loss) / 2
        expected_value = (bce(value[0, 0].item(), 0.25) + bce(value[1, 0].item(), 1.0)) / 2

        self.assertAlmostEqual(loss.policy.item(), expected_policy, places=5)
        self.assertAlmostEqual(loss.value.item(), expected_value, places=5)
        self.assertAlmostEqual(loss.total.item(), expected_policy + expected_value, places=5)

    def test_soft_policy_fourth_root_mask_and_missing_rows(self) -> None:
        batch = batch_of(record([10, 20, 30], [[10, 16], [20, 1]], 1),
                         record([10], None, 0), record([40, 50], [[40, 1]], 0))
        logits = torch.zeros(3, POLICY_SIZE)
        logits[0, 10] = math.log(4)
        logits[2, 0] = 1000
        logits.requires_grad_()
        loss = soft_policy_loss(logits, batch)
        weights = [(p + 1e-7) ** 0.25 for p in (16 / 17, 1 / 17, 0)]
        target = torch.tensor([w / sum(weights) for w in weights])
        expected = (math.log(6) - target[0].item() * math.log(4) + math.log(2)) / 2
        self.assertAlmostEqual(loss.item(), expected, places=6)
        loss.backward()
        expected_grad = torch.zeros_like(logits)
        expected_grad[0, [10, 20, 30]] = (torch.tensor([4, 1, 1]) / 6 - target) / 2
        one_hot_soft = torch.tensor([0.9825279, 0.0174721])
        expected_grad[2, [40, 50]] = (0.5 - one_hot_soft) / 2
        torch.testing.assert_close(logits.grad, expected_grad)
        empty = batch_of(record([], None, 0))
        self.assertEqual(soft_policy_loss(logits[:1], empty).item(), 0)

    def test_entropy_is_over_legal_moves_in_rows_with_policy(self) -> None:
        batch = batch_of(
            record([10, 500, 999], [[10, 1]], 0.25), record([7, 8], None, 1.0), record([12], [[12, 1]], 0.5),
        )
        policy, value = logits_for(3)
        loss = policy_value_loss(policy, value, batch, compute_policy_entropy=True)
        distribution = torch.softmax(policy[0, [10, 500, 999]], dim=0)
        expected = -(distribution * distribution.log()).sum() / 2
        torch.testing.assert_close(loss.policy_entropy, expected)
        (loss.total - 0.1 * loss.policy_entropy).backward()
        self.assertTrue(torch.isfinite(policy.grad).all())
        self.assertEqual(policy.grad[0].nonzero().flatten().tolist(), [10, 500, 999])
        self.assertFalse(bool(policy.grad[1:].any()))

    def test_entropy_is_stable_for_large_equal_logits(self) -> None:
        batch = batch_of(record([10, 500], [[10, 1]], 0.5))
        logits = torch.full((1, POLICY_SIZE), 1e8)
        loss = policy_value_loss(logits, torch.zeros((1, 1)), batch, compute_policy_entropy=True)
        self.assertAlmostEqual(loss.policy_entropy.item(), math.log(2), places=6)

    def test_illegal_logits_do_not_affect_loss_or_receive_gradient(self) -> None:
        batch = batch_of(record([10, 500], [[10, 1]], 0.5))
        policy, value = logits_for(1)
        baseline = policy_value_loss(policy, value, batch)
        baseline.total.backward()
        illegal = torch.ones(POLICY_SIZE, dtype=torch.bool)
        illegal[[10, 500]] = False
        self.assertEqual(policy.grad[0, illegal].abs().sum().item(), 0.0)
        self.assertGreater(policy.grad[0, ~illegal].abs().sum().item(), 0.0)

        shifted = policy.detach().clone()
        shifted[0, illegal] = 1e4
        moved = policy_value_loss(shifted, value.detach(), batch)
        self.assertEqual(moved.policy.item(), baseline.policy.item())

    def test_zero_weight_legal_move_with_extreme_logit_stays_finite(self) -> None:
        batch = batch_of(record([10, 500], [[10, 1], [500, 0]], 0.5))
        policy, value = logits_for(1)
        with torch.no_grad():
            policy[0, 500] = -1e30
        loss = policy_value_loss(policy, value, batch)
        loss.total.backward()
        self.assertTrue(torch.isfinite(loss.total))
        self.assertTrue(torch.isfinite(policy.grad).all())

    def test_all_policy_null_gives_zero_policy_loss_and_finite_value_gradient(self) -> None:
        batch = batch_of(record([10, 500], None, 0.0), record([], None, 1.0))
        policy, value = logits_for(2)
        loss = policy_value_loss(policy, value, batch)
        self.assertEqual(loss.policy.item(), 0.0)
        self.assertTrue(torch.isfinite(loss.total))
        self.assertEqual(loss.total.item(), loss.value.item())
        loss.total.backward()
        self.assertIsNone(policy.grad)
        self.assertTrue(torch.isfinite(value.grad).all())
        self.assertGreater(value.grad.abs().sum().item(), 0.0)

    def test_null_rows_are_excluded_from_policy_mean(self) -> None:
        with_policy = record([10, 500, 2000], [[10, 3], [2000, 1]], 0.25)
        # 合法手のない行と、合法手はあるが policy のない行。どちらも policy には寄与しない。
        mixed = batch_of(with_policy, record([], None, 0.5), record([3, 4], None, 0.75))
        alone = batch_of(with_policy)
        policy, value = logits_for(3)
        mixed_loss = policy_value_loss(policy, value, mixed)
        alone_loss = policy_value_loss(policy[:1], value[:1], alone)
        self.assertAlmostEqual(mixed_loss.policy.item(), alone_loss.policy.item(), places=6)
        mixed_loss.total.backward()
        self.assertTrue(torch.isfinite(policy.grad).all())
        self.assertTrue(torch.isfinite(value.grad).all())
        self.assertEqual(policy.grad[1:].abs().sum().item(), 0.0)
        self.assertGreater(value.grad[1:].abs().min().item(), 0.0)


if __name__ == "__main__":
    unittest.main()


class AuxiliaryLossTest(unittest.TestCase):
    def auxiliary_batch(self):
        rows = [(5, 40, 0x4), (None, 1, 0x8), (None, 0, 0)]
        return batch_of(*(
            {**record([1], None, 0.5), "opponent_label": opponent, "moves_left": moves, "end_flags": flags}
            for opponent, moves, flags in rows
        ))

    def test_losses_average_only_rows_with_targets(self):
        batch = self.auxiliary_batch()
        self.assertEqual(batch.opponent_label.tolist(), [5, -1, -1])
        logits = torch.zeros(3, POLICY_SIZE)
        logits[0, 5] = 2.0
        expected = -(2.0 - math.log(math.exp(2.0) + POLICY_SIZE - 1))
        self.assertAlmostEqual(opponent_policy_loss(logits, batch).item(), expected, places=5)

        # 40 手を 30 手と読む外れは尺度 20 で 0.5 = Huber の閾値、1 手を 1 手と読む行は 0。
        prediction = torch.tensor([30.0, 1.0, 123.0])
        self.assertAlmostEqual(moves_left_loss(prediction, batch).item(), (0.5 * 0.5**2) / 2, places=6)

        game_logits = torch.tensor([[0.0, 0.0], [1.0, -1.0], [9.0, 9.0]])
        expected = (2 * math.log(2) + bce(1.0, 0.0) + bce(-1.0, 1.0)) / 4
        self.assertAlmostEqual(game_end_loss(game_logits, batch).item(), expected, places=5)

    def test_rows_without_targets_give_zero_loss_and_gradient(self):
        batch = batch_of({**record([1], None, 0.5), "opponent_label": None, "moves_left": 0, "end_flags": 0})
        logits = torch.randn(1, POLICY_SIZE, requires_grad=True)
        loss = opponent_policy_loss(logits, batch)
        loss.backward()
        self.assertEqual(loss.item(), 0)
        self.assertEqual(logits.grad.abs().sum().item(), 0)
        self.assertEqual(moves_left_loss(torch.tensor([3.0]), batch).item(), 0)
        self.assertEqual(game_end_loss(torch.zeros(1, 2), batch).item(), 0)
        with self.assertRaisesRegex(ValueError, "auxiliary targets"):
            opponent_policy_loss(logits, batch_of(record([1], None, 0.5)))

    def test_records_validate_auxiliary_targets(self):
        base = record([1], None, 0.5)
        for invalid in (
            {"opponent_label": None, "moves_left": 0, "end_flags": 4},
            {"opponent_label": 3, "moves_left": 0, "end_flags": 0},
            {"opponent_label": POLICY_SIZE, "moves_left": 2, "end_flags": 0},
            {"opponent_label": None, "moves_left": 2, "end_flags": 1},
            {"opponent_label": None, "moves_left": 2},
        ):
            with self.subTest(invalid=invalid), self.assertRaises(RecordError):
                validate_record({**base, **invalid})
        with self.assertRaisesRegex(RecordError, "mix auxiliary"):
            batch_of(base, {**base, "opponent_label": None, "moves_left": 1, "end_flags": 0})
