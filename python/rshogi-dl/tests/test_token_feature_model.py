"""利き・局面全体の特徴を入力に持つモデルの学習入力・ONNX・engine の推論の一致。"""

from __future__ import annotations

from dataclasses import replace
import json
import math
import os
from pathlib import Path
import random
import unittest

import numpy as np
import onnxruntime
import torch

from rshogi_dl import export, token_features
from rshogi_dl.checkpoint import load_checkpoint
from rshogi_dl.hcpe3_rows import PackedPolicyFrame, _assemble
from rshogi_dl.sharded import convert_jsonl, iter_batches
from rshogi_dl.shuffle_dataset import shuffle_dataset
from rshogi_dl.trainer import TrainerConfig, TrainingError, _initialize_weights, run_training
from rshogi_dl.contract import (
    CPU_PARITY_ATOL, CPU_PARITY_RTOL, INPUT_FORMAT, POLICY_SIZE, TOKEN_COUNT, TOKEN_ID_RANGES,
)
from rshogi_dl.model import TEST_CONFIG, ModelConfig, SquareTransformer

from .support import CORPUS, artifact_tempdir, env_binary, synthetic_records, write_jsonl
from .test_oracle import PROBE_MAX_BATCH, load_oracle, run_lines

CONFIGS = {
    "stm-tokens-v2-attacks": replace(TEST_CONFIG, attack_features=True),
    "stm-tokens-v2-position": replace(TEST_CONFIG, position_features=True),
    "stm-tokens-v2-attacks-position": replace(TEST_CONFIG, attack_features=True, position_features=True),
}


def _perturb_features(model: SquareTransformer, seed: int = 5) -> None:
    generator = torch.Generator().manual_seed(seed)
    with torch.no_grad():
        for layer in (model.square_feature_projection, model.position_feature_projection):
            if layer is not None:
                layer.weight.copy_(0.5 * torch.randn(layer.weight.shape, generator=generator))


def _training_inputs(tokens: torch.Tensor, plies: torch.Tensor, config: ModelConfig) -> torch.Tensor:
    if not config.position_features:
        return tokens
    return torch.cat((tokens, token_features.context_columns(tokens, plies)), dim=1)


def _rows(tokens: torch.Tensor, plies: torch.Tensor, config: ModelConfig) -> torch.Tensor:
    context = token_features.context_columns(tokens, plies) if config.position_features else None
    return token_features.encode_rows(tokens, context, attacks=config.attack_features)


def _fixture_tokens() -> tuple[torch.Tensor, torch.Tensor]:
    path = Path(__file__).resolve().parents[3] / "crates/rshogi-dl/tests/fixtures/stm-tokens-v2.json"
    cases = json.loads(path.read_text(encoding="utf-8"))["cases"]
    tokens = torch.tensor([list(bytes.fromhex(case["row"]))[:TOKEN_COUNT] for case in cases])
    plies = torch.tensor([int(case["sfen"].split()[-1]) for case in cases])
    return tokens.long(), plies


class FeatureModelTest(unittest.TestCase):
    def test_hand_pool_with_features_and_input_conv(self) -> None:
        tokens, plies = _fixture_tokens()
        config = replace(TEST_CONFIG, hand_token_pool=True, ffn_only_layers=(1,), input_conv_kernel=3,
                         attack_features=True, position_features=True)
        model = SquareTransformer(config)
        _perturb_features(model)
        torch.testing.assert_close(model.forward_rows(_rows(tokens, plies, config)),
                                   model(_training_inputs(tokens, plies, config)))

    def test_v1_config_and_names_are_unchanged(self) -> None:
        self.assertEqual(TEST_CONFIG.input_format, INPUT_FORMAT)
        self.assertEqual(TEST_CONFIG.input_width, TOKEN_COUNT)
        self.assertNotIn("attack_features", TEST_CONFIG.to_dict())
        for name, config in CONFIGS.items():
            self.assertEqual(config.input_format, name)
            self.assertEqual(ModelConfig.from_dict(config.to_dict()), config)

    def test_zero_initialized_features_keep_the_v1_outputs(self) -> None:
        tokens, plies = _fixture_tokens()
        torch.manual_seed(3)
        base = SquareTransformer(TEST_CONFIG).eval()
        expected = base(tokens)
        for config in CONFIGS.values():
            torch.manual_seed(3)
            model = SquareTransformer(config).eval()
            for got, want in zip(model(_training_inputs(tokens, plies, config)), expected, strict=True):
                torch.testing.assert_close(got, want)
            groups = model.parameter_groups()
            self.assertIn("input_features", groups)
            self.assertEqual(sum(len(v) for v in groups.values()), len(list(model.parameters())))

    def test_training_inputs_match_engine_rows_and_onnx(self) -> None:
        tokens, plies = _fixture_tokens()
        for name, config in CONFIGS.items():
            with self.subTest(config=name):
                torch.manual_seed(4)
                model = SquareTransformer(config).eval()
                _perturb_features(model)
                with torch.no_grad():
                    from_tokens = model(_training_inputs(tokens, plies, config))
                    rows = _rows(tokens, plies, config)
                    self.assertEqual(rows.shape[1], config.row_width)
                    from_rows = model.forward_rows(rows)
                for got, want in zip(from_rows, from_tokens, strict=True):
                    torch.testing.assert_close(got, want)
                without = SquareTransformer(replace(config, attack_features=False, position_features=False))
                without.load_state_dict(model.state_dict(), strict=False)
                self.assertFalse(torch.allclose(without.eval()(tokens)[1], from_tokens[1]))
                with artifact_tempdir(1) as directory:
                    path = export.export_onnx(model, Path(directory) / "features.onnx")
                    session = onnxruntime.InferenceSession(
                        os.fspath(path), providers=["CPUExecutionProvider"]
                    )
                    policy, value = session.run(None, {"tokens": rows.numpy()})
                np.testing.assert_allclose(policy, from_tokens[0].numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)
                np.testing.assert_allclose(
                    value, torch.sigmoid(from_tokens[1]).numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL
                )


class FeatureTrainingTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = artifact_tempdir()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.data = {}
        for name, seed, count in (("train", 3, 6), ("validation", 4, 3)):
            source = self.root / f"{name}.jsonl"
            write_jsonl(source, synthetic_records(seed=seed, count=count))
            self.data[name] = self.root / name
            convert_jsonl(
                source, self.data[name], shard_records=2,
                teacher_kind="synthetic-validation-targets", split=name, training_status="validation-only",
            )

    def test_cpu_training_runs_and_exported_model_matches_torch(self) -> None:
        config = TrainerConfig(
            max_steps=4, batch_size=3, seed=17, threads=1, log_every=2, deterministic=True,
            validation_only=True, validation_batches=0, max_game_ply=300, entering_king_rule="CSARule24",
        )
        model_config = CONFIGS["stm-tokens-v2-attacks-position"]
        report = run_training(self.data["train"], self.data["validation"], self.root / "run", model_config, config)
        self.assertEqual(report["progress"]["step"], 4)
        model = load_checkpoint(self.root / "run" / "checkpoint.pt").model.eval()
        self.assertEqual(model.config, model_config)
        self.assertTrue(any(layer.weight.abs().sum() > 0 for layer in
                            (model.square_feature_projection, model.position_feature_projection)))
        tokens, plies = _fixture_tokens()
        context = token_features.context_columns(tokens, plies, max_game_ply=300, entering_king_rule="CSARule24")
        with torch.no_grad():
            policy, value = model(torch.cat((tokens, context), dim=1))
        rows = token_features.encode_rows(tokens, context, attacks=True)
        path = export.export_onnx(model, self.root / "trained.onnx")
        session = onnxruntime.InferenceSession(os.fspath(path), providers=["CPUExecutionProvider"])
        got_policy, got_value = session.run(None, {"tokens": rows.numpy()})
        np.testing.assert_allclose(got_policy, policy.numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)
        np.testing.assert_allclose(got_value, torch.sigmoid(value).numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)

    def test_auxiliary_heads_train_with_feature_inputs(self) -> None:
        rng = random.Random(9)
        for name, seed, count in (("auxiliary-train", 31, 6), ("auxiliary-validation", 32, 4)):
            records = synthetic_records(seed=seed, count=count)
            for index, record in enumerate(records):
                moves = 0 if index % 3 == 2 else rng.randint(1, 120)
                record.update(
                    opponent_label=rng.randrange(POLICY_SIZE) if moves > 1 else None,
                    moves_left=moves, end_flags=rng.choice((0, 4, 8)) if moves else 0,
                )
            source = self.root / f"{name}.jsonl"
            write_jsonl(source, records)
            self.data[name] = self.root / name
            convert_jsonl(
                source, self.data[name], shard_records=2,
                teacher_kind="synthetic-validation-targets", split=name, training_status="validation-only",
            )
        model_config = replace(
            CONFIGS["stm-tokens-v2-attacks-position"],
            opponent_policy_head=True, moves_left_head=True, game_end_head=True,
        )
        config = TrainerConfig(
            max_steps=4, batch_size=3, seed=17, threads=1, log_every=1, deterministic=True,
            validation_only=True, validation_batches=0,
        )
        report = run_training(
            self.data["auxiliary-train"], self.data["auxiliary-validation"], self.root / "auxiliary",
            model_config, config,
        )
        self.assertEqual(report["progress"]["step"], 4)
        events = [json.loads(line) for line in (self.root / "auxiliary" / "metrics.jsonl").read_text().splitlines()]
        for row in events:
            for key in ("opponent_policy_loss", "moves_left_loss", "game_end_loss"):
                self.assertTrue(math.isfinite(row[key]) and row[key] > 0, key)
        model = load_checkpoint(self.root / "auxiliary" / "checkpoint.pt").model.eval()
        tokens, plies = _fixture_tokens()
        context = token_features.context_columns(tokens, plies)
        with torch.no_grad():
            policy, value = model(torch.cat((tokens, context), dim=1))
        path = export.export_onnx(model, self.root / "auxiliary.onnx")
        session = onnxruntime.InferenceSession(os.fspath(path), providers=["CPUExecutionProvider"])
        rows = token_features.encode_rows(tokens, context, attacks=True)
        got_policy, got_value = session.run(None, {"tokens": rows.numpy()})
        np.testing.assert_allclose(got_policy, policy.numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)
        np.testing.assert_allclose(got_value, torch.sigmoid(value).numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)

    def test_v1_checkpoint_initializes_feature_runs_with_identical_outputs(self) -> None:
        config = TrainerConfig(
            max_steps=2, batch_size=3, seed=17, threads=1, deterministic=True, validation_only=True,
            validation_batches=0,
        )
        run_training(self.data["train"], self.data["validation"], self.root / "v1", TEST_CONFIG, config)
        source = self.root / "v1" / "checkpoint.pt"
        v1 = load_checkpoint(source).model.eval()
        tokens, plies = _fixture_tokens()
        for name, model_config in CONFIGS.items():
            with self.subTest(config=name):
                model = SquareTransformer(model_config).eval()
                _initialize_weights(model, source)
                with torch.no_grad():
                    for got, want in zip(model(_training_inputs(tokens, plies, model_config)), v1(tokens), strict=True):
                        torch.testing.assert_close(got, want, rtol=0, atol=0)
                report = run_training(
                    self.data["train"], self.data["validation"], self.root / f"init-{name}", model_config,
                    replace(config, max_steps=1), init_weights=source,
                )
                self.assertEqual(report["progress"]["step"], 1)
        with self.assertRaises(TrainingError):
            _initialize_weights(SquareTransformer(replace(TEST_CONFIG, width=64, attack_features=True)), source)

    def test_rule_settings_require_position_features(self) -> None:
        config = TrainerConfig(max_steps=1, batch_size=3, validation_only=True, max_game_ply=300)
        with self.assertRaises(TrainingError):
            run_training(self.data["train"], self.data["validation"], self.root / "rejected", TEST_CONFIG, config)
        with self.assertRaises(ValueError):
            TrainerConfig(max_steps=1, entering_king_rule="Rule27")


class ShardPliesTest(unittest.TestCase):
    def test_jsonl_shards_and_shuffle_keep_plies(self) -> None:
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            records = synthetic_records(seed=5, count=9)
            for index, record in enumerate(records):
                record["ply"] = 3 * index + 1
            source = root / "plies.jsonl"
            write_jsonl(source, records)
            convert_jsonl(source, root / "plies", shard_records=4, teacher_kind="synthetic-validation-targets",
                          split="plies", training_status="validation-only")
            batches = list(iter_batches(root / "plies", 4))
            self.assertEqual(torch.cat([batch.plies for batch in batches]).tolist(), [3 * i + 1 for i in range(9)])
            shuffle_dataset([root / "plies"], root / "shuffled", seed=3, partition_bits=1, shard_records=4)
            shuffled = list(iter_batches(root / "shuffled", 4))
            expected = {tuple(record["tokens"]): record["ply"] for record in records}
            got = {tuple(row.tolist()): int(ply) for batch in shuffled for row, ply in zip(batch.tokens, batch.plies)}
            self.assertEqual(got, expected)
            plain = synthetic_records(seed=6, count=3)
            write_jsonl(root / "plain.jsonl", plain)
            convert_jsonl(root / "plain.jsonl", root / "plain", shard_records=2, teacher_kind="synthetic-validation-targets",
                          split="plain", training_status="validation-only")
            self.assertEqual(torch.cat([batch.plies for batch in iter_batches(root / "plain", 4)]).tolist(), [0, 0, 0])


class Hcpe3PliesTest(unittest.TestCase):
    def test_policy_rows_carry_the_position_ply(self) -> None:
        tokens = bytes(low for low, _ in TOKEN_ID_RANGES)
        payload = (5).to_bytes(2, "little") + (5).to_bytes(2, "little") + (1).to_bytes(2, "little")
        rows = [PackedPolicyFrame(ply, 5, tokens, 0.5, 1, payload) for ply in (0, 41)]
        self.assertEqual(_assemble(rows, 1.0)["plies"].tolist(), [1, 42])


class EngineFeatureModelTest(unittest.TestCase):
    def test_engine_inference_matches_torch(self) -> None:
        binary = env_binary(self, "RSHOGI_MODEL_PROBE_BIN")
        oracle = load_oracle(self)
        sfens = [sfen for _, sfen in CORPUS] + [sfen.replace(" 1", " 470") for _, sfen in CORPUS[:3]]
        tokens = torch.tensor([oracle.tokens_from_sfen(sfen) for sfen in sfens], dtype=torch.int64)
        plies = torch.tensor([int(sfen.split()[-1]) for sfen in sfens])
        tolerance = {"rtol": CPU_PARITY_RTOL, "atol": CPU_PARITY_ATOL}
        for name, config in CONFIGS.items():
            torch.manual_seed(21)
            model = SquareTransformer(config).eval()
            _perturb_features(model)
            with torch.no_grad():
                policy, value = model(_training_inputs(tokens, plies, config))
            expected_policy, expected_value = policy.numpy(), torch.sigmoid(value).numpy()
            with artifact_tempdir(1) as directory:
                onnx_path = export.export_onnx(model, Path(directory) / "probe.onnx")
                for api in ("batch", "parallel", "encoded", "encoded-batch"):
                    self._check_chunks(binary, onnx_path, api, name, sfens, expected_policy, expected_value, tolerance)

    def _check_chunks(self, binary, onnx_path, api, name, sfens, expected_policy, expected_value, tolerance) -> None:
        arguments = [os.fspath(onnx_path), "-1", str(PROBE_MAX_BATCH), "-", "true", api]
        for start in range(0, len(sfens), PROBE_MAX_BATCH):
            chunk = slice(start, start + PROBE_MAX_BATCH)
            with self.subTest(config=name, api=api, start=start):
                stdout = run_lines(binary, arguments, sfens[chunk])
                result = json.loads(stdout)
                got_policy = np.array(result["policy"], dtype=np.float32)
                got_values = np.array(result["values"], dtype=np.float32)
                self.assertEqual(got_policy.shape, (len(sfens[chunk]), POLICY_SIZE))
                np.testing.assert_allclose(got_policy, expected_policy[chunk], **tolerance)
                np.testing.assert_allclose(got_values, expected_value[chunk, 0], **tolerance)


if __name__ == "__main__":
    unittest.main()
