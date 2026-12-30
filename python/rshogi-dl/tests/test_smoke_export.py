from __future__ import annotations

from collections import Counter
import contextlib
from dataclasses import replace
import io
import json
import random
import unittest
from unittest.mock import patch
from pathlib import Path

import numpy as np
import onnx
import torch

from rshogi_dl import export, parity, smoke
from rshogi_dl.checkpoint import CheckpointError, load_checkpoint, save_checkpoint
from rshogi_dl.contract import (
    CPU_PARITY_ATOL,
    CPU_PARITY_RTOL,
    PARITY_BATCH_SIZES,
    POLICY_SIZE,
)
from rshogi_dl.model import INITIAL_CONFIG, TEST_CONFIG, ExportModule, SquareTransformer
from rshogi_dl.paths import ArtifactPathError

from .support import artifact_tempdir, perturb_board_options, random_tokens, synthetic_records, write_jsonl


def run_cli(main, argv: list[str]) -> tuple[int, str, str]:
    stdout, stderr = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        code = main(argv)
    return code, stdout.getvalue(), stderr.getvalue()


class EncoderShapeExportTest(unittest.TestCase):
    def test_onnx_parity(self) -> None:
        options = export.onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        for indices, pool in (((0,), False), ((), True), ((1,), True)):
            with self.subTest(indices=indices, pool=pool):
                config = replace(TEST_CONFIG, ffn_only_layers=indices, hand_token_pool=pool,
                                 packed_qkv=True, qk_norm=True, ffn_depthwise_conv_kernel=3)
                model = SquareTransformer(config, attention_backend="sdpa").eval()
                perturb_board_options(model)
                data = export.onnx_bytes(model)
                session = export.onnxruntime.InferenceSession(data, options, providers=["CPUExecutionProvider"])
                self.assertEqual(session.get_inputs()[0].shape[1], 96)
                metadata = session.get_modelmeta().custom_metadata_map
                self.assertEqual(json.loads(metadata["rshogi.model_config"]), config.to_dict())
                for rows in (1, 3):
                    tokens = torch.tensor([random_tokens(random.Random(i)) for i in range(rows)])
                    with torch.no_grad():
                        expected = ExportModule(model)(tokens)
                    actual = session.run(None, {"tokens": tokens.numpy()})
                    for want, got in zip(expected, actual, strict=True):
                        np.testing.assert_allclose(got, want.numpy(), rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)


class DefaultExportTest(unittest.TestCase):
    def test_default_operator_counts(self) -> None:
        for config, counts in (
            (TEST_CONFIG, {
                "Add": 21, "Constant": 25, "Div": 3, "Erf": 3, "Gather": 2, "Gemm": 2,
                "Identity": 8, "LayerNormalization": 5, "MatMul": 17, "Mul": 8, "Reshape": 9,
                "Sigmoid": 1, "Slice": 1, "Softmax": 2, "Transpose": 9,
            }),
            (INITIAL_CONFIG, {
                "Add": 39, "Constant": 41, "Div": 5, "Erf": 5, "Gather": 2, "Gemm": 2,
                "Identity": 16, "LayerNormalization": 9, "MatMul": 33, "Mul": 14, "Reshape": 17,
                "Sigmoid": 1, "Slice": 1, "Softmax": 4, "Transpose": 17,
            }),
        ):
            with self.subTest(config=config):
                graph = onnx.load_from_string(export.onnx_bytes(SquareTransformer(config))).graph
                self.assertEqual([output.name for output in graph.output], ["output_policy", "output_value"])
                self.assertEqual(Counter(node.op_type for node in graph.node), counts)


class SmokeAndExportTest(unittest.TestCase):
    """smoke -> checkpoint 再読込 -> export -> PyTorch / ONNX Runtime 照合を 1 回の成果物で確かめる。"""

    @classmethod
    def setUpClass(cls) -> None:
        cls.stack = contextlib.ExitStack()
        cls.addClassCleanup(cls.stack.close)
        cls.runs = Path(cls.stack.enter_context(artifact_tempdir(0)))
        cls.models = Path(cls.stack.enter_context(artifact_tempdir(1)))
        cls.fixture = cls.runs / "fixture.jsonl"
        write_jsonl(cls.fixture, synthetic_records(seed=3, count=20))

        cls.run_dir = cls.runs / "run-a"
        cls.report = smoke.run_smoke(cls.fixture, cls.run_dir, TEST_CONFIG, seed=1)
        cls.checkpoint_path = cls.run_dir / smoke.CHECKPOINT_NAME
        cls.onnx_path = cls.models / "model.onnx"
        code, cls.export_stdout, cls.export_stderr = run_cli(
            export.main, ["--checkpoint", str(cls.checkpoint_path), "--output", str(cls.onnx_path)]
        )
        if code != 0:
            raise AssertionError(f"export failed: {cls.export_stderr}")

    def test_smoke_rejects_soft_policy_head(self) -> None:
        with self.assertRaisesRegex(smoke.SmokeError, "soft_policy_head"):
            smoke.run_smoke(self.fixture, self.runs / "soft", replace(TEST_CONFIG, soft_policy_head=True), seed=1)

    def test_smoke_report(self) -> None:
        report = self.report
        self.assertEqual((smoke.SMOKE_STEPS, smoke.SMOKE_BATCH_SIZE), (16, 8))
        self.assertEqual(report["steps"], 16)
        self.assertEqual(report["batch_size"], 8)
        self.assertEqual(report["training_status"], "validation-only")
        self.assertEqual(report["model_config"], TEST_CONFIG.to_dict())
        self.assertEqual(len(report["losses"]), 16)
        self.assertTrue(all(np.isfinite(report["losses"])))
        self.assertLess(report["first_batch_loss_after"], report["first_batch_loss_before"])
        for name, norm in report["max_gradient_norm"].items():
            with self.subTest(group=name):
                self.assertTrue(np.isfinite(norm))
                self.assertGreater(norm, 0.0)
        with open(self.run_dir / smoke.REPORT_NAME, encoding="utf-8") as stream:
            self.assertEqual(json.load(stream), report)
        self.assertEqual(
            sorted(path.name for path in self.run_dir.iterdir()),
            sorted([smoke.CHECKPOINT_NAME, smoke.REPORT_NAME]),
        )

    def test_same_seed_reproduces_and_other_seed_differs(self) -> None:
        repeat = smoke.run_smoke(self.fixture, self.runs / "run-b", TEST_CONFIG, seed=1)
        self.assertEqual(repeat["losses"], self.report["losses"])
        first = load_checkpoint(self.checkpoint_path).model.state_dict()
        second = load_checkpoint(self.runs / "run-b" / smoke.CHECKPOINT_NAME).model.state_dict()
        self.assertTrue(all(torch.equal(first[key], second[key]) for key in first))
        other = smoke.run_smoke(self.fixture, self.runs / "run-c", TEST_CONFIG, seed=2)
        self.assertNotEqual(other["losses"], self.report["losses"])

    def test_checkpoint_reload(self) -> None:
        checkpoint = load_checkpoint(self.checkpoint_path)
        self.assertEqual(checkpoint.model.config, TEST_CONFIG)
        self.assertEqual(checkpoint.step, 16)
        self.assertEqual(checkpoint.seed, 1)
        self.assertEqual(checkpoint.training_status, "validation-only")
        self.assertFalse(checkpoint.model.training)
        optimizer = torch.optim.AdamW(checkpoint.model.parameters())
        optimizer.load_state_dict(checkpoint.optimizer_state)
        self.assertEqual(optimizer.param_groups[0]["lr"], smoke.SMOKE_LEARNING_RATE)
        # 学習後の重みが保存されている (同じ seed の初期値とは違う)。
        torch.manual_seed(1)
        initial = SquareTransformer(TEST_CONFIG).state_dict()
        trained = checkpoint.model.state_dict()
        self.assertFalse(all(torch.equal(initial[key], trained[key]) for key in initial))

    def test_checkpoint_with_other_status_is_rejected(self) -> None:
        payload = torch.load(self.checkpoint_path, map_location="cpu", weights_only=True)
        payload["training_status"] = "released"
        tampered = self.runs / "tampered.pt"
        torch.save(payload, tampered)
        with self.assertRaises(CheckpointError):
            load_checkpoint(tampered)

    def test_smoke_cli_refuses_overwrite_and_bad_inputs(self) -> None:
        code, _, stderr = run_cli(
            smoke.main,
            ["--data", str(self.fixture), "--run-dir", str(self.run_dir), "--config", "test"],
        )
        self.assertEqual(code, 2)
        self.assertIn("overwrite", stderr)

        outside = self.runs.parent.parent / "other-trainer" / "run"
        code, _, stderr = run_cli(
            smoke.main, ["--data", str(self.fixture), "--run-dir", str(outside), "--config", "test"]
        )
        self.assertEqual(code, 2)
        self.assertFalse(outside.exists())

        short = self.runs / "short.jsonl"
        write_jsonl(short, synthetic_records(seed=4, count=7))
        short_run = self.runs / "run-short"
        code, _, stderr = run_cli(
            smoke.main, ["--data", str(short), "--run-dir", str(short_run), "--config", "test"]
        )
        self.assertEqual(code, 2)
        self.assertIn("at least 8", stderr)
        self.assertFalse(short_run.exists())

    def test_smoke_cli_success(self) -> None:
        run_dir = self.runs / "run-cli"
        code, stdout, stderr = run_cli(
            smoke.main,
            ["--data", str(self.fixture), "--run-dir", str(run_dir), "--config", "test", "--seed", "1"],
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("first-batch loss", stdout)
        self.assertTrue((run_dir / smoke.CHECKPOINT_NAME).is_file())

    def test_sdpa_checkpoint_and_export_keep_canonical_representation(self) -> None:
        model = SquareTransformer(TEST_CONFIG, attention_backend="sdpa")
        model.load_state_dict(load_checkpoint(self.checkpoint_path).model.state_dict(), strict=True)
        optimizer = torch.optim.AdamW(model.parameters())
        saved = save_checkpoint(self.runs / "sdpa.pt", model, optimizer, step=0, seed=1)
        restored = load_checkpoint(saved).model
        self.assertEqual(restored.attention_backend, "explicit")
        for key, value in model.state_dict().items():
            self.assertTrue(torch.equal(value, restored.state_dict()[key]), key)
        with patch("rshogi_dl.model.functional.scaled_dot_product_attention") as fused:
            data = export.onnx_bytes(model)
        fused.assert_not_called()
        self.assertEqual(model.attention_backend, "sdpa")
        self.assertTrue(all(block.attention.attention_backend == "sdpa" for block in model.blocks))
        graph = onnx.load_from_string(data).graph
        self.assertEqual(sum(node.op_type == "Softmax" for node in graph.node), TEST_CONFIG.layers)
        options = export.onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        session = export.onnxruntime.InferenceSession(
            data, options, providers=["CPUExecutionProvider"],
        )
        for rows in (1, 3):
            with self.subTest(rows=rows):
                tokens = torch.tensor([random_tokens(random.Random(i + 100)) for i in range(rows)])
                with torch.no_grad():
                    expected = ExportModule(model)(tokens)
                actual = session.run(None, {"tokens": tokens.numpy()})
                for want, got in zip(expected, actual, strict=True):
                    np.testing.assert_allclose(got, want.numpy(), rtol=1e-4, atol=1e-5)

    def test_export_graph_and_metadata(self) -> None:
        self.assertEqual(self.export_stdout.strip(), str(self.onnx_path))
        model = onnx.load(str(self.onnx_path))
        metadata = {entry.key: entry.value for entry in model.metadata_props}
        self.assertEqual(
            metadata,
            {
                "rshogi.input_format": "stm-tokens-v1",
                "rshogi.policy_format": "direction-destination-2187-v1",
                "rshogi.value_format": "stm-expected-score-sigmoid-v1",
                "rshogi.architecture": "square-transformer-v1",
                "rshogi.model_config": '{"ffn_width": 128, "heads": 4, "layers": 2, "width": 32}',
                "rshogi.training_status": "validation-only",
            },
        )
        opsets = {entry.domain: entry.version for entry in model.opset_import}
        self.assertEqual(opsets.get("", opsets.get("ai.onnx")), 18)

        def shape(value_info) -> list:
            return [
                dim.dim_value if dim.HasField("dim_value") else dim.dim_param
                for dim in value_info.type.tensor_type.shape.dim
            ]

        graph = model.graph
        self.assertEqual([value.name for value in graph.input], ["tokens"])
        self.assertEqual(graph.input[0].type.tensor_type.elem_type, onnx.TensorProto.INT64)
        self.assertEqual(shape(graph.input[0]), ["batch", 96])
        self.assertEqual([value.name for value in graph.output], ["output_policy", "output_value"])
        self.assertEqual(shape(graph.output[0]), ["batch", POLICY_SIZE])
        self.assertEqual(shape(graph.output[1]), ["batch", 1])
        for output in graph.output:
            self.assertEqual(output.type.tensor_type.elem_type, onnx.TensorProto.FLOAT)

        op_types = [node.op_type for node in graph.node]
        self.assertFalse([op for op in op_types if "Conv" in op])
        self.assertEqual(op_types.count("Softmax"), TEST_CONFIG.layers)
        self.assertGreaterEqual(op_types.count("MatMul"), 2 * TEST_CONFIG.layers)
        self.assertEqual(op_types.count("Sigmoid"), 1)

    def test_value_only_cli(self) -> None:
        path = self.models / "value.onnx"
        code, _, stderr = run_cli(
            export.main,
            ["--checkpoint", str(self.checkpoint_path), "--output", str(path), "--value-only"],
        )
        self.assertEqual(code, 0, stderr)
        export.verify_onnx_bytes(path.read_bytes(), TEST_CONFIG, value_only=True)

    def test_verification_rejects_other_contracts(self) -> None:
        data = self.onnx_path.read_bytes()
        export.verify_onnx_bytes(data, TEST_CONFIG)
        model = onnx.load_from_string(data)
        del model.metadata_props[:]
        with self.assertRaisesRegex(export.ExportError, "metadata"):
            export.verify_onnx_bytes(model.SerializeToString(), TEST_CONFIG)
        fixed_batch = onnx.load_from_string(data)
        fixed_batch.graph.input[0].type.tensor_type.shape.dim[0].dim_value = 2
        with self.assertRaisesRegex(export.ExportError, "dynamic batch"):
            export.verify_onnx_bytes(fixed_batch.SerializeToString(), TEST_CONFIG)

    def test_ort_fusion_rejects_rmsnorm(self) -> None:
        model = SquareTransformer(replace(TEST_CONFIG, norm="rmsnorm"))
        with self.assertRaisesRegex(export.ExportError, "--ort-fusion.*rmsnorm"):
            export.onnx_bytes(model, ort_fusion=True)

    def test_optional_ort_fusion_preserves_export_contract(self) -> None:
        path = self.models / "ort-fused.onnx"
        code, _, stderr = run_cli(
            export.main,
            ["--checkpoint", str(self.checkpoint_path), "--output", str(path), "--ort-fusion"],
        )
        self.assertEqual(code, 0, stderr)
        model = onnx.load(path)
        fused_ops = {node.op_type for node in model.graph.node if node.domain == "com.microsoft"}
        self.assertLessEqual({"SkipLayerNormalization", "BiasGelu"}, fused_ops)
        with self.assertRaisesRegex(export.ExportError, "non-standard operator"):
            export.verify_onnx_bytes(path.read_bytes(), TEST_CONFIG)
        reference = load_checkpoint(self.checkpoint_path).model
        parity.check_parity(reference, parity.open_session(path, "cpu"), self._parity_tokens(), "cpu")

    def test_export_refuses_overwrite_and_outside_paths(self) -> None:
        arguments = ["--checkpoint", str(self.checkpoint_path), "--output"]
        code, _, stderr = run_cli(export.main, [*arguments, str(self.onnx_path)])
        self.assertEqual(code, 2)
        self.assertIn("overwrite", stderr)
        outside = self.models.parent.parent / "model.onnx"
        code, _, _ = run_cli(export.main, [*arguments, str(outside)])
        self.assertEqual(code, 2)
        self.assertFalse(outside.exists())
        with self.assertRaisesRegex(ArtifactPathError, r"\.onnx"):
            export.export_onnx(load_checkpoint(self.checkpoint_path).model, self.models / "model.bin")
        self.assertFalse((self.models / "model.bin").exists())

    def _parity_tokens(self) -> np.ndarray:
        rng = random.Random(9)
        return np.array([random_tokens(rng) for _ in range(4)], dtype=np.int64)

    def test_torch_and_onnxruntime_agree_on_cpu(self) -> None:
        self.assertEqual((CPU_PARITY_RTOL, CPU_PARITY_ATOL), (1e-4, 1e-5))
        self.assertEqual(PARITY_BATCH_SIZES, (1, 2, 4))
        model = load_checkpoint(self.checkpoint_path).model
        session = parity.open_session(self.onnx_path, "cpu")
        tokens = self._parity_tokens()
        report = parity.check_parity(model, session, tokens, "cpu")
        self.assertEqual(set(report), {"batch1", "batch2", "batch4", "reordered", "repeated"})

        policy, value = parity.onnx_outputs(session, tokens)
        self.assertEqual(policy.shape, (4, POLICY_SIZE))
        self.assertEqual(value.shape, (4, 1))
        self.assertTrue(((value >= 0.0) & (value <= 1.0)).all())
        tolerance = {"rtol": CPU_PARITY_RTOL, "atol": CPU_PARITY_ATOL}

        # 行の並べ替えは出力の並べ替えになる。
        reversed_policy, reversed_value = parity.onnx_outputs(session, tokens[::-1].copy())
        np.testing.assert_allclose(reversed_policy[::-1], policy, **tolerance)
        np.testing.assert_allclose(reversed_value[::-1], value, **tolerance)
        # 同じ行を並べた batch は全行が単独実行と同じ結果になる。
        single_policy, single_value = parity.onnx_outputs(session, tokens[:1])
        repeated_policy, repeated_value = parity.onnx_outputs(session, np.repeat(tokens[:1], 4, axis=0))
        for row in range(4):
            np.testing.assert_allclose(repeated_policy[row : row + 1], single_policy, **tolerance)
            np.testing.assert_allclose(repeated_value[row : row + 1], single_value, **tolerance)
        # 同じ入力の再実行は bit 一致する。
        again_policy, again_value = parity.onnx_outputs(session, tokens)
        self.assertTrue(np.array_equal(policy, again_policy))
        self.assertTrue(np.array_equal(value, again_value))

    def test_qk_norm_export_agrees_with_onnxruntime(self) -> None:
        torch.manual_seed(5)
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, qk_norm=True)).eval()
        with torch.no_grad():
            for block in model.blocks:
                block.attention.query_norm_weight.uniform_(0.5, 1.5)
                block.attention.key_norm_weight.uniform_(0.5, 1.5)
        path = self.models / "qk-norm.onnx"
        export.export_onnx(model, path)
        session = parity.open_session(path, "cpu")
        parity.check_parity(model, session, self._parity_tokens(), "cpu")

    def test_relative_position_bias_export_adds_one_constant_per_layer(self) -> None:
        def operators(model) -> Counter:
            return Counter(node.op_type for node in onnx.load_from_string(export.onnx_bytes(model)).graph.node)

        for packed, backend in ((False, "explicit"), (True, "sdpa")):
            with self.subTest(packed=packed, backend=backend):
                base = replace(TEST_CONFIG, packed_qkv=packed)
                torch.manual_seed(5)
                plain = SquareTransformer(base, attention_backend=backend).eval()
                model = SquareTransformer(replace(base, relative_position_bias=True), attention_backend=backend).eval()
                model.load_state_dict(plain.state_dict(), strict=False)
                with torch.no_grad():
                    for table in model.relative_position_parameters():
                        table.normal_()
                expected = operators(plain)
                expected["Add"] += base.layers
                self.assertEqual(operators(model), expected)
                path = self.models / f"relative-position-{packed}.onnx"
                export.export_onnx(model, path)
                metadata = {entry.key: entry.value for entry in onnx.load(str(path)).metadata_props}
                self.assertIs(json.loads(metadata["rshogi.model_config"])["relative_position_bias"], True)
                session = parity.open_session(path, "cpu")
                tokens = self._parity_tokens()
                parity.check_parity(model, session, tokens, "cpu")
                with torch.no_grad():
                    unbiased = plain(torch.from_numpy(tokens))[0].numpy()
                self.assertFalse(np.allclose(parity.onnx_outputs(session, tokens)[0], unbiased, rtol=1e-3, atol=1e-4))
                fused_path = self.models / f"relative-position-fused-{packed}.onnx"
                export.export_onnx(model, fused_path, ort_fusion=True)
                parity.check_parity(model, parity.open_session(fused_path, "cpu"), tokens, "cpu")

    def test_board_options_export_and_match_torch_on_cpu(self) -> None:
        def operators(model) -> Counter:
            return Counter(node.op_type for node in onnx.load_from_string(export.onnx_bytes(model)).graph.node)

        torch.manual_seed(5)
        plain = operators(SquareTransformer(TEST_CONFIG).eval())
        for options in ({"ffn_depthwise_conv_kernel": 3}, {"rotary_position_2d": True},
                        {"ffn_depthwise_conv_kernel": 5, "rotary_position_2d": True, "packed_qkv": True}):
            with self.subTest(options=options):
                config = replace(TEST_CONFIG, **options)
                torch.manual_seed(5)
                model = SquareTransformer(config, attention_backend="sdpa").eval()
                perturb_board_options(model)
                counts = operators(model)
                self.assertEqual(counts["Conv"], config.layers if config.ffn_depthwise_conv_kernel else 0)
                self.assertEqual(counts["Cos"], config.layers if config.rotary_position_2d else 0)
                self.assertEqual(counts["Softmax"], plain["Softmax"])
                name = "-".join(f"{key}-{value}" for key, value in options.items())
                path = self.models / f"board-{name}.onnx"
                export.export_onnx(model, path)
                metadata = {entry.key: entry.value for entry in onnx.load(str(path)).metadata_props}
                self.assertEqual(json.loads(metadata["rshogi.model_config"]), config.to_dict())
                tokens = self._parity_tokens()
                parity.check_parity(model, parity.open_session(path, "cpu"), tokens, "cpu")
                fused_path = self.models / f"board-fused-{name}.onnx"
                export.export_onnx(model, fused_path, ort_fusion=True)
                parity.check_parity(model, parity.open_session(fused_path, "cpu"), tokens, "cpu")

    def test_readout_options_export_and_match_torch_on_cpu(self) -> None:
        def operators(model) -> Counter:
            return Counter(node.op_type for node in onnx.load_from_string(export.onnx_bytes(model)).graph.node)

        for options in ({"value_mean_readout": True}, {"policy_hidden_layer": True}, {"input_conv_kernel": 3},
                        {"value_mean_readout": True, "policy_hidden_layer": True, "input_conv_kernel": 5,
                         "ffn_depthwise_conv_kernel": 3, "packed_qkv": True},
                        {"value_mean_readout": True, "policy_hidden_layer": True, "input_conv_kernel": 3,
                         "hl_gauss": True}):
            with self.subTest(options=options):
                config = replace(TEST_CONFIG, **options)
                torch.manual_seed(5)
                model = SquareTransformer(config, attention_backend="sdpa").eval()
                perturb_board_options(model)
                if model.input_conv is not None:
                    with torch.no_grad():
                        model.input_conv.weight.normal_(std=0.05)
                counts = operators(model)
                expected_conv = (config.layers if config.ffn_depthwise_conv_kernel else 0) + int(bool(config.input_conv_kernel))
                self.assertEqual(counts["Conv"], expected_conv)
                name = "-".join(f"{key}-{value}" for key, value in options.items())
                path = self.models / f"readout-{name}.onnx"
                export.export_onnx(model, path)
                metadata = {entry.key: entry.value for entry in onnx.load(str(path)).metadata_props}
                self.assertEqual(json.loads(metadata["rshogi.model_config"]), config.to_dict())
                tokens = self._parity_tokens()
                parity.check_parity(model, parity.open_session(path, "cpu"), tokens, "cpu")
                fused_path = self.models / f"readout-fused-{name}.onnx"
                export.export_onnx(model, fused_path, ort_fusion=True)
                parity.check_parity(model, parity.open_session(fused_path, "cpu"), tokens, "cpu")

    def test_readout_options_with_input_features_export_rows_and_match_torch_on_cpu(self) -> None:
        from rshogi_dl import token_features

        config = replace(TEST_CONFIG, value_mean_readout=True, policy_hidden_layer=True, input_conv_kernel=3,
                         attack_features=True, position_features=True)
        torch.manual_seed(5)
        model = SquareTransformer(config).eval()
        with torch.no_grad():
            model.input_conv.weight.normal_(std=0.05)
            for layer in (model.square_feature_projection, model.position_feature_projection):
                layer.weight.normal_(std=0.3)
        tokens = torch.from_numpy(self._parity_tokens())
        context = token_features.context_columns(tokens, torch.tensor([1, 30, 80, 150]))
        rows = token_features.encode_rows(tokens, context, attacks=True)
        with torch.no_grad():
            policy, value_logit = model(torch.cat((tokens, context), dim=1))
        path = export.export_onnx(model, self.models / "readout-features.onnx")
        session = export.onnxruntime.InferenceSession(str(path), providers=["CPUExecutionProvider"])
        got_policy, got_value = session.run(None, {"tokens": rows.numpy()})
        tolerance = {"rtol": CPU_PARITY_RTOL, "atol": CPU_PARITY_ATOL}
        np.testing.assert_allclose(got_policy, policy.numpy(), **tolerance)
        np.testing.assert_allclose(got_value, torch.sigmoid(value_logit).numpy(), **tolerance)

    def test_rotary_with_relative_bias_and_qk_norm_matches_torch_on_cpu(self) -> None:
        for packed in (False, True):
            with self.subTest(packed=packed):
                config = replace(TEST_CONFIG, packed_qkv=packed, qk_norm=True, relative_position_bias=True,
                                 rotary_position_2d=True)
                torch.manual_seed(5)
                model = SquareTransformer(config, attention_backend="sdpa").eval()
                perturb_board_options(model)
                with torch.no_grad():
                    for block in model.blocks:
                        block.attention.query_norm_weight.uniform_(0.5, 1.5)
                        block.attention.key_norm_weight.uniform_(0.5, 1.5)
                    for table in model.relative_position_parameters():
                        table.normal_()
                path = self.models / f"rotary-relative-qk-norm-{packed}.onnx"
                export.export_onnx(model, path)
                parity.check_parity(model, parity.open_session(path, "cpu"), self._parity_tokens(), "cpu")

    def test_default_export_has_no_board_option_operators(self) -> None:
        torch.manual_seed(5)
        counts = Counter(
            node.op_type for node in onnx.load_from_string(export.onnx_bytes(SquareTransformer(TEST_CONFIG))).graph.node
        )
        self.assertFalse({"Conv", "Cos", "Sin"} & set(counts))

    def test_parity_detects_a_different_model(self) -> None:
        torch.manual_seed(123)
        other = SquareTransformer(TEST_CONFIG).eval()
        session = parity.open_session(self.onnx_path, "cpu")
        with self.assertRaises(parity.ParityError):
            parity.check_parity(other, session, self._parity_tokens(), "cpu")

    def test_parity_cli(self) -> None:
        arguments = [
            "--checkpoint",
            str(self.checkpoint_path),
            "--onnx",
            str(self.onnx_path),
            "--data",
            str(self.fixture),
            "--provider",
            "cpu",
        ]
        code, stdout, stderr = run_cli(parity.main, arguments)
        self.assertEqual(code, 0, stderr)
        summary = json.loads(stdout)
        self.assertEqual(summary["provider"], "cpu")
        self.assertIn("CPUExecutionProvider", summary["provider_options"])


if __name__ == "__main__":
    unittest.main()
