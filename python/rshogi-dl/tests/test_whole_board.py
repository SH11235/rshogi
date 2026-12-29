from collections import Counter
from dataclasses import replace
from hashlib import sha256
import os
from pathlib import Path
import unittest
from unittest import mock

import cshogi
import onnx
import onnxruntime
import torch
from torch.nn import functional as F

from rshogi_dl import export
from rshogi_dl._optimizers import MuonAdamW
from rshogi_dl._residual_norm import compiled_residual_forward
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.checkpoint import load_checkpoint, save_checkpoint
from rshogi_dl.contract import HAND_MAX_COUNTS
from rshogi_dl.expand import ExpandError, check_expansion, expand_model
from rshogi_dl.loss import policy_value_loss
from rshogi_dl.model import ExportModule, FromToPolicyHead, ModelConfig, SquareTransformer, TEST_CONFIG
from rshogi_dl.sharded import convert_jsonl
from rshogi_dl.trainer import TrainerConfig, TrainingError, _initialize_weights, run_training
from rshogi_dl.trainer_checkpoint import load_resume

from .cshogi_oracle import legal_labels_from_sfen, tokens_from_sfen
from .support import artifact_tempdir, synthetic_records, write_jsonl
from .test_model import build, token_batch
from .test_model_loss_compile import make_batch


BOARD = ModelConfig(
    layers=6, width=384, heads=12, ffn_width=576, packed_qkv=True, ffn_activation="mish",
    dense_activation="mish", norm_placement="post", norm_epsilon=0.001, residual_depth_scaling=True,
    weight_init="fan_avg", whole_board_channels=192, smolgen=True, smolgen_channels=12,
    smolgen_hidden=96, smolgen_codes=96, smolgen_norm=True, smolgen_shared_projection=True,
    value_square_channels=48, from_to_policy=True,
)
SMALL = replace(BOARD, layers=2, width=32, heads=4, ffn_width=48, whole_board_channels=4,
                smolgen_channels=2, smolgen_hidden=8, smolgen_codes=4, value_square_channels=4)


class BoardTest(unittest.TestCase):
    def test_default_equivalence(self):
        explicit = replace(TEST_CONFIG, hand_count_broadcast=False, dense_activation="gelu", norm_placement="pre",
                           norm_epsilon=1e-5, residual_depth_scaling=False, weight_init="fan_in_uniform",
                           whole_board_channels=0, smolgen_channels=4, smolgen_hidden=64, smolgen_codes=16,
                           smolgen_norm=False, smolgen_shared_projection=False, value_square_channels=0,
                           from_to_policy=False)
        self.assertEqual(explicit.to_dict(), dict(layers=2, width=32, heads=4, ffn_width=128))
        first = build(TEST_CONFIG, seed=0)
        self.assertEqual(sha256(torch.get_rng_state().numpy().tobytes()).hexdigest(),
                         "4346d8445936f5fc91f354fe91b604c755327cb20ee528a8107a2d935bf776cf")
        self.assertEqual(first.config.to_dict(), dict(layers=2, width=32, heads=4, ffn_width=128))
        state = first.state_dict()
        self.assertEqual(sha256("\n".join(state).encode()).hexdigest(),
                         "68a3d07fdf6f62ff636e32c4c911cd79013a9f60978bae0787aa73d6ec09dae3")
        second = build(explicit, seed=0)
        self.assertEqual(list(first.state_dict()), list(second.state_dict()))
        torch.testing.assert_close(first.state_dict(), second.state_dict(), rtol=0, atol=0)
        tokens = token_batch(13, 3)
        torch.testing.assert_close(first(tokens), second(tokens), rtol=0, atol=0)
        data = export.onnx_bytes(first)
        self.assertEqual(data, export.onnx_bytes(second))
        graph = onnx.load_from_string(data).graph
        self.assertEqual(Counter(node.op_type for node in graph.node), Counter(
            Constant=25, Add=21, MatMul=17, Reshape=9, Transpose=9, Identity=8, Mul=8,
            LayerNormalization=5, Div=3, Erf=3, Gather=2, Softmax=2, Gemm=2, Slice=1, Sigmoid=1,
        ))
        if torch.__version__.split("+")[0] == "2.14.0" and onnx.__version__ == "1.23.2":
            # normal_ の結果は CPU の命令セットに依存するため、バイト列の比較には二進分数を使う。
            for i, tensor in enumerate(state.values()):
                values = (torch.arange(tensor.numel()) + i) % 127 - 63
                tensor.copy_(values.reshape_as(tensor) / 1024)
            self.assertEqual(sha256(export.onnx_bytes(first)).hexdigest(),
                             "dc21276337c46c74a122ad9921936c5ce26cdae07c17694762916034ee7676ba")

    def test_all_legal_sources(self):
        head = FromToPolicyHead(BOARD).double()
        scores = torch.arange(1, 81 * 81 + 1, dtype=torch.double).view(1, 81, 81)
        seen = set()
        for side in ("b", "w"):
            for layout in ("4k4/9/9/2B1N1L2/9/4R1L2/9/9/4K4",
                           "4k4/9/9/9/2+b3+r2/9/9/9/4K4", "4k4/9/9/9/2+B3+R2/9/9/9/4K4"):
                sfen = f"{layout} {side} - 1"
                board = cshogi.Board()
                board.set_sfen(sfen)
                tokens = torch.tensor([tokens_from_sfen(sfen)])
                moves = head._direction_scores(scores, tokens)[0]
                for usi, label in legal_labels_from_sfen(sfen).items():
                    channel, dest = divmod(label, 81)
                    source = cshogi.move_from(board.move_from_usi(usi))
                    if side == "w":
                        source = 80 - source
                    seen.add(int(tokens[0, source]))
                    if channel >= 10:
                        seen.add("promotion")
                    self.assertEqual(moves[channel % 10, dest].item(), source * 81 + dest + 1, (sfen, usi))
        self.assertTrue({2, 3, 5, 6, 13, 14, "promotion"} <= seen)

    @torch.no_grad()
    def test_legal_policy_logits(self):
        torch.manual_seed(37)
        for length in (96, 84):
            config = replace(TEST_CONFIG, from_to_policy=True, hand_token_pool=length == 84)
            self.assertEqual(config.encoder_tokens, length)
            head = FromToPolicyHead(config).double()
            for side, hand in (("b", "RBGSNLP"), ("w", "rbgsnlp")):
                sfen = f"4k4/9/9/3P5/9/5p3/9/9/4K4 {side} {hand} 1"
                board = cshogi.Board(sfen)
                tokens = torch.tensor([tokens_from_sfen(sfen)])
                x = torch.randn(1, length, config.width, dtype=torch.double)
                logits = head(x, tokens)
                self.assertEqual(logits.shape, (1, 2187))
                embedded = F.gelu(head.embed(x[0]))
                query = head.query(embedded)
                key = head.key(embedded[:81])
                channels = set()
                for usi, label in legal_labels_from_sfen(sfen).items():
                    channel, dest = divmod(label, 81)
                    channels.add(channel)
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
                self.assertTrue({0, 10, *range(20, 27)} <= channels)

    def test_promotion_and_drop_channels(self):
        tokens = token_batch(23, 2)
        for config in (BOARD, replace(TEST_CONFIG, hand_token_pool=True), TEST_CONFIG):
            head = FromToPolicyHead(config).double()
            x = torch.randn(2, config.encoder_tokens, config.width, dtype=torch.double)
            result = head(x, tokens).view(2, 27, 81)
            e = head.activation(head.embed(x))
            key = head.key(e[:, :81])
            torch.testing.assert_close(result[:, 10:20] - result[:, :10], head.promotion(key).mT)
            if config.encoder_tokens == 96:
                self.assertIsNone(head.drop)
                expected = head.query(e[:, 81:88]) @ key.mT / config.width ** 0.5
                x[:, 88:] += 2
                torch.testing.assert_close(head(x, tokens).view_as(result), result)
                x[:, 81:88] += 1
            else:
                expected = head.drop(key).mT
                with torch.no_grad():
                    head.drop.weight.zero_()
            torch.testing.assert_close(result[:, 20:], expected)
            changed = head(x, tokens).view_as(result)
            torch.testing.assert_close(changed[:, :20], result[:, :20])
            self.assertFalse(torch.equal(changed[:, 20:], result[:, 20:]))
            with torch.no_grad():
                head.promotion.weight.zero_()
            plain = head(x, tokens).view_as(result)
            torch.testing.assert_close(plain[:, :10], plain[:, 10:20])
            torch.testing.assert_close(plain[:, :10], result[:, :10])
            torch.testing.assert_close(plain[:, 20:], changed[:, 20:])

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
        with torch.no_grad():
            model.hand_feature_projection.weight.fill_(1)
        delta = model._embed(tokens) - base._embed(tokens)
        torch.testing.assert_close(delta[:, :81], expected.sum(1)[:, None, None].expand_as(delta[:, :81]))
        self.assertEqual(delta[:, 81:].count_nonzero(), 0)
        with artifact_tempdir() as root:
            path = save_checkpoint(Path(root) / "base.pt", base, torch.optim.AdamW(base.parameters()), seed=0, step=0)
            restored = build(model.config, seed=23)
            _initialize_weights(restored, path)
            torch.testing.assert_close(restored(tokens), base(tokens), rtol=0, atol=0)
        model.double()
        with torch.no_grad():
            model.hand_feature_projection.weight.normal_(std=0.02)
        expanded = expand_model(model, replace(model.config, layers=3, width=64, heads=8), seed=11)
        torch.testing.assert_close(expanded(tokens), model(tokens), rtol=1e-10, atol=1e-11)

    def test_broadcast_zero_and_feature_rows(self):
        tokens = token_batch(4, 3)
        for config in (TEST_CONFIG, replace(TEST_CONFIG, weight_init="fan_avg", smolgen=True),
                       replace(TEST_CONFIG, hand_token_pool=True, input_conv_kernel=3, attack_features=True)):
            base = build(config)
            model = build(replace(config, hand_count_broadcast=True))
            torch.testing.assert_close(model(tokens), base(tokens), rtol=0, atol=0)
            self.assertIn(id(model.hand_feature_projection.weight), map(id, model.parameter_groups()["input_features"]))
            with torch.no_grad():
                model.hand_feature_projection.weight.normal_()
            rows = export.example_inputs(config, 2)
            rows[:, 81] += 15
            torch.testing.assert_close(model.forward_rows(rows.byte()), model(rows[:, :96].long()))

    def test_size_initialization_and_gradients(self):
        for packed in (False, True):
            model = build(replace(BOARD, packed_qkv=packed))
            self.assertEqual(sum(p.numel() for p in model.parameters()), 46_178_129)
        self.assertEqual(ModelConfig.from_dict(BOARD.to_dict()), BOARD)
        self.assertIsNone(model.final_norm)
        self.assertIsNone(model.position_embedding)
        self.assertIsNone(model.token_embedding)
        self.assertGreater(model.smolgen_projection.weight.count_nonzero(), 0)
        block = model.blocks[0]
        q, k, v = block.attention.qkv.weight.chunk(3)
        for weight in (q, k, model.policy_head.query.weight):
            self.assertAlmostEqual(float(weight.detach().std()), 384 ** -0.5, delta=0.001)
        for weight in (v, block.attention.output.weight, block.ffn.expand.weight, block.ffn.project.weight,
                       model.whole_board_embedding.ffn.expand.weight):
            expected = ((8 * 6) ** -0.25 * 2 / sum(weight.shape)) ** 0.5
            self.assertAlmostEqual(float(weight.detach().std()), expected, delta=0.001)
        for present in (True, False):
            model.zero_grad(set_to_none=True)
            batch = make_batch(5, [present, present], 13)
            policy_value_loss(*model(batch.tokens), batch).total.backward()
            policy = set(model.policy_parameters())
            for name, parameter in model.named_parameters():
                if parameter in policy and not present:
                    self.assertIsNone(parameter.grad, name)
                else:
                    self.assertIsNotNone(parameter.grad, name)
                    self.assertTrue(parameter.grad.isfinite().all(), name)

    def test_fan_avg_uniform(self):
        for shared in (True, False):
            config = replace(BOARD, layers=1, whole_board_channels=4, smolgen_shared_projection=shared,
                             linear_bias=True)
            model = build(config, seed=41)
            sm = model.blocks[0].attention.smolgen
            projection = model.smolgen_projection if shared else sm.project
            for layer in (model.whole_board_embedding.dense, sm.compress, sm.hidden, sm.generate, projection):
                with self.subTest(shared=shared, layer=layer):
                    weight = layer.weight.detach()
                    bound = (6 / sum(weight.shape)) ** 0.5
                    low, high = weight.aminmax()
                    self.assertGreaterEqual(low.item(), -bound)
                    self.assertLessEqual(high.item(), bound)
                    std = (2 / sum(weight.shape)) ** 0.5
                    self.assertAlmostEqual(weight.std().item(), std, delta=0.04 * std)
            for name, layer in model.named_modules():
                if isinstance(layer, torch.nn.Linear) and layer.bias is not None:
                    self.assertEqual(layer.bias.count_nonzero().item(), 0, name)

    def test_groups_and_zero_weights(self):
        model = build(SMALL)
        groups = model.parameter_groups()
        self.assertEqual(Counter(p for group in groups.values() for p in group), Counter(model.parameters()))
        self.assertNotIn("position_embedding", groups)
        self.assertNotIn("token_embedding", groups)
        self.assertEqual(set(model.no_weight_decay_parameters()),
                         {model.whole_board_embedding.mult_gate, model.whole_board_embedding.add_gate})
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.01, weight_decay=0.1, capturable=False, batched=True)
        self.assertEqual(sum(p is model.smolgen_projection.weight for p in optimizer._muon_parameters), 1)
        self.assertTrue(set(groups["whole_board_embedding"] + groups["policy_head"]) <= set(optimizer.adamw_parameters))
        model = build(replace(TEST_CONFIG, weight_init="fan_avg", attack_features=True, position_features=True,
                              input_conv_kernel=3, hand_count_broadcast=True, ffn_depthwise_conv_kernel=3))
        for layer in (model.input_conv, model.square_feature_projection, model.position_feature_projection,
                      model.hand_feature_projection):
            self.assertEqual(layer.weight.count_nonzero(), 0)
        for weight in model.board_conv_parameters():
            self.assertEqual(weight.count_nonzero(), TEST_CONFIG.ffn_width)
            self.assertTrue((weight[:, 0, 1, 1] == 1).all())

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
        self.assertFalse(any(name in model.state_dict() for name, _ in model.named_buffers()))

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
            self.assertIsNone(sm.project)
            hidden = norm(sm.hidden_norm, F.silu(sm.hidden(sm.compress(x).flatten(1))))
            codes = norm(sm.generate_norm, F.silu(sm.generate(hidden)))
            dynamic = model.smolgen_projection(codes.view(2, 4, 4)).view(2, 4, 81, 81)
            torch.testing.assert_close(dynamic, sm(x, model.smolgen_projection))
            q, k, v = attention.qkv(x).view(2, 81, 3, 4, 8).permute(2, 0, 3, 1, 4)
            weights = (q @ k.mT / 8 ** 0.5 + dynamic).softmax(-1)
            update = attention.output((weights @ v).transpose(1, 2).reshape_as(x))
            y = norm(block.attention_norm, x + alpha * update)
            x = norm(block.ffn_norm, y + alpha * block.ffn.project(F.mish(block.ffn.expand(y))))
        torch.testing.assert_close(model._encode(tokens), x, rtol=1e-10, atol=1e-11)
        self.assertEqual([k for k in model.state_dict() if "projection" in k], ["smolgen_projection.weight"])

    def test_packed_sdpa_gradients(self):
        tokens = token_batch(11, 2)

        def evaluate(packed, backend):
            torch.manual_seed(11)
            model = SquareTransformer(replace(SMALL, packed_qkv=packed), attention_backend=backend).double()
            outputs = model(tokens)
            sum(y.square().mean() for y in outputs).backward()
            grads = {}
            for name, p in model.named_parameters():
                if ".qkv." in name:
                    for part, grad in zip(("query", "key", "value"), p.grad.chunk(3), strict=True):
                        grads[name.replace(".qkv.", f".{part}.")] = grad
                else:
                    grads[name] = p.grad
            return outputs, grads

        reference = evaluate(False, "explicit")
        for packed, backend in ((True, "explicit"), (False, "sdpa"), (True, "sdpa")):
            torch.testing.assert_close(evaluate(packed, backend), reference, rtol=1e-8, atol=1e-10)

    def test_compilation_and_partial_batches(self):
        tokens = token_batch(31, 2)
        compile_fn = torch.compile

        def compile_eager(fn, **kwargs):
            return compile_fn(fn, fullgraph=True, backend="eager")

        for placement in ("pre", "post"):
            model = SquareTransformer(replace(SMALL, norm_placement=placement, ffn_only_layers=(0,)),
                                      attention_backend="sdpa")
            with mock.patch("torch.compile", side_effect=compile_eager):
                paths = [compile_eager(model), compiled_residual_forward(model)]
                for fused in (True, False):
                    paths.append(tuned_training_forward(model, 2, fused_norm=fused,
                                                        compile_ffn=True, compile_attention=True))
            for batch in (tokens, tokens[:1]):
                expected = model(batch)
                for forward in paths:
                    actual = forward(batch)
                    torch.testing.assert_close(actual, expected)
                    gradients = torch.autograd.grad(sum(t.sum() for t in actual), tuple(model.parameters()))
                    self.assertTrue(all(g.isfinite().all() for g in gradients))

    def test_value_square_logits(self):
        for config in (SMALL, replace(SMALL, whole_board_channels=0, hl_gauss=True)):
            model = build(config, seed=19).double()
            x = torch.randn(2, config.encoder_tokens, config.width, dtype=torch.double)
            square, hidden, output = (model.value_head[i] for i in (0, 3, 5))
            features = F.mish(F.linear(x[:, :81], square.weight, square.bias))
            flat = features.reshape(2, 81 * config.value_square_channels)
            context = F.mish(F.linear(flat, hidden.weight, hidden.bias))
            expected = F.linear(context, output.weight, output.bias)
            self.assertEqual(expected.shape, (2, 81 if config.hl_gauss else 1))
            torch.testing.assert_close(model._value_logits(x), expected, rtol=1e-10, atol=1e-11)

    def test_readouts(self):
        tokens = token_batch(19, 2)
        config = replace(SMALL, soft_policy_head=True, opponent_policy_head=True, qk_norm=True,
                         gated_attention=True, ffn_depthwise_conv_kernel=3)
        model = build(config)
        with self.assertRaises(ValueError):
            model._readout(model._encode(tokens))
        torch.testing.assert_close(model.forward_rows(tokens.byte()), model(tokens))
        torch.testing.assert_close(model.forward_with_soft_policy(tokens)[:2], model(tokens))
        torch.testing.assert_close(model.forward_with_auxiliary(tokens)[:2], model(tokens))
        model = build(replace(SMALL, hl_gauss=True))
        policy, values = model.training_exits(tokens)[0]
        torch.testing.assert_close(policy, model(tokens)[0])
        self.assertEqual(values.shape, (2, 81))

    def test_onnx_and_fusion(self):
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        for config in (SMALL, replace(TEST_CONFIG, hand_count_broadcast=True, from_to_policy=True)):
            model = build(config)
            if config.hand_count_broadcast:
                with torch.no_grad():
                    model.hand_feature_projection.weight.normal_(std=0.02)
            for fusion in (False, True):
                session = onnxruntime.InferenceSession(export.onnx_bytes(model, ort_fusion=fusion), options,
                                                       providers=["CPUExecutionProvider"])
                for size in (1, 3):
                    tokens = token_batch(11, size)
                    outputs = session.run(None, {"tokens": tokens.numpy()})
                    for actual, expected in zip(outputs, ExportModule(model)(tokens), strict=True):
                        torch.testing.assert_close(torch.from_numpy(actual), expected, rtol=1e-4, atol=1e-5)

    def test_invalid_options(self):
        for field in ("whole_board_channels", "value_square_channels", "smolgen_channels", "smolgen_hidden",
                      "smolgen_codes"):
            for value in (-1, True, 0.1):
                with self.assertRaises(ValueError):
                    replace(SMALL, **{field: value})
        for field in ("hand_count_broadcast", "residual_depth_scaling", "smolgen_norm", "smolgen_shared_projection",
                      "from_to_policy"):
            with self.assertRaises(ValueError):
                replace(TEST_CONFIG, **{field: 1})
        for eps in (0, 0.0, -0.1, 1.0, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                replace(TEST_CONFIG, norm_epsilon=eps)
        for field in ("attack_features", "position_features", "hand_token_pool", "hand_count_broadcast",
                      "input_conv_kernel", "relative_position_bias", "rotary_position_2d", "move_geometry_bias",
                      "moves_left_head", "game_end_head", "nested_blocks", "loop_steps"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                replace(TEST_CONFIG, layers=8, whole_board_channels=1, value_mean_readout=True,
                        **{field: 3 if field in ("input_conv_kernel", "nested_blocks", "loop_steps") else True})
        for options in (dict(smolgen_hidden=1), dict(smolgen_channels=2), dict(smolgen_codes=3),
                        dict(smolgen_norm=True), dict(smolgen_shared_projection=True),
                        dict(norm_epsilon=0.01, norm="rmsnorm"), dict(residual_depth_scaling=True),
                        dict(whole_board_channels=1), dict(value_square_channels=1, value_mean_readout=True),
                        dict(from_to_policy=True, policy_hidden_layer=True), dict(dense_activation="relu"),
                        dict(weight_init="uniform"), dict(norm_placement="before")):
            with self.assertRaises(ValueError):
                replace(TEST_CONFIG, **options)
        for option in (dict(norm_placement="post"), dict(residual_depth_scaling=True, weight_init="fan_avg"),
                       dict(smolgen=True, smolgen_shared_projection=True)):
            for layout in (dict(nested_blocks=2), dict(loop_steps=1)):
                with self.assertRaises(ValueError):
                    replace(TEST_CONFIG, layers=8, **option, **layout)
        for config in (SMALL, replace(TEST_CONFIG, ffn_activation="mish"), replace(TEST_CONFIG, from_to_policy=True)):
            with self.assertRaisesRegex(ExpandError, "do not support expansion"):
                check_expansion(config, replace(config, layers=3))

    def test_invalid_kernels(self):
        fused = TrainerConfig(max_steps=1, batch_size=256, device="cuda", precision="bf16", fused_optimizer=True,
                              execution="cuda-graph-fused-norm", attention_backend="sdpa")
        for options in (dict(fuse_norm_cast=True), dict(fuse_ffn_residual_norm=True),
                        dict(fuse_norm_cast=True, fuse_attention_residual_norm=True),
                        dict(fuse_norm_cast=True, fuse_final_residual_norm=True)):
            with self.assertRaisesRegex(TrainingError, "post"):
                run_training("", "", "", SMALL, replace(fused, **options))
        board = replace(TEST_CONFIG, whole_board_channels=2, value_mean_readout=True, packed_qkv=True)
        with self.assertRaisesRegex(TrainingError, "whole_board_channels"):
            run_training("", "", "", board, replace(fused, fuse_packed_attention=True))
        expand = replace(fused, compile_ffn=True, fuse_norm_cast=True, fuse_ffn_expand_bias_gradient=True)
        for model, message in ((board, "whole_board_channels"), (replace(TEST_CONFIG, ffn_activation="mish"), "mish")):
            with self.assertRaisesRegex(TrainingError, message):
                run_training("", "", "", model, expand)


class BoardCheckpointTest(unittest.TestCase):
    def setUp(self):
        directory = artifact_tempdir()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.train, self.validation = self.root / "train", self.root / "validation"
        for index, path in enumerate((self.train, self.validation)):
            source = path.with_suffix(".jsonl")
            records = synthetic_records(seed=23 + index, count=16)
            for record in records:
                record["policy"] = [[record["legal_labels"][0], 1]]
            write_jsonl(source, records)
            convert_jsonl(source, path, shard_records=8, teacher_kind="synthetic-validation-targets",
                          split=path.name, training_status="validation-only")
        self.config = TrainerConfig(max_steps=3, batch_size=2, threads=1, seed=23, log_every=1,
                                    checkpoint_every=1, validation_only=True, attention_backend="sdpa")

    def test_resume(self):
        first = self.root / "full"
        resumed = self.root / "resumed"
        run_training(self.train, self.validation, first, SMALL, self.config)
        run_training(self.train, self.validation, resumed, SMALL, self.config, resume=first / "resume-0000000001.pt")
        full, continued = (load_resume(path / "resume-final.pt") for path in (first, resumed))
        saved = load_checkpoint(first / "checkpoint.pt").model
        self.assertEqual(saved.config, SMALL)
        torch.testing.assert_close(saved.state_dict(), full["model_state"], rtol=0, atol=0)
        for field in ("model_state", "optimizer_state", "progress"):
            torch.testing.assert_close(continued[field], full[field], rtol=0, atol=0)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_matches_eager(self):
        config = replace(self.config, max_steps=8, checkpoint_every=0, device="cuda", precision="bf16",
                         fused_optimizer=True)
        model = replace(SMALL, width=128, ffn_width=192)
        results = []
        for execution in ("eager", "cuda-graph"):
            path = self.root / execution
            report = run_training(self.train, self.validation, path, model, replace(config, execution=execution))
            if execution == "cuda-graph":
                self.assertGreater(report["cuda_graph_replayed_steps"], 0)
            results.append(load_resume(path / "resume-final.pt"))
        for field in ("model_state", "optimizer_state"):
            torch.testing.assert_close(results[0][field], results[1][field], rtol=5e-3, atol=5e-5)
