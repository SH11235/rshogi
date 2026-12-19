from dataclasses import replace
import unittest

import cshogi
import onnxruntime
import torch

from rshogi_dl._optimizers import decay_groups
from rshogi_dl.data import collate, mirror_batch, validate_record
from rshogi_dl.export import example_inputs, onnx_bytes
from rshogi_dl.loss import exit_loss
from rshogi_dl.model import TEST_CONFIG, ExportModule, SquareTransformer
from .support import CORPUS, label_from_usi, synthetic_records


class TrainingOptionsTest(unittest.TestCase):
    def test_selected_files(self):
        batch = collate([validate_record(record) for record in synthetic_records(seed=3, count=2)])
        batch.tokens[:, 0] = 1
        batch.tokens[:, 72] = 2
        reflected = mirror_batch(batch, torch.tensor([True, False]))
        self.assertEqual(reflected.tokens[:, 0].tolist(), [2, 1])
        self.assertEqual(reflected.tokens[:, 72].tolist(), [1, 2])
        torch.testing.assert_close(reflected.tokens[1], batch.tokens[1])
        torch.testing.assert_close(reflected.legal_index[1], batch.legal_index[1])

    def test_reflected_legal_labels_and_auxiliary(self):
        for _, sfen in CORPUS:
            board = cshogi.Board(sfen)
            white = bool(board.turn)
            moves = [cshogi.move_to_usi(move) for move in board.legal_moves]
            if not moves:
                continue
            labels = [label_from_usi(move, white) for move in moves]
            record = dict(synthetic_records(seed=3, count=1)[0], legal_labels=labels,
                          policy=[[labels[0], 1]], moves_left=1, end_flags=0, opponent_label=labels[-1])
            batch = collate([validate_record(record)])
            mask = torch.tensor([True])
            reflected = mirror_batch(batch, mask)
            expected = [label_from_usi(move.translate(str.maketrans("123456789", "987654321")), white)
                        for move in moves]
            self.assertEqual(reflected.legal_index.tolist(), [expected])
            self.assertEqual(reflected.opponent_label.item(), expected[-1])
            self.assertTrue(torch.equal(reflected.tokens[:, 81:], batch.tokens[:, 81:]))
            restored = mirror_batch(reflected, mask)
            for name in ("tokens", "legal_index", "policy_target", "opponent_label"):
                torch.testing.assert_close(getattr(restored, name), getattr(batch, name))

    def test_shared_exits_histogram_and_geometry(self):
        config = replace(TEST_CONFIG, layers=8, loop_steps=3, hl_gauss=True, move_geometry_bias=True)
        model = SquareTransformer(config)
        groups = decay_groups(model, model.parameters(), 0.1, selective=True)
        self.assertEqual([group["weight_decay"] for group in groups
                          if any(p is model.step_embedding for p in group["params"])], [0.0])
        batch = collate([validate_record(dict(record, value=float(i)))
                         for i, record in enumerate(synthetic_records(seed=1, count=2))])
        exits = model.training_exits(batch.tokens)
        self.assertEqual(len(exits), 3)
        for policy, value in exits:
            value.retain_grad()
        exit_loss(exits, batch).total.backward()
        for _, value in exits:
            self.assertTrue(torch.isfinite(value.grad).all())
            self.assertGreater(value.grad.abs().sum(), 0)
        self.assertGreater(model.blocks[2].attention.relative_position_bias_table.grad.abs().sum(), 0)
        model.config = replace(config, loop_steps=2)
        policy, probability = ExportModule(model)(batch.tokens)
        torch.testing.assert_close(policy, exits[1][0])
        centers = (torch.arange(81) + 0.5) / 81
        torch.testing.assert_close(probability[:, 0], exits[1][1].softmax(1) @ centers)
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        session = onnxruntime.InferenceSession(onnx_bytes(model), options, providers=["CPUExecutionProvider"])
        tokens = example_inputs(model.config, 3)
        for actual, expected in zip(session.run(None, {"tokens": tokens.numpy()}), ExportModule(model)(tokens)):
            torch.testing.assert_close(torch.from_numpy(actual), expected, rtol=1e-4, atol=1e-5)
