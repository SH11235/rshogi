from __future__ import annotations

from dataclasses import replace
import json
import random
import unittest
from unittest import mock

import cshogi

import torch

from rshogi_dl import export
from rshogi_dl.trainer import TrainerConfig, TrainingError, run_training
from rshogi_dl.contract import CONTEXT_BLACK_TO_MOVE, CONTEXT_POSITION, POLICY_SIZE, SQUARE_COUNT, TOKEN_COUNT
from rshogi_dl.data import collate, validate_record
from rshogi_dl.loss import policy_value_loss
from rshogi_dl.model import (
    ATTENTION_BACKENDS,
    INITIAL_CONFIG,
    TEST_CONFIG,
    ExportModule,
    FeedForward,
    ModelConfig,
    SelfAttention,
    SquareTransformer,
    flatten_policy,
)

from .cshogi_oracle import tokens_from_sfen
from .support import label_from_usi, perturb_board_options, random_tokens, synthetic_records


def token_batch(seed: int, rows: int) -> torch.Tensor:
    rng = random.Random(seed)
    return torch.tensor([random_tokens(rng) for _ in range(rows)], dtype=torch.int64)


def build(config: ModelConfig = TEST_CONFIG, seed: int = 0) -> SquareTransformer:
    torch.manual_seed(seed)
    return SquareTransformer(config)


class ConfigTest(unittest.TestCase):
    def test_named_configs(self) -> None:
        self.assertEqual(
            INITIAL_CONFIG.to_dict(), {"layers": 4, "width": 128, "heads": 4, "ffn_width": 512}
        )
        self.assertEqual(
            TEST_CONFIG.to_dict(), {"layers": 2, "width": 32, "heads": 4, "ffn_width": 128}
        )
        self.assertEqual(ModelConfig.from_dict(TEST_CONFIG.to_dict()), TEST_CONFIG)

    def test_invalid_configs(self) -> None:
        with self.assertRaises(ValueError):
            ModelConfig(layers=1, width=30, heads=4, ffn_width=8)
        with self.assertRaises(ValueError):
            ModelConfig(layers=0, width=32, heads=4, ffn_width=8)
        with self.assertRaises(ValueError):
            ModelConfig(layers=True, width=32, heads=4, ffn_width=8)
        with self.assertRaises(ValueError):
            ModelConfig.from_dict({"layers": 1, "width": 32, "heads": 4})
        with self.assertRaisesRegex(ValueError, "soft_policy_head"):
            ModelConfig.from_dict({**TEST_CONFIG.to_dict(), "soft_policy_heads": True})


class EncoderShapeTest(unittest.TestCase):
    def test_config(self) -> None:
        disabled = replace(TEST_CONFIG, ffn_only_layers=[], hand_token_pool=False)
        self.assertEqual(disabled.to_dict(), TEST_CONFIG.to_dict())
        self.assertNotIn("ffn_only_layers", disabled.to_dict())
        self.assertNotIn("hand_token_pool", disabled.to_dict())
        config = replace(INITIAL_CONFIG, ffn_only_layers=[0, 3], hand_token_pool=True)
        self.assertEqual(config.ffn_only_layers, (0, 3))
        self.assertEqual(config.to_dict()["ffn_only_layers"], [0, 3])
        self.assertEqual(ModelConfig.from_dict(json.loads(json.dumps(config.to_dict()))), config)
        for invalid in (None, 1, "1", {1}, [True], [1.0], ["1"], [-1], [2], [0, 0], [1, 0], [0, 1]):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "ffn_only_layers"):
                replace(TEST_CONFIG, ffn_only_layers=invalid)
        with self.assertRaisesRegex(ValueError, "hand_token_pool"):
            replace(TEST_CONFIG, hand_token_pool=1)
        for options in (dict(nested_blocks=2), dict(layers=8, loop_steps=1)):
            with self.assertRaisesRegex(ValueError, "ffn_only_layers"):
                replace(TEST_CONFIG, ffn_only_layers=(1,), **options)
            with self.assertRaisesRegex(ValueError, "hand_token_pool"):
                replace(TEST_CONFIG, hand_token_pool=True, **options)
        for name in ("relative_position_bias", "rotary_position_2d", "move_geometry_bias", "smolgen"):
            with self.assertRaisesRegex(ValueError, name):
                replace(TEST_CONFIG, hand_token_pool=True, **{name: True})

    def test_ffn_only(self) -> None:
        tokens = token_batch(3, 2)
        for options in (dict(packed_qkv=True, relative_position_bias=True, rotary_position_2d=True),
                        dict(smolgen=True, gated_attention=True, ffn_activation="swiglu")):
            base = replace(TEST_CONFIG, layers=4, **options)
            model = build(replace(base, ffn_only_layers=(0, 2, 3)))
            removed = tuple(f"blocks.{i}.attention" for i in (0, 2, 3))
            self.assertEqual(list(model.state_dict()), [k for k in build(base).state_dict() if not k.startswith(removed)])
            self.assertCountEqual([id(p) for group in model.parameter_groups().values() for p in group],
                                  [id(p) for p in model.parameters()])
            x = model.token_embedding(tokens) + model.position_embedding
            for i, block in enumerate(model.blocks):
                if i == 1:
                    x = x + block.attention(block.attention_norm(x))
                x = x + block.ffn(block.ffn_norm(x))
            torch.testing.assert_close(model(tokens), model._readout(model.final_norm(x)), rtol=0, atol=0)

    def test_hand_sums_and_readouts(self) -> None:
        tokens = token_batch(5, 3)
        for backend in ATTENTION_BACKENDS:
            for packed in (False, True):
                config = replace(TEST_CONFIG, hand_token_pool=True, packed_qkv=packed, qk_norm=True,
                                 input_conv_kernel=3, ffn_depthwise_conv_kernel=3,
                                 moves_left_head=True, game_end_head=True, value_mean_readout=packed)
                model = SquareTransformer(config, attention_backend=backend)
                model.load_state_dict(build(replace(config, hand_token_pool=False)).state_dict())
                perturb_board_options(model)
                with torch.no_grad():
                    model.input_conv.weight.normal_(std=0.02)
                x = model.input_conv(model.token_embedding(tokens) + model.position_embedding)
                x = torch.cat((x[:, :81], x[:, 81:88].sum(1, True), x[:, 88:95].sum(1, True), x[:, 95:]), 1)
                self.assertEqual(x.shape, (3, 84, config.width))
                for block in model.blocks:
                    x = block(x)
                x = model.final_norm(x)
                policy, value, auxiliary = model.forward_with_auxiliary(tokens)
                torch.testing.assert_close(policy, flatten_policy(model.policy_head(x[:, :81])))
                torch.testing.assert_close(value, model.value_head(x.mean(1) if packed else x[:, -1]))
                torch.testing.assert_close(auxiliary["moves_left"], model.moves_left_head(x[:, -1]).squeeze(1))
                torch.testing.assert_close(auxiliary["game_end"], model.game_end_head(x[:, -1]))


class ForwardTest(unittest.TestCase):
    def test_optional_soft_policy_initialization_and_groups(self) -> None:
        base = build()
        config = replace(TEST_CONFIG, soft_policy_head=True)
        self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
        model = build(config)
        state = model.state_dict()
        self.assertEqual(set(state) - set(base.state_dict()), {"soft_policy_head.weight", "soft_policy_head.bias"})
        for name, value in base.state_dict().items():
            self.assertTrue(torch.equal(value, state[name]))
        groups = model.parameter_groups()
        self.assertEqual(groups["policy_head"], list(model.policy_head.parameters()) + list(model.soft_policy_head.parameters()))
        self.assertCountEqual([id(p) for group in groups.values() for p in group], [id(p) for p in model.parameters()])

    def test_auxiliary_heads_keep_main_weights_and_join_their_own_group(self) -> None:
        base = build()
        config = replace(TEST_CONFIG, opponent_policy_head=True, moves_left_head=True, game_end_head=True)
        self.assertEqual(
            config.to_dict(),
            {**TEST_CONFIG.to_dict(), "opponent_policy_head": True, "moves_left_head": True, "game_end_head": True},
        )
        self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
        model = build(config)
        state = model.state_dict()
        for name, value in base.state_dict().items():
            self.assertTrue(torch.equal(value, state[name]))
        self.assertEqual(
            {name.split(".")[0] for name in set(state) - set(base.state_dict())},
            {"opponent_policy_head", "moves_left_head", "game_end_head"},
        )
        groups = model.parameter_groups()
        self.assertEqual(groups["auxiliary_head"], model.auxiliary_parameters())
        self.assertCountEqual([id(p) for group in groups.values() for p in group], [id(p) for p in model.parameters()])
        tokens = token_batch(3, 4)
        policy, value, outputs = model.forward_with_auxiliary(tokens)
        expected_policy, expected_value = model(tokens)
        torch.testing.assert_close((policy, value), (expected_policy, expected_value))
        self.assertEqual({name: tuple(x.shape) for name, x in outputs.items()},
                         {"opponent_policy": (4, POLICY_SIZE), "moves_left": (4,), "game_end": (4, 2)})
        self.assertEqual(set(build(replace(TEST_CONFIG, moves_left_head=True)).forward_with_auxiliary(tokens)[2]),
                         {"moves_left"})

    def test_opponent_policy_reads_the_token_of_the_opponent_move_destination(self) -> None:
        model = build(replace(TEST_CONFIG, opponent_policy_head=True))
        with torch.no_grad():
            model.opponent_policy_head.weight.zero_()
            model.opponent_policy_head.bias.zero_()
            model.opponent_policy_head.weight[:, 0] = 1.0

        def label_squares(token: int) -> set[int]:
            x = torch.zeros(1, TOKEN_COUNT, TEST_CONFIG.width)
            x[0, token, 0] = 1.0
            with mock.patch.object(model, "_encode", return_value=x):
                _, _, outputs = model.forward_with_auxiliary(torch.zeros(1, TOKEN_COUNT, dtype=torch.int64))
            return {label % SQUARE_COUNT for label in outputs["opponent_policy"][0].nonzero().flatten().tolist()}

        # (手前の手順, 現在の手番の着手, 相手の次の手)。先手番・後手番の行の両方を見る。
        for moves, selected, reply in (
            ([], "7g7f", "3c3d"), (["7g7f"], "3c3d", "8i7g"),
            (["7g7f", "3c3d"], "2g2f", "2a3c"), (["7g7f", "3c3d", "2g2f"], "2a3c", "2f2e"),
        ):
            board = cshogi.Board()
            for usi in moves:
                board.push_usi(usi)
            with self.subTest(moves=moves, reply=reply):
                tokens = tokens_from_sfen(board.sfen())
                for usi in (selected, reply):
                    self.assertTrue(board.is_legal(board.move_from_usi(usi)), usi)
                    board.push_usi(usi)
                destination = cshogi.move_to(board.peek())
                token = destination if tokens[-1] == CONTEXT_BLACK_TO_MOVE else SQUARE_COUNT - 1 - destination
                label = label_from_usi(reply, board.turn == cshogi.BLACK)
                self.assertEqual(label_squares(token), {label % SQUARE_COUNT})

    def test_default_state_dict_layout(self) -> None:
        block_shapes = [
            ("attention_norm.weight", (32,)), ("attention_norm.bias", (32,)),
            ("attention.query.weight", (32, 32)), ("attention.query.bias", (32,)),
            ("attention.key.weight", (32, 32)), ("attention.key.bias", (32,)),
            ("attention.value.weight", (32, 32)), ("attention.value.bias", (32,)),
            ("attention.output.weight", (32, 32)), ("attention.output.bias", (32,)),
            ("ffn_norm.weight", (32,)), ("ffn_norm.bias", (32,)),
            ("ffn.expand.weight", (128, 32)), ("ffn.expand.bias", (128,)),
            ("ffn.project.weight", (32, 128)), ("ffn.project.bias", (32,)),
        ]
        expected = [
            ("position_embedding", (96, 32)), ("token_embedding.weight", (121, 32)),
            *((f"blocks.{layer}.{name}", shape)
              for layer in range(TEST_CONFIG.layers) for name, shape in block_shapes),
            ("final_norm.weight", (32,)), ("final_norm.bias", (32,)),
            ("policy_head.weight", (27, 32)), ("policy_head.bias", (27,)),
            ("value_head.0.weight", (32, 32)), ("value_head.0.bias", (32,)),
            ("value_head.2.weight", (1, 32)), ("value_head.2.bias", (1,)),
        ]
        self.assertEqual([(k, tuple(v.shape)) for k, v in build().state_dict().items()], expected)

    def test_default_parameter_group_names(self) -> None:
        def block_parameters(*modules: str) -> list[str]:
            return [
                f"blocks.{layer}.{module}.{parameter}"
                for layer in range(TEST_CONFIG.layers)
                for module in modules
                for parameter in ("weight", "bias")
            ]

        model = build()
        names = {id(parameter): name for name, parameter in model.named_parameters()}
        self.assertEqual(
            {group: [names[id(p)] for p in parameters]
             for group, parameters in model.parameter_groups().items()},
            {
                "token_embedding": ["token_embedding.weight"],
                "position_embedding": ["position_embedding"],
                "attention": block_parameters(
                    "attention.query", "attention.key", "attention.value", "attention.output",
                ),
                "ffn": block_parameters("ffn.expand", "ffn.project"),
                "norm": ["final_norm.weight", "final_norm.bias", *block_parameters("attention_norm", "ffn_norm")],
                "policy_head": ["policy_head.weight", "policy_head.bias"],
                "value_head": ["value_head.0.weight", "value_head.0.bias", "value_head.2.weight", "value_head.2.bias"],
            },
        )

    def test_output_shapes(self) -> None:
        for config in (TEST_CONFIG, INITIAL_CONFIG):
            with self.subTest(config=config):
                model = build(config).eval()
                with torch.no_grad():
                    policy, value = model(token_batch(1, 3))
                self.assertEqual(policy.shape, (3, POLICY_SIZE))
                self.assertEqual(value.shape, (3, 1))
                self.assertTrue(torch.isfinite(policy).all())
                self.assertTrue(torch.isfinite(value).all())

    def test_rejects_wrong_input(self) -> None:
        model = build()
        with self.assertRaises(ValueError):
            model(token_batch(1, 2)[:, :95])
        with self.assertRaises(ValueError):
            model(token_batch(1, 2).to(torch.int32))
        with self.assertRaises(ValueError):
            model(token_batch(1, 1)[0])

    def test_seed_determines_initialization(self) -> None:
        first = build(seed=5).state_dict()
        second = build(seed=5).state_dict()
        other = build(seed=6).state_dict()
        self.assertTrue(all(torch.equal(first[key], second[key]) for key in first))
        self.assertFalse(all(torch.equal(first[key], other[key]) for key in first))

    def test_export_module_applies_sigmoid_to_value_only(self) -> None:
        model = build().eval()
        tokens = token_batch(2, 2)
        with torch.no_grad():
            policy, value_logit = model(tokens)
            exported_policy, exported_value = ExportModule(model)(tokens)
        self.assertTrue(torch.equal(policy, exported_policy))
        self.assertTrue(torch.equal(torch.sigmoid(value_logit), exported_value))


class PolicyLayoutTest(unittest.TestCase):
    def test_flatten_is_channel_major(self) -> None:
        per_square = torch.empty(2, SQUARE_COUNT, 27)
        for batch in range(2):
            for square in range(SQUARE_COUNT):
                for channel in range(27):
                    per_square[batch, square, channel] = batch * 10000 + channel * 100 + square
        flat = flatten_policy(per_square)
        self.assertEqual(flat.shape, (2, POLICY_SIZE))
        for batch in range(2):
            for channel in range(27):
                for square in range(SQUARE_COUNT):
                    self.assertEqual(
                        flat[batch, SQUARE_COUNT * channel + square].item(),
                        batch * 10000 + channel * 100 + square,
                    )

    def test_heads_read_the_documented_positions(self) -> None:
        model = build().eval()
        captured = {}
        handle = model.final_norm.register_forward_hook(
            lambda module, inputs, output: captured.update(hidden=output)
        )
        tokens = token_batch(3, 2)
        with torch.no_grad():
            policy, value = model(tokens)
            hidden = captured["hidden"]
            self.assertEqual(hidden.shape, (2, 96, TEST_CONFIG.width))
            per_square = model.policy_head(hidden[:, :SQUARE_COUNT])
            expected_value = model.value_head(hidden[:, CONTEXT_POSITION])
        handle.remove()
        for square in (0, 40, 80):
            for channel in (0, 13, 26):
                self.assertTrue(
                    torch.equal(
                        policy[:, SQUARE_COUNT * channel + square], per_square[:, square, channel]
                    )
                )
        self.assertTrue(torch.equal(value, expected_value))


class AttentionTest(unittest.TestCase):
    def test_information_flows_between_all_token_kinds(self) -> None:
        model = build().eval()
        base = token_batch(4, 1)

        def outputs(position: int) -> tuple[torch.Tensor, torch.Tensor]:
            tokens = base.clone()
            # 位置ごとの ID 範囲の中で別の値に変える。
            low = {0: 0, 81: 29, 94: 114, 95: 119}[position]
            tokens[0, position] = low + (tokens[0, position] - low + 1) % 2
            with torch.no_grad():
                return model(tokens)

        with torch.no_grad():
            policy, value = model(base)
        far_square = slice(80, POLICY_SIZE, SQUARE_COUNT)
        for position in (0, 81, 94):
            changed_policy, changed_value = outputs(position)
            with self.subTest(position=position):
                # 変えた位置以外のマスの policy と、最後の token から読む value が動く。
                self.assertFalse(torch.equal(policy[:, far_square], changed_policy[:, far_square]))
                self.assertFalse(torch.equal(value, changed_value))
        changed_policy, _ = outputs(95)
        self.assertFalse(torch.equal(policy, changed_policy))

    def test_batch_rows_are_independent(self) -> None:
        model = build().eval()
        tokens = token_batch(5, 4)
        with torch.no_grad():
            policy, value = model(tokens)
            single_policy, single_value = model(tokens[2:3])
        self.assertTrue(torch.allclose(policy[2:3], single_policy, rtol=1e-5, atol=1e-6))
        self.assertTrue(torch.allclose(value[2:3], single_value, rtol=1e-5, atol=1e-6))


class AttentionBackendTest(unittest.TestCase):
    def test_default_and_invalid_backend(self) -> None:
        self.assertEqual(SquareTransformer(TEST_CONFIG).attention_backend, "explicit")
        self.assertEqual(ATTENTION_BACKENDS, ("explicit", "sdpa"))
        for backend in ("flash", "", None, True):
            with self.subTest(backend=backend), self.assertRaises(ValueError):
                SquareTransformer(TEST_CONFIG, attention_backend=backend)

    def test_state_layout_outputs_losses_and_gradients_match(self) -> None:
        for config in (TEST_CONFIG, INITIAL_CONFIG):
            for rows in (1, 3):
                with self.subTest(config=config, rows=rows):
                    explicit = build(config, seed=19)
                    sdpa = SquareTransformer(config, attention_backend="sdpa")
                    sdpa.load_state_dict(explicit.state_dict(), strict=True)
                    self.assertEqual(explicit.state_dict().keys(), sdpa.state_dict().keys())
                    records = synthetic_records(seed=23, count=rows)
                    batch = collate([validate_record(record) for record in records])
                    outputs = [model(batch.tokens) for model in (explicit, sdpa)]
                    for expected, actual in zip(*outputs, strict=True):
                        torch.testing.assert_close(actual, expected, rtol=1e-4, atol=1e-5)
                    losses = [policy_value_loss(*output, batch) for output in outputs]
                    torch.testing.assert_close(losses[0].total, losses[1].total, rtol=1e-5, atol=1e-6)
                    for loss in losses:
                        loss.total.backward()
                    for (name, expected), (_, actual) in zip(
                        explicit.named_parameters(), sdpa.named_parameters(), strict=True
                    ):
                        self.assertIsNotNone(expected.grad, name)
                        self.assertIsNotNone(actual.grad, name)
                        self.assertTrue(torch.isfinite(actual.grad).all(), name)
                        torch.testing.assert_close(actual.grad, expected.grad, rtol=1e-4, atol=1e-6, msg=name)
                    for model in (explicit, sdpa):
                        torch.optim.SGD(model.parameters(), lr=1e-3).step()
                    for (name, expected), (_, actual) in zip(
                        explicit.named_parameters(), sdpa.named_parameters(), strict=True
                    ):
                        torch.testing.assert_close(actual, expected, rtol=1e-4, atol=1e-6, msg=name)

    def test_adamw_update_matches_in_double_precision(self) -> None:
        explicit = build(seed=29).double()
        sdpa = SquareTransformer(TEST_CONFIG, attention_backend="sdpa").double()
        sdpa.load_state_dict(explicit.state_dict(), strict=True)
        batch = collate([validate_record(record) for record in synthetic_records(seed=31, count=3)])
        optimizers = [torch.optim.AdamW(model.parameters(), lr=1e-3) for model in (explicit, sdpa)]
        for model, optimizer in zip((explicit, sdpa), optimizers, strict=True):
            policy, value = model(batch.tokens)
            policy_value_loss(policy, value, batch).total.backward()
            optimizer.step()
        for (name, expected), (_, actual) in zip(
            explicit.named_parameters(), sdpa.named_parameters(), strict=True
        ):
            torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10, msg=name)

    def test_qk_norm_config_split_packed_and_scale_invariance(self) -> None:
        config = replace(TEST_CONFIG, qk_norm=True)
        self.assertNotIn("qk_norm", TEST_CONFIG.to_dict())
        self.assertIs(config.to_dict()["qk_norm"], True)
        self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
        with self.assertRaisesRegex(ValueError, "booleans"):
            replace(TEST_CONFIG, qk_norm=1)
        head_width = TEST_CONFIG.width // TEST_CONFIG.heads
        models = []
        for packed, backend in ((False, "explicit"), (False, "sdpa"), (True, "explicit")):
            torch.manual_seed(7)
            model = SquareTransformer(replace(config, packed_qkv=packed), attention_backend=backend).double()
            with torch.no_grad():
                for index, block in enumerate(model.blocks):
                    block.attention.query_norm_weight.copy_(torch.linspace(0.5, 1.5, head_width) + index)
                    block.attention.key_norm_weight.copy_(torch.linspace(1.5, 0.5, head_width))
            models.append(model)
        tokens = token_batch(11, 3)
        expected = models[0](tokens)
        for model in models[1:]:
            for want, got in zip(expected, model(tokens), strict=True):
                torch.testing.assert_close(got, want, rtol=1e-8, atol=1e-10)
        plain = build(TEST_CONFIG, seed=7).double()
        self.assertFalse(torch.allclose(plain(tokens)[0], expected[0]))
        split = models[0]
        with torch.no_grad():
            for block in split.blocks:
                for projection in (block.attention.query, block.attention.key):
                    projection.weight.mul_(3.0)
                    projection.bias.mul_(3.0)
        # RMS の分母に足す 1e-6 の分だけずれる。正規化しなければ注意のスコアが 9 倍になる。
        for want, got in zip(expected, split(tokens), strict=True):
            torch.testing.assert_close(got, want, rtol=1e-3, atol=1e-4)
        norm_weights = [p for name, p in split.named_parameters() if name.endswith("norm_weight")]
        self.assertEqual(len(norm_weights), 2 * TEST_CONFIG.layers)
        self.assertTrue(all(p.ndim == 1 for p in norm_weights))

    def test_relative_position_bias_config(self) -> None:
        config = replace(TEST_CONFIG, relative_position_bias=True)
        self.assertNotIn("relative_position_bias", TEST_CONFIG.to_dict())
        self.assertIs(config.to_dict()["relative_position_bias"], True)
        self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
        self.assertEqual(ModelConfig.from_dict({**TEST_CONFIG.to_dict(), "relative_position_bias": False}), TEST_CONFIG)
        with self.assertRaisesRegex(ValueError, "booleans"):
            replace(TEST_CONFIG, relative_position_bias=1)

    def test_disabled_relative_position_bias_keeps_parameters_and_buffers(self) -> None:
        for packed in (False, True):
            projections = ("qkv",) if packed else ("query", "key", "value")
            expected = {"token_embedding.weight", "position_embedding", "final_norm.weight", "final_norm.bias"}
            expected |= {f"{head}.{part}" for head in ("policy_head", "value_head.0", "value_head.2")
                         for part in ("weight", "bias")}
            for layer in range(TEST_CONFIG.layers):
                modules = [f"attention.{name}" for name in (*projections, "output")]
                modules += ["attention_norm", "ffn_norm", "ffn.expand", "ffn.project"]
                expected |= {f"blocks.{layer}.{module}.{part}" for module in modules for part in ("weight", "bias")}
            model = build(replace(TEST_CONFIG, packed_qkv=packed))
            self.assertEqual(set(model.state_dict()), expected)
            self.assertEqual(list(model.buffers()), [])
            self.assertEqual(model.relative_position_parameters(), [])
            self.assertEqual([id(p) for p in model.no_weight_decay_parameters()], [id(model.position_embedding)])

    def test_zero_relative_position_bias_matches_disabled_model(self) -> None:
        tokens = token_batch(11, 3)
        for packed in (False, True):
            base = replace(TEST_CONFIG, packed_qkv=packed)
            plain = build(base, seed=7).double()
            expected = plain(tokens)
            for backend in ATTENTION_BACKENDS:
                biased = SquareTransformer(replace(base, relative_position_bias=True), attention_backend=backend).double()
                missing = biased.load_state_dict(plain.state_dict(), strict=False)
                self.assertEqual(missing.missing_keys, [
                    f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(base.layers)
                ])
                self.assertEqual(missing.unexpected_keys, [])
                self.assertFalse(torch.equal(biased(tokens)[0], expected[0]))
                with torch.no_grad():
                    for table in biased.relative_position_parameters():
                        table.zero_()
                reference = SquareTransformer(base, attention_backend=backend).double()
                reference.load_state_dict(plain.state_dict(), strict=True)
                with self.subTest(packed=packed, backend=backend):
                    for want, got in zip(reference(tokens), biased(tokens), strict=True):
                        if backend == "explicit":
                            self.assertTrue(torch.equal(got, want))
                        else:
                            # mask を渡すと scaled_dot_product_attention の内部の計算順が変わる。
                            torch.testing.assert_close(got, want, rtol=1e-12, atol=1e-13)

    def test_relative_position_bias_backends_agree_and_train_the_table(self) -> None:
        config = replace(TEST_CONFIG, relative_position_bias=True)
        models = []
        for packed, backend in ((False, "explicit"), (False, "sdpa"), (True, "explicit"), (True, "sdpa")):
            torch.manual_seed(7)
            model = SquareTransformer(replace(config, packed_qkv=packed), attention_backend=backend).double()
            generator = torch.Generator().manual_seed(13)
            with torch.no_grad():
                for table in model.relative_position_parameters():
                    table.copy_(torch.randn(table.shape, generator=generator, dtype=torch.float64))
            models.append(model)
        batch = collate([validate_record(record) for record in synthetic_records(seed=31, count=3)])
        expected = models[0](batch.tokens)
        plain = build(TEST_CONFIG, seed=7).double()
        self.assertFalse(torch.allclose(plain(batch.tokens)[0], expected[0]))
        for model in models:
            policy, value = model(batch.tokens)
            torch.testing.assert_close(policy, expected[0], rtol=1e-8, atol=1e-10)
            torch.testing.assert_close(value, expected[1], rtol=1e-8, atol=1e-10)
            policy_value_loss(policy, value, batch).total.backward()
        for model in models:
            for want, got in zip(models[0].relative_position_parameters(), model.relative_position_parameters(),
                                 strict=True):
                self.assertTrue(bool(got.grad.abs().sum() > 0))
                torch.testing.assert_close(got.grad, want.grad, rtol=1e-6, atol=1e-10)

    def test_relative_position_bias_follows_the_autocast_dtype(self) -> None:
        tokens = token_batch(11, 2)
        for backend in ATTENTION_BACKENDS:
            torch.manual_seed(7)
            model = SquareTransformer(
                replace(TEST_CONFIG, packed_qkv=True, relative_position_bias=True), attention_backend=backend,
            )
            reference = model(tokens)
            attention = model.blocks[0].attention
            inputs = torch.randn(2, 96, TEST_CONFIG.width)
            with torch.autocast("cpu", dtype=torch.bfloat16):
                self.assertEqual(attention(inputs).dtype, torch.bfloat16)
                outputs = model(tokens)
            for want, got in zip(reference, outputs, strict=True):
                torch.testing.assert_close(got.float(), want, rtol=0.1, atol=0.05)
            sum(output.float().sum() for output in outputs).backward()
            for table in model.relative_position_parameters():
                self.assertEqual(table.grad.dtype, torch.float32)
                self.assertTrue(bool(torch.isfinite(table.grad).all()))
                self.assertTrue(bool(table.grad.abs().sum() > 0))

    def test_relative_position_bias_covers_board_pairs_only(self) -> None:
        model = build(replace(TEST_CONFIG, relative_position_bias=True))
        tables = model.relative_position_parameters()
        self.assertEqual([tuple(table.shape) for table in tables], [(TEST_CONFIG.heads, 289)] * TEST_CONFIG.layers)
        self.assertEqual(len({id(table) for table in tables}), TEST_CONFIG.layers)
        for table in tables:
            self.assertTrue(0.015 < float(table.detach().std()) < 0.025)
        self.assertEqual(set(model.state_dict()) - set(build().state_dict()), {
            f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(TEST_CONFIG.layers)
        })
        attention = model.blocks[0].attention
        optimizer = torch.optim.SGD(model.parameters(), lr=0.5)
        batch = collate([validate_record(record) for record in synthetic_records(seed=7, count=4)])
        for _ in range(2):
            optimizer.zero_grad()
            policy, value = model(batch.tokens)
            policy_value_loss(policy, value, batch).total.backward()
            optimizer.step()
        bias = attention.relative_position_bias().detach()
        self.assertEqual(tuple(bias.shape), (TEST_CONFIG.heads, 96, 96))
        self.assertEqual(int(bias[:, SQUARE_COUNT:].count_nonzero()), 0)
        self.assertEqual(int(bias[:, :, SQUARE_COUNT:].count_nonzero()), 0)
        table = attention.relative_position_bias_table.detach()
        expected = torch.empty(TEST_CONFIG.heads, SQUARE_COUNT, SQUARE_COUNT)
        for source in range(SQUARE_COUNT):
            for target in range(SQUARE_COUNT):
                file_offset = source // 9 - target // 9 + 8
                rank_offset = source % 9 - target % 9 + 8
                expected[:, source, target] = table[:, 17 * file_offset + rank_offset]
        self.assertTrue(torch.equal(bias[:, :SQUARE_COUNT, :SQUARE_COUNT], expected))
        self.assertEqual(int(bias[:, :SQUARE_COUNT, :SQUARE_COUNT].count_nonzero()), TEST_CONFIG.heads * 81 * 81)
        # 1 一 → 2 二 と 8 八 → 9 九 は同じ差、1 筋の端をまたぐ 1 九 → 2 一 は別の差。
        self.assertTrue(torch.equal(bias[:, 0, 10], bias[:, 70, 80]))
        self.assertFalse(torch.equal(bias[:, 8, 9], bias[:, 0, 1]))

    def test_relative_position_tables_form_their_own_parameter_group(self) -> None:
        for packed in (False, True):
            model = build(replace(TEST_CONFIG, packed_qkv=packed, qk_norm=True, relative_position_bias=True))
            groups = model.parameter_groups()
            grouped = [id(p) for parameters in groups.values() for p in parameters]
            self.assertEqual(len(grouped), len(set(grouped)))
            self.assertEqual(set(grouped), {id(p) for p in model.parameters()})
            self.assertEqual(set(groups) - set(build().parameter_groups()), {"relative_position"})
            names = {id(p): name for name, p in model.named_parameters()}
            self.assertEqual([names[id(p)] for p in groups["relative_position"]], [
                f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(TEST_CONFIG.layers)
            ])
            self.assertFalse([names[id(p)] for p in groups["attention"] if "relative_position" in names[id(p)]])
            self.assertEqual(
                [names[id(p)] for p in model.no_weight_decay_parameters()],
                ["position_embedding", *(names[id(p)] for p in groups["relative_position"])],
            )

    def test_packed_projection_matches_split_projection(self) -> None:
        split = build(TEST_CONFIG, seed=7).double()
        packed = build(replace(TEST_CONFIG, packed_qkv=True), seed=7).double()
        baseline = dict(split.named_parameters())
        groups = []
        for name, parameter in packed.named_parameters():
            prefix, _, suffix = name.rpartition(".qkv.")
            originals = ([baseline[f"{prefix}.{part}.{suffix}"] for part in ("query", "key", "value")]
                         if prefix else [baseline[name]])
            groups.append((originals, parameter))
            torch.testing.assert_close(torch.cat(originals) if len(originals) == 3 else originals[0],
                                       parameter, rtol=0, atol=0)
        batch = collate([validate_record(record) for record in synthetic_records(seed=9, count=3)])
        outputs = [model(batch.tokens) for model in (split, packed)]
        for expected, actual in zip(*outputs, strict=True):
            torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10)
        split_optimizer, packed_optimizer = (torch.optim.AdamW(model.parameters()) for model in (split, packed))
        for output, optimizer in zip(outputs, (split_optimizer, packed_optimizer), strict=True):
            policy_value_loss(*output, batch).total.backward()
            optimizer.step()
        for originals, parameter in groups:
            parts = parameter.chunk(3) if len(originals) == 3 else (parameter,)
            for part, original in zip(parts, originals, strict=True):
                torch.testing.assert_close(part, original, rtol=1e-8, atol=1e-10)
            for name in ("exp_avg", "exp_avg_sq"):
                expected = [split_optimizer.state[original][name] for original in originals]
                actual = packed_optimizer.state[parameter][name]
                torch.testing.assert_close(actual, torch.cat(expected) if len(expected) == 3 else expected[0],
                                           rtol=1e-8, atol=1e-10)


class GradientTest(unittest.TestCase):
    def setUp(self) -> None:
        self.model = build()
        self.model.train()
        self.groups = self.model.parameter_groups()

    def test_groups_partition_all_parameters(self) -> None:
        grouped = [id(p) for parameters in self.groups.values() for p in parameters]
        self.assertEqual(len(grouped), len(set(grouped)))
        self.assertEqual(set(grouped), {id(p) for p in self.model.parameters()})
        self.assertEqual(
            set(self.groups),
            {
                "token_embedding",
                "position_embedding",
                "attention",
                "ffn",
                "norm",
                "policy_head",
                "value_head",
            },
        )

    def _backward(self, records: list[dict]) -> None:
        batch = collate([validate_record(record) for record in records])
        policy, value = self.model(batch.tokens)
        loss = policy_value_loss(policy, value, batch)
        self.assertTrue(torch.isfinite(loss.total))
        loss.total.backward()

    def test_every_group_gets_finite_nonzero_gradient_and_is_updated(self) -> None:
        optimizer = torch.optim.AdamW(self.model.parameters(), lr=1e-3, weight_decay=0.0)
        before = {
            name: [p.detach().clone() for p in parameters]
            for name, parameters in self.groups.items()
        }
        self._backward(synthetic_records(seed=7, count=8))
        for name, parameters in self.groups.items():
            with self.subTest(group=name):
                self._assert_group_gradient(parameters)
        optimizer.step()
        for name, parameters in self.groups.items():
            with self.subTest(group=name):
                changed = False
                for parameter, old in zip(parameters, before[name], strict=True):
                    self.assertTrue(torch.isfinite(parameter).all())
                    changed = changed or not torch.equal(parameter, old)
                self.assertTrue(changed)

    def _assert_group_gradient(self, parameters: list[torch.nn.Parameter]) -> None:
        # key の bias のように勾配が恒等的に 0 になる parameter があるので、非 zero は group 単位で見る。
        total = 0.0
        for parameter in parameters:
            self.assertIsNotNone(parameter.grad)
            self.assertTrue(torch.isfinite(parameter.grad).all())
            total += parameter.grad.abs().sum().item()
        self.assertGreater(total, 0.0)

    def test_policy_null_batch_trains_value_path_only(self) -> None:
        records = synthetic_records(seed=8, count=4)
        for record in records:
            record["policy"] = None
        self._backward(records)
        for name, parameters in self.groups.items():
            with self.subTest(group=name):
                if name == "policy_head":
                    self.assertTrue(all(parameter.grad is None for parameter in parameters))
                else:
                    self._assert_group_gradient(parameters)


BOARD_OPTIONS = replace(TEST_CONFIG, ffn_depthwise_conv_kernel=3, rotary_position_2d=True)


class BoardOptionsTest(unittest.TestCase):
    def test_config_round_trip_and_validation(self) -> None:
        for name in ("ffn_depthwise_conv_kernel", "rotary_position_2d"):
            self.assertNotIn(name, TEST_CONFIG.to_dict())
        self.assertEqual(BOARD_OPTIONS.to_dict()["ffn_depthwise_conv_kernel"], 3)
        self.assertIs(BOARD_OPTIONS.to_dict()["rotary_position_2d"], True)
        self.assertEqual(ModelConfig.from_dict(BOARD_OPTIONS.to_dict()), BOARD_OPTIONS)
        self.assertEqual(
            ModelConfig.from_dict({**TEST_CONFIG.to_dict(), "ffn_depthwise_conv_kernel": 0, "rotary_position_2d": False}),
            TEST_CONFIG,
        )
        for kernel in (-1, 2, 19, True, 3.0):
            with self.subTest(kernel=kernel), self.assertRaisesRegex(ValueError, "ffn_depthwise_conv_kernel"):
                replace(TEST_CONFIG, ffn_depthwise_conv_kernel=kernel)
        with self.assertRaisesRegex(ValueError, "booleans"):
            replace(TEST_CONFIG, rotary_position_2d=1)
        with self.assertRaisesRegex(ValueError, "divisible by 4"):
            ModelConfig(layers=1, width=24, heads=4, ffn_width=32, rotary_position_2d=True)

    def test_enabled_options_add_only_their_parameters(self) -> None:
        base = build(seed=3).state_dict()
        for config, added in (
            (replace(TEST_CONFIG, ffn_depthwise_conv_kernel=5),
             {f"blocks.{layer}.ffn.board_conv_weight": (128, 1, 5, 5) for layer in range(TEST_CONFIG.layers)}),
            (replace(TEST_CONFIG, rotary_position_2d=True),
             {f"blocks.{layer}.attention.rotary_frequencies": (4, 4, 2) for layer in range(TEST_CONFIG.layers)}),
        ):
            with self.subTest(config=config.to_dict()):
                state = build(config, seed=3).state_dict()
                self.assertEqual({name: tuple(state[name].shape) for name in set(state) - set(base)}, added)
                self.assertEqual(set(base) - set(state), set())
                for name, value in base.items():
                    self.assertTrue(torch.equal(value, state[name]), name)

    def test_initial_options_match_the_plain_model(self) -> None:
        tokens = token_batch(11, 3)
        for packed in (False, True):
            base = replace(TEST_CONFIG, packed_qkv=packed, qk_norm=packed)
            expected = build(base, seed=7).double()(tokens)
            conv = build(replace(base, ffn_depthwise_conv_kernel=3), seed=7).double()
            rotary = build(replace(base, rotary_position_2d=True), seed=7).double()
            self.assertFalse(torch.allclose(rotary(tokens)[0], expected[0]))
            with torch.no_grad():
                for frequencies in rotary.rotary_position_parameters():
                    frequencies.zero_()
            for name, model in (("conv", conv), ("rotary", rotary)):
                with self.subTest(packed=packed, option=name):
                    for want, got in zip(expected, model(tokens), strict=True):
                        torch.testing.assert_close(got, want, rtol=1e-12, atol=1e-12)

    def test_board_conv_mixes_board_neighbours_only(self) -> None:
        torch.manual_seed(5)
        ffn = FeedForward(8, 16, depthwise_conv_kernel=3).double()
        with torch.no_grad():
            ffn.board_conv_weight.normal_()
        inputs = torch.randn(1, 96, 8, dtype=torch.float64)
        reference = ffn(inputs)
        for position in (0, 40, 80, 81, 95):
            changed = inputs.clone()
            changed[0, position] += 1.0
            moved = (ffn(changed) - reference).abs().sum(dim=-1)[0] > 0
            if position < SQUARE_COUNT:
                row, column = divmod(position, 9)
                expected = {
                    r * 9 + c for r in range(row - 1, row + 2) for c in range(column - 1, column + 2)
                    if 0 <= r < 9 and 0 <= c < 9
                }
            else:
                expected = {position}
            with self.subTest(position=position):
                self.assertEqual(set(torch.nonzero(moved).flatten().tolist()), expected)

    def test_rotary_scores_depend_on_board_offsets_only(self) -> None:
        torch.manual_seed(5)
        attention = SelfAttention(32, 4, rotary_position_2d=True).double()
        with torch.no_grad():
            attention.rotary_frequencies.normal_()
        angles = attention.rotary_angles()
        cos, sin = angles.cos().double(), angles.sin().double()
        content = torch.randn(1, 4, 1, 8, dtype=torch.float64).expand(1, 4, 96, 8)
        rotated = attention._rotate(content, cos, sin)
        torch.testing.assert_close(rotated[:, :, SQUARE_COUNT:], content[:, :, SQUARE_COUNT:], rtol=0, atol=0)
        scores = torch.matmul(rotated, rotated.transpose(-2, -1))[0, :, :SQUARE_COUNT, :SQUARE_COUNT]
        by_offset: dict[tuple[int, int], torch.Tensor] = {}
        for query in range(SQUARE_COUNT):
            for key in range(SQUARE_COUNT):
                offset = (query // 9 - key // 9, query % 9 - key % 9)
                want = by_offset.setdefault(offset, scores[:, query, key])
                torch.testing.assert_close(scores[:, query, key], want, rtol=1e-10, atol=1e-10)
        self.assertEqual(len(by_offset), 17 * 17)
        self.assertFalse(torch.allclose(by_offset[(0, 1)], by_offset[(1, 0)]))

    def test_backends_and_projection_layouts_agree_and_train_options(self) -> None:
        models = []
        for packed, backend in ((False, "explicit"), (False, "sdpa"), (True, "explicit"), (True, "sdpa")):
            torch.manual_seed(7)
            model = SquareTransformer(replace(BOARD_OPTIONS, packed_qkv=packed), attention_backend=backend).double()
            perturb_board_options(model)
            models.append(model)
        batch = collate([validate_record(record) for record in synthetic_records(seed=31, count=3)])
        expected = models[0](batch.tokens)
        for model in models:
            policy, value = model(batch.tokens)
            torch.testing.assert_close(policy, expected[0], rtol=1e-8, atol=1e-10)
            torch.testing.assert_close(value, expected[1], rtol=1e-8, atol=1e-10)
            policy_value_loss(policy, value, batch).total.backward()
        for model in models:
            trained = [*model.rotary_position_parameters(), *(block.ffn.board_conv_weight for block in model.blocks)]
            reference = [*models[0].rotary_position_parameters(),
                         *(block.ffn.board_conv_weight for block in models[0].blocks)]
            for want, got in zip(reference, trained, strict=True):
                self.assertTrue(bool(got.grad.abs().sum() > 0))
                torch.testing.assert_close(got.grad, want.grad, rtol=1e-6, atol=1e-10)

    def test_rotary_angles_stay_float32_under_autocast(self) -> None:
        torch.manual_seed(7)
        model = SquareTransformer(replace(BOARD_OPTIONS, packed_qkv=True), attention_backend="sdpa")
        perturb_board_options(model)
        tokens = token_batch(11, 2)
        reference = model(tokens)
        with torch.autocast("cpu", dtype=torch.bfloat16):
            self.assertEqual(model.blocks[0].attention.rotary_angles().dtype, torch.float32)
            outputs = model(tokens)
        for want, got in zip(reference, outputs, strict=True):
            torch.testing.assert_close(got.float(), want, rtol=0.1, atol=0.05)
        sum(output.float().sum() for output in outputs).backward()
        for frequencies in model.rotary_position_parameters():
            self.assertEqual(frequencies.grad.dtype, torch.float32)
            self.assertTrue(bool(frequencies.grad.abs().sum() > 0))

    def test_parameter_groups_and_weight_decay_exemption(self) -> None:
        model = build(replace(BOARD_OPTIONS, packed_qkv=True, relative_position_bias=True))
        names = {id(p): name for name, p in model.named_parameters()}
        groups = model.parameter_groups()
        grouped = [id(p) for parameters in groups.values() for p in parameters]
        self.assertEqual(len(grouped), len(set(grouped)))
        self.assertEqual(set(grouped), {id(p) for p in model.parameters()})
        self.assertEqual(set(groups) - set(build().parameter_groups()), {"relative_position", "rotary_position"})
        layers = range(TEST_CONFIG.layers)
        self.assertEqual([names[id(p)] for p in groups["rotary_position"]],
                         [f"blocks.{layer}.attention.rotary_frequencies" for layer in layers])
        self.assertLessEqual({f"blocks.{layer}.ffn.board_conv_weight" for layer in layers},
                             {names[id(p)] for p in groups["ffn"]})
        self.assertEqual(
            [names[id(p)] for p in model.no_weight_decay_parameters()],
            ["position_embedding",
             *(f"blocks.{layer}.attention.relative_position_bias_table" for layer in layers),
             *(f"blocks.{layer}.attention.rotary_frequencies" for layer in layers)],
        )


READOUT_OPTIONS = {
    "value_mean_readout": replace(TEST_CONFIG, value_mean_readout=True),
    "policy_hidden_layer": replace(TEST_CONFIG, policy_hidden_layer=True),
    "input_conv_kernel": replace(TEST_CONFIG, input_conv_kernel=3),
    "all": replace(TEST_CONFIG, value_mean_readout=True, policy_hidden_layer=True, input_conv_kernel=5),
}


def perturb_input_conv(model: SquareTransformer, seed: int = 17) -> None:
    """0 から始まる stem の重みを離し、畳み込みが出力に効く状態にする。"""
    if model.input_conv is not None:
        generator = torch.Generator().manual_seed(seed)
        with torch.no_grad():
            weight = model.input_conv.weight
            weight.copy_(0.05 * torch.randn(weight.shape, generator=generator, dtype=weight.dtype))


class ReadoutOptionsTest(unittest.TestCase):
    def test_default_config_dict_is_unchanged(self) -> None:
        self.assertEqual(TEST_CONFIG.to_dict(), {"layers": 2, "width": 32, "heads": 4, "ffn_width": 128})
        disabled = {"value_mean_readout": False, "policy_hidden_layer": False, "input_conv_kernel": 0}
        self.assertEqual(ModelConfig.from_dict({**TEST_CONFIG.to_dict(), **disabled}), TEST_CONFIG)

    def test_config_round_trip_and_validation(self) -> None:
        self.assertEqual(
            READOUT_OPTIONS["all"].to_dict(),
            {**TEST_CONFIG.to_dict(), "value_mean_readout": True, "policy_hidden_layer": True, "input_conv_kernel": 5},
        )
        for config in READOUT_OPTIONS.values():
            self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
        for kernel in (-1, 2, 11, True, 3.0):
            with self.subTest(kernel=kernel), self.assertRaisesRegex(ValueError, "input_conv_kernel"):
                replace(TEST_CONFIG, input_conv_kernel=kernel)
        for name in ("value_mean_readout", "policy_hidden_layer"):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "booleans"):
                replace(TEST_CONFIG, **{name: 1})

    def test_enabled_options_add_only_their_parameters(self) -> None:
        base = build(seed=3).state_dict()
        added = {
            "value_mean_readout": {},
            "policy_hidden_layer": {"policy_hidden.0.weight": (32, 32), "policy_hidden.0.bias": (32,)},
            "input_conv_kernel": {"input_conv.weight": (32, 32, 3, 3)},
            "all": {"policy_hidden.0.weight": (32, 32), "policy_hidden.0.bias": (32,),
                    "input_conv.weight": (32, 32, 5, 5)},
        }
        for name, config in READOUT_OPTIONS.items():
            with self.subTest(option=name):
                state = build(config, seed=3).state_dict()
                self.assertEqual(list(state)[:len(base)], list(base))
                self.assertEqual({key: tuple(state[key].shape) for key in set(state) - set(base)}, added[name])
                for key, value in base.items():
                    self.assertTrue(torch.equal(value, state[key]), key)

    def test_input_conv_starts_as_identity(self) -> None:
        tokens = token_batch(11, 3)
        for base in (TEST_CONFIG, replace(TEST_CONFIG, value_mean_readout=True, policy_hidden_layer=True)):
            for kernel in (1, 3, 9):
                with self.subTest(base=base.to_dict(), kernel=kernel):
                    expected = build(base, seed=7).double()(tokens)
                    model = build(replace(base, input_conv_kernel=kernel), seed=7).double()
                    for want, got in zip(expected, model(tokens), strict=True):
                        torch.testing.assert_close(got, want, rtol=0, atol=0)
                    perturb_input_conv(model)
                    self.assertFalse(torch.allclose(model(tokens)[0], expected[0]))

    def test_input_conv_mixes_board_neighbours_only(self) -> None:
        model = build(replace(TEST_CONFIG, input_conv_kernel=3), seed=5).double()
        perturb_input_conv(model)
        inputs = torch.randn(1, TOKEN_COUNT, 32, dtype=torch.float64)
        reference = model.input_conv(inputs)
        torch.testing.assert_close(reference[:, SQUARE_COUNT:], inputs[:, SQUARE_COUNT:], rtol=0, atol=0)
        for position in (0, 40, 80, 81, 95):
            changed = inputs.clone()
            changed[0, position] += 1.0
            moved = (model.input_conv(changed) - reference).abs().sum(dim=-1)[0] > 0
            if position < SQUARE_COUNT:
                row, column = divmod(position, 9)
                expected = {
                    r * 9 + c for r in range(row - 1, row + 2) for c in range(column - 1, column + 2)
                    if 0 <= r < 9 and 0 <= c < 9
                }
            else:
                expected = {position}
            with self.subTest(position=position):
                self.assertEqual(set(torch.nonzero(moved).flatten().tolist()), expected)

    def test_readouts_use_the_documented_tokens(self) -> None:
        tokens = token_batch(13, 2)
        for name, config in READOUT_OPTIONS.items():
            with self.subTest(option=name):
                model = build(config, seed=9).double().eval()
                perturb_input_conv(model)
                hidden = model._encode(tokens)
                squares = hidden[:, :SQUARE_COUNT]
                if config.policy_hidden_layer:
                    squares = model.policy_hidden(squares)
                pooled = hidden.mean(dim=1) if config.value_mean_readout else hidden[:, CONTEXT_POSITION]
                policy, value = model(tokens)
                torch.testing.assert_close(policy, flatten_policy(model.policy_head(squares)), rtol=0, atol=0)
                torch.testing.assert_close(value, model.value_head(pooled), rtol=0, atol=0)

    def test_forward_backward_and_parameter_groups(self) -> None:
        batch = collate([validate_record(record) for record in synthetic_records(seed=7, count=6)])
        for name, config in READOUT_OPTIONS.items():
            with self.subTest(option=name):
                model = build(config, seed=4)
                groups = model.parameter_groups()
                grouped = [id(p) for parameters in groups.values() for p in parameters]
                self.assertEqual(len(grouped), len(set(grouped)))
                self.assertEqual(set(grouped), {id(p) for p in model.parameters()})
                self.assertEqual(set(groups) - set(build().parameter_groups()),
                                 {"input_conv"} if config.input_conv_kernel else set())
                names = {id(p): key for key, p in model.named_parameters()}
                expected_policy = ["policy_head.weight", "policy_head.bias"]
                if config.policy_hidden_layer:
                    expected_policy += ["policy_hidden.0.weight", "policy_hidden.0.bias"]
                self.assertEqual([names[id(p)] for p in groups["policy_head"]], expected_policy)
                if config.input_conv_kernel:
                    self.assertEqual([names[id(p)] for p in groups["input_conv"]], ["input_conv.weight"])
                policy, value = model(batch.tokens)
                self.assertEqual((policy.shape, value.shape), ((6, POLICY_SIZE), (6, 1)))
                policy_value_loss(policy, value, batch).total.backward()
                for parameter in model.parameters():
                    self.assertIsNotNone(parameter.grad, names[id(parameter)])
                    self.assertTrue(bool(torch.isfinite(parameter.grad).all()))
                for group in ("policy_head", "value_head", "input_conv"):
                    for parameter in groups.get(group, []):
                        self.assertGreater(parameter.grad.abs().sum().item(), 0.0, names[id(parameter)])

    def test_policy_null_batch_leaves_policy_hidden_without_gradient(self) -> None:
        records = synthetic_records(seed=8, count=4)
        for record in records:
            record["policy"] = None
        batch = collate([validate_record(record) for record in records])
        model = build(READOUT_OPTIONS["all"], seed=4)
        policy, value = model(batch.tokens)
        policy_value_loss(policy, value, batch).total.backward()
        self.assertTrue(all(parameter.grad is None for parameter in model.policy_hidden.parameters()))
        self.assertIsNotNone(model.input_conv.weight.grad)

    def test_training_exits_match_forward(self) -> None:
        tokens = token_batch(15, 2)
        options = {"value_mean_readout": True, "policy_hidden_layer": True, "input_conv_kernel": 3}
        for extra in ({"hl_gauss": True}, {"loop_steps": 2, "layers": 8}):
            with self.subTest(extra=extra):
                model = build(replace(TEST_CONFIG, **options, **extra), seed=6).double().eval()
                perturb_input_conv(model)
                policy, value = model(tokens)
                exit_policy, exit_value = model.training_exits(tokens)[-1]
                torch.testing.assert_close(exit_policy, policy, rtol=0, atol=0)
                if model.config.hl_gauss:
                    self.assertEqual(exit_value.shape, (2, 81))
                    centers = (torch.arange(81, dtype=torch.float32) + 0.5) / 81
                    probability = (exit_value.float().softmax(dim=-1) * centers).sum(dim=-1, keepdim=True)
                    exit_value = probability.log() - (1 - probability).log()
                torch.testing.assert_close(exit_value, value)

    def test_unfused_training_forwards_match_model(self) -> None:
        from rshogi_dl._tuned_blocks import tuned_training_forward

        tokens = token_batch(17, 3)
        model = build(READOUT_OPTIONS["all"], seed=8).double()
        perturb_input_conv(model)
        expected = model(tokens)
        forward = tuned_training_forward(model, tokens.shape[0], fused_norm=False)
        for want, got in zip(expected, forward(tokens), strict=True):
            torch.testing.assert_close(got, want, rtol=0, atol=0)

    def test_fused_norm_forward_matches_model_without_compiler(self) -> None:
        from rshogi_dl._residual_norm import compiled_residual_forward

        tokens = token_batch(21, 2)
        model = build(replace(READOUT_OPTIONS["all"], packed_qkv=True), seed=8)
        perturb_input_conv(model)
        with mock.patch("rshogi_dl._residual_norm.torch.compile", side_effect=lambda fn, **_: fn):
            fused = compiled_residual_forward(model)
        native_outputs, fused_outputs = model(tokens), fused(tokens)
        for native, actual in zip(native_outputs, fused_outputs, strict=True):
            torch.testing.assert_close(actual, native, rtol=0, atol=0)
        parameters = tuple(model.parameters())
        native_grads = torch.autograd.grad(sum(out.sum() for out in native_outputs), parameters)
        fused_grads = torch.autograd.grad(sum(out.sum() for out in fused_outputs), parameters)
        for native, actual in zip(native_grads, fused_grads, strict=True):
            torch.testing.assert_close(actual, native)

    def test_forward_rows_matches_forward_with_input_features(self) -> None:
        from rshogi_dl import token_features

        tokens = token_batch(19, 3)
        plies = torch.tensor([1, 40, 120])
        config = replace(READOUT_OPTIONS["all"], attack_features=True, position_features=True)
        model = build(config, seed=10).eval()
        perturb_input_conv(model)
        with torch.no_grad():
            for layer in (model.square_feature_projection, model.position_feature_projection):
                layer.weight.normal_(std=0.3)
        context = token_features.context_columns(tokens, plies)
        rows = token_features.encode_rows(tokens, context, attacks=True)
        with torch.no_grad():
            from_tokens = model(torch.cat((tokens, context), dim=1))
            from_rows = model.forward_rows(rows)
        for want, got in zip(from_tokens, from_rows, strict=True):
            torch.testing.assert_close(got, want)


class EncoderOptionsTest(unittest.TestCase):
    options = (
        {"smolgen": True}, {"gated_attention": True}, {"nested_blocks": 2},
        {"ffn_activation": "swiglu"}, {"norm": "rmsnorm"}, {"linear_bias": False},
        {"ffn_activation": "swiglu", "norm": "rmsnorm", "linear_bias": False},
        dict(nested_blocks=3, smolgen=True, gated_attention=True, ffn_activation="swiglu",
             norm="rmsnorm", linear_bias=False, qk_norm=True, relative_position_bias=True,
             rotary_position_2d=True, ffn_depthwise_conv_kernel=3),
    )

    def test_default_initialization(self) -> None:
        self.assertEqual(TEST_CONFIG.to_dict(), dict(layers=2, width=32, heads=4, ffn_width=128))
        torch.manual_seed(0)
        embedding = torch.nn.Embedding(121, 32)
        layers = {}
        for i in range(2):
            prefix = f"blocks.{i}."
            layers[prefix + "attention_norm"] = torch.nn.LayerNorm(32)
            for name in ("query", "key", "value", "output"):
                layers[prefix + "attention." + name] = torch.nn.Linear(32, 32)
            layers[prefix + "ffn_norm"] = torch.nn.LayerNorm(32)
            layers[prefix + "ffn.expand"] = torch.nn.Linear(32, 128)
            layers[prefix + "ffn.project"] = torch.nn.Linear(128, 32)
        layers["final_norm"] = torch.nn.LayerNorm(32)
        layers["policy_head"] = torch.nn.Linear(32, 27)
        layers["value_head.0"] = torch.nn.Linear(32, 32)
        layers["value_head.2"] = torch.nn.Linear(32, 1)
        torch.nn.init.normal_(embedding.weight, std=0.02)
        expected = {
            "position_embedding": torch.nn.init.normal_(torch.empty(96, 32), std=0.02),
            "token_embedding.weight": embedding.weight,
        }
        for name, layer in layers.items():
            expected.update(layer.state_dict(prefix=name + "."))
        base = build()
        self.assertEqual(list(base.state_dict()), list(expected))
        for options in ({}, {"ffn_activation": "swiglu"}, {"gated_attention": True}, {"smolgen": True}):
            with self.subTest(options=options):
                state = build(replace(TEST_CONFIG, **options)).state_dict()
                for key, weight in expected.items():
                    self.assertTrue(torch.equal(weight, state[key]), key)

    def test_attention_initialization(self) -> None:
        base = build()
        tokens = token_batch(12, 3)
        smolgen = build(replace(TEST_CONFIG, smolgen=True))
        torch.testing.assert_close(smolgen(tokens), base(tokens), rtol=0, atol=0)
        gated = build(replace(TEST_CONFIG, gated_attention=True)).blocks[0].attention
        self.assertGreater(gated.gate.weight.std().item(), 0)
        x = base._embed(tokens)
        attention = base.blocks[0].attention
        q, k, v = (attention._split_heads(layer(x)) for layer in (attention.query, attention.key, attention.value))
        attended = torch.nn.functional.scaled_dot_product_attention(q, k, v)
        mixed = attended.transpose(1, 2).reshape_as(x)
        expected = attention.output(mixed * torch.sigmoid(gated.gate(x)))
        torch.testing.assert_close(gated(x), expected)

    def test_training_and_export(self) -> None:
        combined = dict(self.options[-1], value_mean_readout=True, policy_hidden_layer=True, input_conv_kernel=3)
        for options in (*self.options, combined):
            with self.subTest(options=options):
                config = replace(TEST_CONFIG, **options)
                self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)
                model = build(config)
                perturb_input_conv(model)
                groups = model.parameter_groups()
                self.assertCountEqual([id(p) for g in groups.values() for p in g], list(map(id, model.parameters())))
                if not config.linear_bias:
                    self.assertTrue(all(m.bias is None for m in model.modules() if isinstance(m, torch.nn.Linear)))
                tokens = token_batch(8, 3)
                policy, value = model(tokens)
                (policy.square().mean() + value.square().mean()).backward()
                for name, p in model.named_parameters():
                    self.assertIsNotNone(p.grad, name)
                    self.assertTrue(torch.isfinite(p.grad).all(), name)
                    if "smolgen.project" in name or ".gate.weight" in name:
                        self.assertGreater(p.grad.abs().max().item(), 0)
                with torch.no_grad():
                    for name, p in model.named_parameters():
                        if "smolgen.project" in name or ".gate.weight" in name:
                            p.normal_(std=0.1)
                    expected = ExportModule(model.eval())(tokens)
                settings = export.onnxruntime.SessionOptions()
                settings.intra_op_num_threads = 1
                session = export.onnxruntime.InferenceSession(
                    export.onnx_bytes(model), settings, providers=["CPUExecutionProvider"],
                )
                actual = session.run(None, {"tokens": tokens.numpy()})
                for want, got in zip(expected, actual, strict=True):
                    torch.testing.assert_close(torch.from_numpy(got), want, rtol=1e-4, atol=1e-5)

    def test_nested_parameter_groups(self) -> None:
        model = build(replace(TEST_CONFIG, **self.options[-1]))
        groups = {id(p): name for name, params in model.parameter_groups().items() for p in params}
        outer = model.blocks[0]
        inner = outer.inner[0]
        for layer in (outer.down, outer.up, inner.ffn.gate):
            self.assertEqual(groups[id(layer.weight)], "ffn")
        for layer in (outer.down_norm, outer.up_norm, inner.attention_norm, inner.ffn_norm, model.final_norm):
            self.assertEqual(groups[id(layer.weight)], "norm")
        for layer in (inner.attention.gate, inner.attention.smolgen):
            self.assertTrue(all(groups[id(p)] == "attention" for p in layer.parameters()))

    @staticmethod
    def packed_state(split):
        state = split.copy()
        for name in split:
            if ".attention.query." in name:
                state[name.replace(".query.", ".qkv.")] = torch.cat([
                    state.pop(name.replace(".query.", f".{part}.")) for part in ("query", "key", "value")
                ])
        return state

    packed_options = (*options, dict(
        smolgen=True, gated_attention=True, rotary_position_2d=True, input_conv_kernel=3,
        ffn_activation="swiglu", norm="rmsnorm", linear_bias=False,
    ))

    def test_omitted_encoder_options_keep_initialization(self) -> None:
        config = replace(
            TEST_CONFIG, smolgen=False, gated_attention=False, nested_blocks=0, ffn_activation="gelu",
            norm="layernorm", linear_bias=True, packed_qkv=False,
        )
        self.assertEqual(config.to_dict(), dict(layers=2, width=32, heads=4, ffn_width=128))
        expected = build().state_dict()
        rng = torch.get_rng_state()
        actual = build(config).state_dict()
        self.assertTrue(torch.equal(rng, torch.get_rng_state()))
        self.assertEqual(list(actual), list(expected))
        torch.testing.assert_close(actual, expected, rtol=0, atol=0)

    def test_packed_initialization_and_rng(self) -> None:
        for options in ({}, *self.packed_options):
            with self.subTest(options=options):
                config = replace(TEST_CONFIG, **options)
                split = build(config)
                rng = torch.get_rng_state()
                packed = build(replace(config, packed_qkv=True))
                self.assertTrue(torch.equal(rng, torch.get_rng_state()))
                torch.testing.assert_close(packed.state_dict(), self.packed_state(split.state_dict()), rtol=0, atol=0)

    @staticmethod
    def randomize_smolgen(model):
        with torch.no_grad():
            for attention in model._attentions():
                if attention.smolgen is not None:
                    attention.smolgen.project.weight.normal_(std=0.1)

    def test_attention_outputs_and_gradients(self) -> None:
        tokens = token_batch(8, 2)
        for options in self.packed_options:
            config = replace(TEST_CONFIG, **options)
            reference = build(config).double()
            self.randomize_smolgen(reference)
            perturb_input_conv(reference)
            expected = reference(tokens)
            sum(output.square().mean() for output in expected).backward()
            gradients = {name: p.grad for name, p in reference.named_parameters()}
            for packed, backend in ((False, "sdpa"), (True, "explicit"), (True, "sdpa")):
                with self.subTest(options=options, packed=packed, backend=backend):
                    model = SquareTransformer(replace(config, packed_qkv=packed), attention_backend=backend).double()
                    state = reference.state_dict()
                    model.load_state_dict(self.packed_state(state) if packed else state)
                    self.assertTrue(all(a.attention_backend == backend for a in model._attentions()))
                    actual = model(tokens)
                    torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10)
                    sum(output.square().mean() for output in actual).backward()
                    got = {name: p.grad for name, p in model.named_parameters()}
                    for name, grad in got.items():
                        self.assertIsNotNone(grad, name)
                    want = self.packed_state(gradients) if packed else gradients
                    torch.testing.assert_close(got, want, rtol=1e-6, atol=1e-10)

    def test_packed_sdpa_export(self) -> None:
        tokens = token_batch(8, 3)
        settings = export.onnxruntime.SessionOptions()
        settings.intra_op_num_threads = 1
        for options in self.packed_options:
            with self.subTest(options=options):
                torch.manual_seed(0)
                config = replace(TEST_CONFIG, packed_qkv=True, **options)
                model = SquareTransformer(config, attention_backend="sdpa").eval()
                self.randomize_smolgen(model)
                perturb_input_conv(model)
                with torch.no_grad():
                    expected = ExportModule(model)(tokens)
                session = export.onnxruntime.InferenceSession(
                    export.onnx_bytes(model), settings, providers=["CPUExecutionProvider"],
                )
                actual = session.run(None, {"tokens": tokens.numpy()})
                for want, got in zip(expected, actual, strict=True):
                    torch.testing.assert_close(torch.from_numpy(got), want, rtol=1e-4, atol=1e-5)

    def test_incompatible_paths(self) -> None:
        graph = TrainerConfig(max_steps=1, batch_size=256, device="cuda", precision="bf16", fused_optimizer=True,
                              execution="cuda-graph", attention_backend="sdpa")
        fused = replace(graph, execution="cuda-graph-fused-norm")
        attention = replace(graph, fuse_packed_attention=True)
        expand = replace(fused, compile_ffn=True, fuse_norm_cast=True, fuse_ffn_expand_bias_gradient=True)
        qkv = replace(
            fused, compile_attention=True, fuse_ffn_residual_norm=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            tile_packed_attention_forward=True, fuse_packed_qkv_bias_gradient=True,
        )
        model = replace(TEST_CONFIG, width=256, heads=8, ffn_width=1024, packed_qkv=True)
        for mode in (expand, qkv):
            with self.subTest(mode=mode), self.assertRaisesRegex(TrainingError, "nested_blocks"):
                run_training("", "", "", replace(model, nested_blocks=2), mode)
        for mode, options, message in (
            (replace(fused, fuse_ffn_residual_norm=True), dict(norm="rmsnorm"), "rmsnorm"),
            (replace(fused, fuse_norm_cast=True, fuse_attention_residual_norm=True), dict(norm="rmsnorm"), "rmsnorm"),
            (replace(fused, fuse_norm_cast=True, fuse_final_residual_norm=True), dict(norm="rmsnorm"), "rmsnorm"),
            (attention, dict(smolgen=True), "smolgen"),
            (qkv, dict(gated_attention=True), "gated_attention"),
            (expand, dict(ffn_activation="swiglu"), "swiglu"),
            (expand, dict(linear_bias=False), "linear_bias"),
            (qkv, dict(linear_bias=False), "linear_bias"),
        ):
            with self.subTest(options=options, mode=mode), self.assertRaisesRegex(TrainingError, message):
                run_training("", "", "", replace(model, **options), mode)
        for options in (dict(nested_blocks=1), dict(nested_blocks=2, width=28),
                        dict(nested_blocks=2, width=16, rotary_position_2d=True),
                        dict(norm="other"), dict(ffn_activation="other"), dict(linear_bias=0)):
            with self.assertRaises(ValueError):
                replace(TEST_CONFIG, **options)


if __name__ == "__main__":
    unittest.main()
