from dataclasses import replace
import unittest
from unittest import mock

import cshogi
import onnxruntime
import torch
from torch.nn import functional as F

from rshogi_dl import export
from rshogi_dl._optimizers import MuonAdamW
from rshogi_dl._residual_norm import compiled_residual_forward
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.contract import HAND_MAX_COUNTS
from rshogi_dl.expand import expand_model
from rshogi_dl.model import ExportModule, FromToPolicyHead, ModelConfig, SquareTransformer, TEST_CONFIG

from .cshogi_oracle import legal_labels_from_sfen, tokens_from_sfen
from .test_model import build, token_batch


BOARD = ModelConfig(
    layers=1, width=384, heads=12, ffn_width=576, packed_qkv=True, ffn_activation="mish",
    dense_activation="mish", norm_placement="post", norm_epsilon=0.001, residual_depth_scaling=True,
    weight_init="fan_avg", whole_board_channels=4, smolgen=True, smolgen_channels=12,
    smolgen_hidden=96, smolgen_codes=96, smolgen_norm=True, smolgen_shared_projection=True,
    value_square_channels=48, from_to_policy=True,
)
SMALL = replace(BOARD, layers=2, width=32, heads=4, ffn_width=48,
                smolgen_channels=2, smolgen_hidden=8, smolgen_codes=4, value_square_channels=4)


class BoardTest(unittest.TestCase):
    @torch.no_grad()
    def test_legal_policy_logits(self):
        torch.manual_seed(37)
        layouts = (
            "4k4/9/9/3P5/9/5p3/9/9/4K4",
            "4k4/9/9/2B1N1L2/9/4R1L2/9/9/4K4",
            "4k4/9/9/9/2+b3+r2/9/9/9/4K4",
            "4k4/9/9/9/2+B3+R2/9/9/9/4K4",
        )
        for config in (replace(TEST_CONFIG, from_to_policy=True), SMALL):
            length = config.encoder_tokens
            head = FromToPolicyHead(config).double()
            for side, hand in (("b", "RBGSNLP"), ("w", "rbgsnlp")):
                for layout in layouts:
                    sfen = f"{layout} {side} {hand} 1"
                    board = cshogi.Board(sfen)
                    tokens = torch.tensor([tokens_from_sfen(sfen)])
                    x = torch.randn(1, length, config.width, dtype=torch.double)
                    logits = head(x, tokens)
                    embedded = head.activation(head.embed(x[0]))
                    query = head.query(embedded)
                    key = head.key(embedded[:81])
                    for usi, label in legal_labels_from_sfen(sfen).items():
                        channel, dest = divmod(label, 81)
                        if "*" in usi:
                            piece = "PLNSBRG".index(usi[0])
                            if length == 96:
                                expected = query[81 + piece].dot(key[dest]) / config.width ** 0.5
                            else:
                                expected = head.drop.weight[piece].dot(key[dest])
                        else:
                            source = cshogi.move_from(board.move_from_usi(usi))
                            if side == "w":
                                source = 80 - source
                            expected = query[source].dot(key[dest]) / config.width ** 0.5
                            if usi.endswith("+"):
                                expected += head.promotion.weight[channel - 10].dot(key[dest])
                        torch.testing.assert_close(logits[0, label], expected, rtol=1e-10, atol=1e-11,
                                                   msg=f"{length} tokens, {sfen}, {usi}")

    def test_counts_and_broadcast(self):
        tokens = export.example_inputs(TEST_CONFIG, 4)
        tokens[1, 81:95] += torch.tensor(HAND_MAX_COUNTS * 2)
        tokens[2, 81] += 9
        tokens[3, 88] += 18
        model = build(replace(TEST_CONFIG, hand_count_broadcast=True))
        expected = torch.zeros(4, 76)
        expected[1] = 1
        expected[2, :9] = 1
        expected[3, 38:56] = 1
        torch.testing.assert_close(model.hand_counts(tokens, torch.float32), expected)
        base = build()
        torch.testing.assert_close(model(tokens), base(tokens), rtol=0, atol=0)
        with torch.no_grad():
            model.hand_feature_projection.weight.fill_(1)
        delta = model._embed(tokens) - base._embed(tokens)
        torch.testing.assert_close(delta[:, :81], expected.sum(1)[:, None, None].expand_as(delta[:, :81]))
        self.assertEqual(delta[:, 81:].count_nonzero(), 0)
        model.double()
        with torch.no_grad():
            model.hand_feature_projection.weight.normal_(std=0.02)
        expanded = expand_model(model, replace(model.config, layers=3, width=64, heads=8), seed=11)
        torch.testing.assert_close(expanded(tokens), model(tokens), rtol=1e-10, atol=1e-11)

    def test_fan_avg_uniform(self):
        model = build(BOARD, seed=41)
        block = model.blocks[0]
        board = model.whole_board_embedding
        q, k, v = block.attention.qkv.weight.chunk(3)
        for scale, weights in (
            (1, (q, k, model.policy_head.query.weight, board.dense.weight,
                 block.attention.smolgen.generate.weight, model.smolgen_projection.weight)),
            (8 ** -0.25, (v, block.attention.output.weight, block.ffn.expand.weight, block.ffn.project.weight,
                          board.ffn.expand.weight, board.ffn.project.weight)),
        ):
            for weight in weights:
                std = (2 * scale / sum(weight.shape)) ** 0.5
                self.assertAlmostEqual(weight.detach().std().item(), std, delta=0.03 * std)
        model = build(replace(TEST_CONFIG, weight_init="fan_avg", attack_features=True, position_features=True))
        self.assertEqual(model.square_feature_projection.weight.count_nonzero(), 0)
        self.assertEqual(model.position_feature_projection.weight.count_nonzero(), 0)

    def test_parameter_groups(self):
        model = build(SMALL)
        self.assertEqual(set(model.no_weight_decay_parameters()),
                         {model.whole_board_embedding.mult_gate, model.whole_board_embedding.add_gate})
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.01, weight_decay=0.1, capturable=False, batched=True)
        names = {p: name for name, p in model.named_parameters()}
        prefixes = ("blocks.", "smolgen_projection.", "whole_board_embedding.ffn.")
        expected = {name for p, name in names.items() if p.ndim == 2 and name.startswith(prefixes)}
        self.assertEqual({names[p] for p in optimizer._muon_parameters}, expected)

    def test_whole_board_embedding(self):
        model = build(SMALL).double()
        board = model.whole_board_embedding
        tokens = token_batch(17, 2)
        tokens[:, -1] = torch.tensor([119, 120])
        with torch.no_grad():
            board.mult_gate.normal_()
            board.add_gate.normal_()
        pieces = F.one_hot(tokens[:, :81], 29)[:, :, 1:].double()
        hands = model.hand_counts(tokens, torch.double)
        features = torch.cat((pieces.flatten(1), hands), dim=1)
        dense = board.dense(features).reshape(2, 81, -1)
        context = torch.cat((hands, (tokens[:, -1:] - 119).double()), dim=1)
        squares = torch.cat((pieces, context[:, None].expand(-1, 81, -1), dense), dim=2)
        x = board.norm(F.mish(board.square(squares))) * board.mult_gate.relu() + board.add_gate
        expected = board.ffn_norm(x + (2 * SMALL.layers) ** -0.25 * board.ffn(x))
        torch.testing.assert_close(model._embed(tokens), expected)

    def test_post_norm_and_shared_projection(self):
        model = build(SMALL).double()
        tokens = token_batch(14, 2)
        x = model._embed(tokens)
        alpha = (2 * SMALL.layers) ** -0.25

        def norm(layer, value):
            return F.layer_norm(value, layer.normalized_shape, layer.weight, layer.bias, 0.001)

        for block in model.blocks:
            attention = block.attention
            sm = attention.smolgen
            hidden = norm(sm.hidden_norm, F.silu(sm.hidden(sm.compress(x).flatten(1))))
            codes = norm(sm.generate_norm, F.silu(sm.generate(hidden)))
            dynamic = model.smolgen_projection(codes.view(2, 4, 4)).view(2, 4, 81, 81)
            q, k, v = attention.qkv(x).view(2, 81, 3, 4, 8).permute(2, 0, 3, 1, 4)
            weights = (q @ k.mT / 8 ** 0.5 + dynamic).softmax(-1)
            update = attention.output((weights @ v).transpose(1, 2).reshape_as(x))
            y = norm(block.attention_norm, x + alpha * update)
            x = norm(block.ffn_norm, y + alpha * block.ffn.project(F.mish(block.ffn.expand(y))))
        torch.testing.assert_close(model._encode(tokens), x, rtol=1e-10, atol=1e-11)

    @mock.patch("torch.compile", lambda fn, **_: fn)
    def test_training_forwards(self):
        tokens = token_batch(31, 2)
        for placement in ("pre", "post"):
            model = SquareTransformer(replace(SMALL, norm_placement=placement, ffn_only_layers=(0,)),
                                      attention_backend="sdpa")
            expected = model(tokens)
            torch.testing.assert_close(compiled_residual_forward(model)(tokens), expected)
            forward = tuned_training_forward(model, 2, fused_norm=False, compile_ffn=True, compile_attention=True)
            torch.testing.assert_close(forward(tokens), expected)

    def test_onnx_and_fusion(self):
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        for config in (SMALL, replace(TEST_CONFIG, hand_count_broadcast=True, from_to_policy=True)):
            model = build(config)
            if config.hand_count_broadcast:
                with torch.no_grad():
                    model.hand_feature_projection.weight.normal_(std=0.02)
            session = onnxruntime.InferenceSession(export.onnx_bytes(model, ort_fusion=True), options,
                                                   providers=["CPUExecutionProvider"])
            tokens = token_batch(11, 3)
            outputs = session.run(None, {"tokens": tokens.numpy()})
            for actual, expected in zip(outputs, ExportModule(model)(tokens), strict=True):
                torch.testing.assert_close(torch.from_numpy(actual), expected, rtol=1e-4, atol=1e-5)
