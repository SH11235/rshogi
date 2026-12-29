from __future__ import annotations

from contextlib import nullcontext, redirect_stderr
from copy import deepcopy
from dataclasses import replace
from hashlib import sha256
from io import StringIO
import json
import math
import os
from pathlib import Path
import random
import unittest
from unittest import mock

import numpy as np
import onnx
import torch
from torch.optim.optimizer import register_optimizer_step_pre_hook

from rshogi_dl._policy_grad import clear_unused_policy_head_gradients
from rshogi_dl.checkpoint import load_checkpoint
from rshogi_dl._optimizers import BatchedMuon, MuonAdamW, decay_groups
from rshogi_dl._residual_norm import compiled_residual_forward
from rshogi_dl._step_graph import AccumulatingStepGraph
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.contract import POLICY_SIZE
from rshogi_dl.export import export_onnx, onnx_bytes
from rshogi_dl.loss import policy_value_loss
from rshogi_dl.model import TEST_CONFIG, FeedForward, SelfAttention, SquareTransformer
from rshogi_dl.parity import check_parity, open_session
from rshogi_dl.paths import ArtifactPathError
from rshogi_dl.psv_stream import iter_psv_batches
from rshogi_dl.sharded import DatasetError, compress_dataset, convert_jsonl, dataset_info, iter_batches
from rshogi_dl.trainer import (
    TrainerConfig, TrainingError, _config_dict, _graph_replay_warning, _settings, _transfer, evaluate, main, run_training,
)
from rshogi_dl.trainer_checkpoint import (
    ResumeError, capture_rng, load_resume, restore_rng, validate_scaler_state,
)

from .support import artifact_tempdir, synthetic_records, write_jsonl
from .test_psv_stream import psv_fixture


class TrainerConfigTest(unittest.TestCase):
    def test_default_config_dict_keys(self) -> None:
        self.assertEqual(set(_config_dict(TrainerConfig(max_steps=1))), {
            "attention_backend", "batch_size", "checkpoint_every", "compile_mode", "deterministic",
            "device", "execution", "fused_optimizer", "learning_rate", "log_every", "max_steps",
            "precision", "seed", "threads", "validation_batches", "validation_only", "weight_decay",
        })

    def test_gradient_accumulation_config_and_cli(self) -> None:
        for steps in (0, 65, True, 2.0):
            with self.subTest(steps=steps), self.assertRaisesRegex(ValueError, "integer in 1..64"):
                TrainerConfig(max_steps=1, gradient_accumulation_steps=steps)
        with self.assertRaisesRegex(ValueError, "batch_size must be divisible"):
            TrainerConfig(max_steps=1, batch_size=5, gradient_accumulation_steps=2)
        self.assertEqual(TrainerConfig(max_steps=1, gradient_accumulation_steps=64).micro_batch_size, 2)
        with mock.patch("rshogi_dl.trainer.run_training", return_value={}) as run:
            self.assertEqual(main([
                "--train", "train", "--validation", "validation", "--run-dir", "run", "--max-steps", "1",
                "--batch-size", "4096", "--gradient-accumulation-steps", "16",
            ]), 0)
        config = run.call_args.args[4]
        self.assertEqual((config.batch_size, config.gradient_accumulation_steps, config.micro_batch_size), (4096, 16, 256))


class TrainerTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = artifact_tempdir()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.train = self.make_dataset("train", synthetic_records(seed=3, count=5))
        self.validation = self.make_dataset("validation", synthetic_records(seed=4, count=3))
        self.config = TrainerConfig(
            max_steps=7, batch_size=3, seed=17, threads=1, log_every=2,
            deterministic=True, validation_only=True, validation_batches=0,
        )

    def make_dataset(self, name, records, *, shard_records=2) -> Path:
        source = self.root / f"{name}.jsonl"
        write_jsonl(source, records)
        output = self.root / name
        convert_jsonl(
            source, output, shard_records=shard_records,
            teacher_kind="synthetic-validation-targets", split=name, training_status="validation-only",
        )
        return output

    def run_training(self, name, config=None, *, model_config=TEST_CONFIG, **options):
        return run_training(
            self.train, self.validation, self.root / name,
            model_config, config or self.config, **options,
        )

    def assert_nested_equal(self, left, right):
        self.assertEqual(type(left), type(right))
        if isinstance(left, torch.Tensor):
            self.assertTrue(torch.equal(left, right))
        elif isinstance(left, dict):
            self.assertEqual(left.keys(), right.keys())
            for key in left:
                self.assert_nested_equal(left[key], right[key])
        elif isinstance(left, (tuple, list)):
            self.assertEqual(len(left), len(right))
            for first, second in zip(left, right, strict=True):
                self.assert_nested_equal(first, second)
        else:
            self.assertEqual(left, right)

    def test_encoder_shape_resume(self) -> None:
        for indices, pool in (((0,), False), ((), True), ((1,), True)):
            with self.subTest(indices=indices, pool=pool):
                model = replace(TEST_CONFIG, packed_qkv=True, ffn_only_layers=indices, hand_token_pool=pool)
                name = f"encoder-{bool(indices)}-{pool}"
                settings = replace(self.config, max_steps=4, checkpoint_every=2, attention_backend="sdpa")
                self.run_training(name, settings, model_config=model)
                self.run_training(name + "-more", settings, model_config=model,
                                  resume=self.root / name / "resume-0000000002.pt")
                full = load_resume(self.root / name / "resume-final.pt")
                resumed = load_resume(self.root / (name + "-more") / "resume-final.pt")
                self.assertEqual(full["model_config"], model.to_dict())
                for field in ("model_state", "optimizer_state", "progress", "rng"):
                    self.assert_nested_equal(full[field], resumed[field])
                self.assertEqual(load_checkpoint(self.root / name / "checkpoint.pt").model.config, model)

    def test_hand_pool_rejects_fixed_token_kernels(self) -> None:
        model = replace(TEST_CONFIG, packed_qkv=True, hand_token_pool=True)
        graph = replace(self.config, execution="cuda-graph-fused-norm", device="cuda", precision="bf16",
                        fused_optimizer=True, attention_backend="sdpa")
        for config in (replace(graph, fuse_packed_attention=True, fuse_packed_attention_backward=True),
                       replace(graph, compile_ffn=True, fuse_norm_cast=True, fuse_ffn_expand_bias_gradient=True)):
            with self.assertRaisesRegex(TrainingError, "hand_token_pool"):
                self.run_training("fixed", config, model_config=model)
        with self.assertRaisesRegex(ValueError, "96 encoder tokens"):
            tuned_training_forward(SquareTransformer(model), 2, fused_norm=False, fuse_packed_attention=True)

    def test_training_exits_and_augmentation(self):
        model = replace(TEST_CONFIG, layers=8, loop_steps=2, move_geometry_bias=True, hl_gauss=True)
        settings = replace(self.config, max_steps=2, mirror_augmentation=True)
        self.run_training("full", settings, model_config=model)
        self.run_training("start", replace(settings, max_steps=1), model_config=model)
        self.run_training("more", settings, model_config=model, resume=self.root / "start" / "resume-final.pt")
        self.assert_nested_equal(load_resume(self.root / "full" / "resume-final.pt")["model_state"],
                                 load_resume(self.root / "more" / "resume-final.pt")["model_state"])

    def test_cpu_resume_is_bit_exact_across_shards_tail_and_epochs(self) -> None:
        full_report = self.run_training("full")
        first = self.run_training("first", replace(self.config, max_steps=3, checkpoint_every=1))
        self.assertEqual(first["progress"]["sample_cursor"], 3)
        self.assertEqual(first["progress"]["epoch"], 1)
        resumed_report = self.run_training("resumed", resume=self.root / "first" / "resume-final.pt")
        full = load_resume(self.root / "full" / "resume-final.pt")
        self.assertNotIn("averaging_state", full)
        self.assertNotIn("weight_average", full["trainer_config"])
        resumed = load_resume(self.root / "resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "scaler_state", "scheduler_state", "progress", "rng"):
            self.assert_nested_equal(full[field], resumed[field])
        self.run_training("mid-resumed", resume=self.root / "first" / "resume-0000000002.pt")
        intermediate = load_resume(self.root / "mid-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(full[field], intermediate[field])
        self.assertEqual(full_report["progress"], {
            "step": 7, "optimizer_updates": 7, "policy_optimizer_updates": 7,
            "epoch": 3, "sample_cursor": 3, "samples_seen": 18,
        })
        self.assertEqual(full_report["amp_skipped_steps"], 0)
        self.assertEqual(resumed_report["segment_samples"], 10)
        self.assertEqual(resumed_report["validation"]["rows"], 3)
        canonical = load_checkpoint(self.root / "resumed" / "checkpoint.pt")
        self.assert_nested_equal(canonical.model.state_dict(), resumed["model_state"])
        self.assertEqual(canonical.training_status, "validation-only")

    def test_cpu_gradient_accumulation_matches_one_batch(self) -> None:
        records = synthetic_records(seed=45, count=8)
        for record in records:
            if record["policy"] is None:
                record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("all-policy", records)
        config = replace(self.config, max_steps=1, batch_size=8, log_every=1, adamw_epsilon=1e-5)
        for optimizer in ("adamw", "batched-muon"):
            options = {}
            if optimizer == "batched-muon":
                options = dict(device="cuda", precision="bf16", fused_optimizer=True, muon_learning_rate=0.002)
            for clip in (0.0, 0.05):
                for steps in (1, 2, 4):
                    with self.subTest(optimizer=optimizer, clip=clip, steps=steps):
                        name = f"{optimizer}-{clip}-{steps}"
                        # Muon の CLI は CUDA 専用。CPU 上で autocast を外して実際の optimizer を比較する。
                        with (
                            mock.patch("rshogi_dl.trainer._settings", side_effect=lambda _: _settings(config)),
                            mock.patch("rshogi_dl.trainer._autocast", side_effect=lambda _: nullcontext()),
                        ):
                            report = self.run_training(name, replace(
                                config, optimizer=optimizer, clip_grad_norm=clip, gradient_accumulation_steps=steps,
                                **options,
                            ), extra_metrics=True)
                        saved = load_resume(self.root / name / "resume-final.pt")
                        event = json.loads((self.root / name / "metrics.jsonl").read_text())
                        self.assertEqual(report["progress"], {
                            "step": 1, "optimizer_updates": 1, "policy_optimizer_updates": 1,
                            "epoch": 1, "sample_cursor": 0, "samples_seen": 8,
                        })
                        if steps == 1:
                            expected = saved["model_state"]
                            expected_optimizer = saved["optimizer_state"]
                            expected_event = event
                        else:
                            muon_names = saved["optimizer_state"].get("parameter_names", {}).get("muon", ())
                            for parameter, actual in saved["model_state"].items():
                                # Muon の直交化は BF16 で、加算順の差が丸めを 1 段動かす。勾配の一致は FP32 の momentum で比べる。
                                atol = 2e-4 if parameter in muon_names else 2e-6
                                torch.testing.assert_close(actual, expected[parameter], rtol=2e-5, atol=atol)
                            if muon_names:
                                torch.testing.assert_close(
                                    saved["optimizer_state"]["muon"]["state"], expected_optimizer["muon"]["state"],
                                    rtol=2e-5, atol=1e-8,
                                )
                            for key in ("loss", "policy_loss", "value_loss", "gradient_norm"):
                                self.assertAlmostEqual(event[key], expected_event[key], delta=2e-6)

    def test_gradient_accumulation_resume_with_partial_batches(self) -> None:
        self.train = self.make_dataset("uneven-tail", synthetic_records(seed=46, count=7))
        config = replace(
            self.config, batch_size=4, gradient_accumulation_steps=2, checkpoint_every=1,
            warmup_steps=2, weight_average="swa", weight_average_start_step=2, weight_average_every=2,
        )
        report = self.run_training("accumulated", config)
        self.assertEqual(report["progress"], {
            "step": 7, "optimizer_updates": 7, "policy_optimizer_updates": 7,
            "epoch": 3, "sample_cursor": 4, "samples_seen": 25,
        })
        self.assertEqual(report["weight_average_samples"], 3)
        checkpoint = self.root / "accumulated" / "resume-0000000002.pt"
        self.assertEqual(load_resume(checkpoint)["trainer_config"]["gradient_accumulation_steps"], 2)
        resumed = self.run_training("accumulated-resumed", config, resume=checkpoint)
        self.assertEqual(resumed["segment_samples"], 18)
        full = load_resume(self.root / "accumulated" / "resume-final.pt")
        resumed = load_resume(self.root / "accumulated-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "progress", "rng", "scheduler_state", "averaging_state"):
            self.assert_nested_equal(full[field], resumed[field])
        for source in ("resume", "branch_from"):
            with self.subTest(source=source), self.assertRaisesRegex(ResumeError, "configuration differs"):
                self.run_training("changed", replace(config, gradient_accumulation_steps=1), **{source: checkpoint})

    def test_cpu_gradient_accumulation_matches_mixed_policy_batch(self) -> None:
        records = synthetic_records(seed=45, count=7)
        for record in records[2:6]:
            record["policy"] = None
        self.train = self.make_dataset("mixed-policy", records)
        model_config = replace(TEST_CONFIG, soft_policy_head=True)
        config = replace(
            self.config, max_steps=1, batch_size=8, log_every=1,
            policy_loss_weight=1.3, value_loss_weight=0.7, policy_entropy_weight=0.2,
            soft_policy_weight_scale=0.4,
        )

        def run(steps):
            gradients = []

            def capture_gradients(optimizer, args, kwargs):
                gradients.extend(
                    parameter.grad.detach().clone() if parameter.grad is not None else None
                    for group in optimizer.param_groups for parameter in group["params"]
                )

            name = f"mixed-policy-{steps}"
            with register_optimizer_step_pre_hook(capture_gradients):
                self.run_training(
                    name, replace(config, gradient_accumulation_steps=steps),
                    model_config=model_config, extra_metrics=True,
                )
            event = json.loads((self.root / name / "metrics.jsonl").read_text())
            return gradients, event

        expected_gradients, expected_event = run(1)
        self.assertTrue(expected_gradients)
        for steps in (2, 4):
            with self.subTest(steps=steps):
                gradients, event = run(steps)
                for key in ("loss", "policy_loss", "value_loss", "soft_policy_loss"):
                    self.assertAlmostEqual(event[key], expected_event[key], delta=2e-6)
                torch.testing.assert_close(gradients, expected_gradients, rtol=2e-5, atol=2e-7)

    def test_accumulation_preserves_policy_gradients_across_policy_free_micros(self) -> None:
        records = synthetic_records(seed=44, count=12)
        for index, record in enumerate(records):
            record["policy"] = [[record["legal_labels"][0], 1]] if index < 2 or index >= 10 else None
        self.train = self.make_dataset("partly-policy", records)
        config = replace(self.config, max_steps=3, batch_size=4, gradient_accumulation_steps=2, weight_decay=0.05)
        report = self.run_training("policy-micros", config, model_config=replace(TEST_CONFIG, soft_policy_head=True))
        self.assertEqual(report["progress"]["optimizer_updates"], 3)
        self.assertEqual(report["progress"]["policy_optimizer_updates"], 2)

    def test_learning_rate_steps_survive_resume_before_and_after_change(self) -> None:
        config = replace(self.config, learning_rate_steps=((2, 0.0005), (5, 0.0001)), log_every=1)
        full = self.run_training("scheduled-full", config)
        rates = [json.loads(line)["learning_rate"]
                 for line in (self.root / "scheduled-full" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual(rates, [0.001, 0.001, 0.0005, 0.0005, 0.0005, 0.0001, 0.0001])
        expected = load_resume(self.root / "scheduled-full" / "resume-final.pt")
        for split in (2, 4):
            first = f"scheduled-first-{split}"
            continued = f"scheduled-resume-{split}"
            self.run_training(first, replace(config, max_steps=split))
            report = self.run_training(continued, config, resume=self.root / first / "resume-final.pt")
            resumed = load_resume(self.root / continued / "resume-final.pt")
            self.assertEqual(report["progress"], full["progress"])
            self.assert_nested_equal(resumed["model_state"], expected["model_state"])
            self.assert_nested_equal(resumed["optimizer_state"], expected["optimizer_state"])

    def test_weight_averages_follow_snapshot_schedule_and_resume(self) -> None:
        baseline = replace(self.config, checkpoint_every=1)
        self.run_training("average-reference", baseline)
        reference = self.root / "average-reference"
        snapshots = [
            load_resume(reference / filename)["model_state"]
            for filename in ("resume-0000000003.pt", "resume-0000000005.pt", "resume-final.pt")
        ]
        for method, decay, weights in (("swa", baseline.ema_decay, (1 / 3,) * 3),
                                       ("ema", 0.5, (0.25, 0.25, 0.5))):
            with self.subTest(method=method):
                config = replace(
                    baseline, weight_average=method, weight_average_start_step=3, weight_average_every=2,
                    ema_decay=decay,
                )
                report = self.run_training(f"{method}-full", config)
                complete_dir = self.root / f"{method}-full"
                full = load_resume(complete_dir / "resume-final.pt")
                self.assert_nested_equal(full["model_state"], snapshots[-1])
                self.assertEqual(report["weight_average_samples"], 3)
                self.assertEqual(report["averaged_validation"]["rows"], report["validation"]["rows"])
                exported = load_checkpoint(complete_dir / report["averaged_checkpoint"])
                self.assertEqual(exported.optimizer_state, {})
                self.assertEqual(exported.step, 7)
                self.assert_nested_equal(dict(exported.model.state_dict()), full["averaging_state"]["weights"])
                for name, weight in exported.model.state_dict().items():
                    expected = sum(scale * snapshot[name] for scale, snapshot in zip(weights, snapshots, strict=True))
                    torch.testing.assert_close(weight, expected)
                for split in (2, 5):
                    first_report = self.run_training(f"{method}-first-{split}", replace(config, max_steps=split))
                    if split == 2:
                        self.assertEqual(first_report["weight_average_samples"], 0)
                        self.assertNotIn("averaged_checkpoint", first_report)
                    resume = self.root / f"{method}-first-{split}" / "resume-final.pt"
                    self.run_training(f"{method}-resumed-{split}", config, resume=resume)
                    resumed = load_resume(self.root / f"{method}-resumed-{split}" / "resume-final.pt")
                    self.assert_nested_equal(resumed["averaging_state"], full["averaging_state"])
                    self.assert_nested_equal(resumed["optimizer_state"], full["optimizer_state"])

    def test_resume_rejects_invalid_weight_average_sample_count(self) -> None:
        config = replace(self.config, max_steps=2, weight_average="swa")
        self.run_training("average-source", config)
        state = load_resume(self.root / "average-source" / "resume-final.pt")
        state["averaging_state"]["samples"] = 3
        checkpoint = self.root / "invalid-average.pt"
        torch.save(state, checkpoint)
        with self.assertRaisesRegex(ResumeError, "sampling schedule"):
            self.run_training("invalid-average", config, resume=checkpoint)
    def test_nadam_resumes_with_policy_gaps_and_rate_change(self) -> None:
        self.check_nadam_resume()

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle CUDA device")
    def test_cuda_eager_nadam_resumes_with_policy_gaps_and_rate_change(self) -> None:
        self.check_nadam_resume(device="cuda", precision="bf16")

    def check_nadam_resume(self, **options) -> None:
        records = synthetic_records(seed=27, count=4)
        for index, record in enumerate(records):
            record["policy"] = [[record["legal_labels"][0], 1]] if index >= 2 else None
        self.train = self.make_dataset("nadam-mixed", records)
        config = replace(
            self.config, optimizer="nadam", max_steps=7, batch_size=2, checkpoint_every=1,
            weight_decay=0.1, adamw_betas=(0.9, 0.98), adamw_epsilon=1e-7,
            learning_rate_steps=((2, 0.0005),), **options,
        )
        self.run_training("nadam-full", config)
        output = self.root / "nadam-full"
        full = load_resume(output / "resume-final.pt")
        self.assertEqual(full["progress"]["optimizer_updates"], 7)
        self.assertEqual(full["progress"]["policy_optimizer_updates"], 3)
        group, = full["optimizer_state"]["param_groups"]
        self.assertTrue(group["decoupled_weight_decay"])
        self.assertEqual(group["betas"], (0.9, 0.98))
        self.assertEqual(group["eps"], 1e-7)
        self.assertEqual({state["step"].item() for state in full["optimizer_state"]["state"].values()}, {3, 7})
        for step in (1, 2, 3):
            self.run_training(f"nadam-resumed-{step}", config, resume=output / f"resume-{step:010d}.pt")
            resumed = load_resume(self.root / f"nadam-resumed-{step}" / "resume-final.pt")
            for field in ("model_state", "optimizer_state", "progress", "rng"):
                self.assert_nested_equal(full[field], resumed[field])

        for field, bad in (("mu_product", 0.5), ("step", 6.0)):
            with self.subTest(field=field):
                payload = load_resume(output / "resume-final.pt")
                next(iter(payload["optimizer_state"]["state"].values()))[field] = torch.tensor(bad)
                checkpoint = self.root / f"bad-nadam-{field}.pt"
                torch.save(payload, checkpoint)
                with self.assertRaisesRegex(ResumeError, "recorded parameter update count"):
                    self.run_training(f"bad-nadam-run-{field}", config, resume=checkpoint)

    def test_nadam_rejects_compilation_graphs_and_fused_optimizer(self) -> None:
        for options in ({"execution": "compile"}, {"execution": "cuda-graph"}, {"fused_optimizer": True}):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, "NAdam requires eager"):
                replace(self.config, optimizer="nadam", **options)

    def test_sgd_momentum_and_nesterov_resume_with_policy_gaps(self) -> None:
        self.check_sgd_resume()

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle CUDA device")
    def test_cuda_eager_sgd_momentum_and_nesterov_resume(self) -> None:
        self.check_sgd_resume(device="cuda", precision="bf16")

    def check_sgd_resume(self, **options) -> None:
        records = synthetic_records(seed=27, count=4)
        for index, record in enumerate(records):
            record["policy"] = [[record["legal_labels"][0], 1]] if index >= 2 else None
        self.train = self.make_dataset("sgd-mixed", records)
        for momentum, nesterov in ((0.0, False), (0.9, False), (0.9, True)):
            with self.subTest(momentum=momentum, nesterov=nesterov):
                config = replace(
                    self.config, optimizer="sgd", sgd_momentum=momentum, sgd_nesterov=nesterov,
                    max_steps=7, batch_size=2, checkpoint_every=1, weight_decay=0.1,
                    learning_rate_steps=((2, 0.0005),), **options,
                )
                prefix = f"sgd-{momentum}-{nesterov}"
                self.run_training(prefix, config)
                output = self.root / prefix
                full = load_resume(output / "resume-final.pt")
                state = full["optimizer_state"]
                self.assertEqual((state["updates"], state["policy_updates"]), (7, 3))
                self.assertEqual(state["param_groups"][0]["momentum"], momentum)
                self.assertEqual(state["param_groups"][0]["nesterov"], nesterov)
                self.assertEqual(bool(state["state"]), bool(momentum))
                for step in (1, 2, 3):
                    resumed_name = f"{prefix}-resumed-{step}"
                    self.run_training(resumed_name, config, resume=output / f"resume-{step:010d}.pt")
                    resumed = load_resume(self.root / resumed_name / "resume-final.pt")
                    for field in ("model_state", "optimizer_state", "progress", "rng"):
                        self.assert_nested_equal(full[field], resumed[field])
                state["policy_updates"] = 7
                checkpoint = self.root / f"{prefix}-bad.pt"
                torch.save(full, checkpoint)
                with self.assertRaisesRegex(ResumeError, "SGD optimizer receipts"):
                    self.run_training(f"{prefix}-bad-run", config, resume=checkpoint)
                if momentum:
                    state["policy_updates"] = 3
                    first_buffer = next(iter(state["state"].values()))
                    first_buffer["momentum_buffer"].fill_(float("nan"))
                    bad_buffer = self.root / f"{prefix}-bad-buffer.pt"
                    torch.save(full, bad_buffer)
                    with self.assertRaisesRegex(ResumeError, "invalid SGD momentum buffer"):
                        self.run_training(f"{prefix}-bad-buffer-run", config, resume=bad_buffer)

    def test_sgd_rejects_nesterov_without_momentum_and_compiled_execution(self) -> None:
        with self.assertRaisesRegex(ValueError, "requires positive momentum"):
            replace(self.config, optimizer="sgd", sgd_nesterov=True)
        for options in ({"execution": "compile"}, {"execution": "cuda-graph"}, {"fused_optimizer": True}):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, "SGD requires eager"):
                replace(self.config, optimizer="sgd", **options)

    def test_weighted_loss_and_adamw_options_survive_resume(self) -> None:
        config = replace(
            self.config, log_every=1, policy_loss_weight=0.5, value_loss_weight=2.0,
            adamw_betas=(0, 0.95), adamw_epsilon=1e-7, clip_grad_norm=0.2,
        )
        self.run_training("weighted-full", config)
        self.run_training("weighted-start", replace(config, max_steps=2))
        self.run_training(
            "weighted-resumed", config, resume=self.root / "weighted-start" / "resume-final.pt",
        )
        for line in (self.root / "weighted-full" / "metrics.jsonl").read_text().splitlines():
            row = json.loads(line)
            self.assertAlmostEqual(row["loss"], 0.5 * row["policy_loss"] + 2.0 * row["value_loss"], places=6)
        expected = load_resume(self.root / "weighted-full" / "resume-final.pt")
        resumed = load_resume(self.root / "weighted-resumed" / "resume-final.pt")
        group = expected["optimizer_state"]["param_groups"][0]
        self.assertEqual(group["betas"], (0.0, 0.95))
        self.assertEqual(group["eps"], 1e-7)
        self.assert_nested_equal(resumed["model_state"], expected["model_state"])
        self.assert_nested_equal(resumed["optimizer_state"], expected["optimizer_state"])

    def test_policy_entropy_regularization_resumes_without_changing_loss_reporting(self) -> None:
        config = replace(self.config, policy_entropy_weight=0.1, log_every=1)
        self.run_training("entropy-full", config)
        self.run_training("entropy-part", replace(config, max_steps=2))
        self.run_training("entropy-resumed", config, resume=self.root / "entropy-part" / "resume-final.pt")
        expected = load_resume(self.root / "entropy-full" / "resume-final.pt")
        actual = load_resume(self.root / "entropy-resumed" / "resume-final.pt")
        self.assert_nested_equal(expected["model_state"], actual["model_state"])
        self.assert_nested_equal(expected["optimizer_state"], actual["optimizer_state"])
        rows = [json.loads(line) for line in (self.root / "entropy-full" / "metrics.jsonl").read_text().splitlines()]
        self.assertTrue(any(row["loss"] < row["policy_loss"] + row["value_loss"] - 1e-5 for row in rows))

    def test_zero_policy_weight_does_not_update_policy_head(self) -> None:
        config = replace(self.config, policy_loss_weight=0.0, weight_decay=0.1)
        report = self.run_training("value-only-objective", config)
        self.assertEqual(report["progress"]["policy_optimizer_updates"], 0)
        with self.assertRaisesRegex(ValueError, "value_loss_weight"):
            replace(config, value_loss_weight=0.0)

    def test_warmup_and_cosine_writes_expected_rates_and_resumes(self) -> None:
        config = replace(
            self.config, max_steps=8, warmup_steps=2, cosine_end_step=6, cosine_min_ratio=0.25, log_every=1,
        )
        self.run_training("cosine-full", config)
        rows = [json.loads(line) for line in (self.root / "cosine-full" / "metrics.jsonl").read_text().splitlines()]
        for step, fraction in ((1, 0.5), (2, 1.0), (4, 0.625), (6, 0.25), (8, 0.25)):
            self.assertAlmostEqual(rows[step - 1]["learning_rate"], config.learning_rate * fraction)
        expected = load_resume(self.root / "cosine-full" / "resume-final.pt")
        for step in (1, 4):
            self.run_training(f"cosine-part-{step}", replace(config, max_steps=step))
            self.run_training(
                f"cosine-resume-{step}", config, resume=self.root / f"cosine-part-{step}" / "resume-final.pt",
            )
            actual = load_resume(self.root / f"cosine-resume-{step}" / "resume-final.pt")
            self.assert_nested_equal(actual["model_state"], expected["model_state"])
            self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        with self.assertRaisesRegex(ValueError, "must follow warmup"):
            replace(config, cosine_end_step=2)
        with self.assertRaisesRegex(ValueError, "mutually exclusive"):
            replace(config, learning_rate_steps=((3, config.learning_rate / 2),))

    def test_linear_decay_writes_expected_rates_and_resumes(self) -> None:
        config = replace(
            self.config, max_steps=8, warmup_steps=2, linear_decay_start_step=4, linear_decay_end_step=8, log_every=1,
        )
        self.run_training("linear-full", config)
        rows = [json.loads(line) for line in (self.root / "linear-full" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual(
            [row["learning_rate"] / config.learning_rate for row in rows], [0.5, 1.0, 1.0, 1.0, 1.0, 0.75, 0.5, 0.25],
        )
        expected = load_resume(self.root / "linear-full" / "resume-final.pt")
        self.run_training("linear-part", replace(config, max_steps=6))
        self.run_training("linear-resume", config, resume=self.root / "linear-part" / "resume-final.pt")
        actual = load_resume(self.root / "linear-resume" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        for options, message in (
            ({"linear_decay_end_step": 0}, "requires linear_decay_end_step"),
            ({"linear_decay_start_step": 8}, "start after warmup and before its end"),
            ({"linear_decay_start_step": 1}, "start after warmup and before its end"),
            ({"max_steps": 9}, "must not exceed linear_decay_end_step"),
            ({"cosine_end_step": 6}, "mutually exclusive"),
            ({"learning_rate_steps": ((5, config.learning_rate / 2),)}, "mutually exclusive"),
        ):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, message):
                replace(config, **options)
        graph = {"device": "cuda", "precision": "bf16", "fused_optimizer": True, "execution": "cuda-graph",
                 "optimizer": "batched-muon"}
        for rate in (1e-100, 1e100):
            with self.subTest(muon_learning_rate=rate), self.assertRaisesRegex(ValueError, "Muon learning rates"):
                replace(config, **graph, muon_learning_rate=rate)

    def test_branch_continues_trunk_with_new_schedule(self) -> None:
        trunk = replace(self.config, max_steps=4, weight_average="swa", weight_average_start_step=2)
        self.run_training("trunk", trunk)
        source = self.root / "trunk" / "resume-final.pt"
        branch = replace(self.config, max_steps=7, linear_decay_start_step=4, linear_decay_end_step=7, log_every=1)
        report = self.run_training("branch", branch, branch_from=source)
        self.assertEqual(report["branch_from"], str(source.resolve()))
        self.assertEqual(json.loads((self.root / "branch" / "run.json").read_text())["branch_from"], str(source.resolve()))
        self.assertNotIn("weight_average_samples", report)
        rows = [json.loads(line) for line in (self.root / "branch" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual([row["step"] for row in rows], [5, 6, 7])
        self.assertEqual([row["learning_rate"] / branch.learning_rate for row in rows], [1.0, 2 / 3, 1 / 3])
        self.run_training("straight", branch)
        expected = load_resume(self.root / "straight" / "resume-final.pt")
        actual = load_resume(self.root / "branch" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        self.assertEqual(actual["progress"], expected["progress"])
        self.run_training("branch-part", replace(branch, max_steps=6), branch_from=source)
        self.run_training("branch-resumed", branch, resume=self.root / "branch-part" / "resume-final.pt")
        resumed = load_resume(self.root / "branch-resumed" / "resume-final.pt")
        self.assert_nested_equal(resumed["model_state"], expected["model_state"])
        averaged = replace(branch, weight_average="ema", ema_decay=0.5, weight_average_start_step=5, checkpoint_every=6)
        self.assertEqual(self.run_training("branch-ema", averaged, branch_from=source)["weight_average_samples"], 3)
        self.run_training("branch-ema-resumed", averaged, resume=self.root / "branch-ema" / "resume-0000000006.pt")
        expected_average = load_resume(self.root / "branch-ema" / "resume-final.pt")["averaging_state"]
        resumed_average = load_resume(self.root / "branch-ema-resumed" / "resume-final.pt")["averaging_state"]
        self.assert_nested_equal(resumed_average, expected_average)
        self.assertEqual(load_checkpoint(self.root / "branch-ema" / "checkpoint-averaged.pt").step, 7)
        with self.assertRaisesRegex(TrainingError, "after the branch step"):
            self.run_training("branch-early-average", replace(averaged, weight_average_start_step=4), branch_from=source)
        self.assertFalse((self.root / "branch-early-average").exists())

    def test_branch_loads_trunk_after_step_decay(self) -> None:
        trunk = replace(self.config, max_steps=4, learning_rate_steps=((2, self.config.learning_rate / 4),))
        self.run_training("stepped-trunk", trunk)
        source = self.root / "stepped-trunk" / "resume-final.pt"
        branch = replace(self.config, max_steps=6, linear_decay_start_step=4, linear_decay_end_step=6, log_every=1)
        self.run_training("stepped-branch", branch, branch_from=source)
        rows = [json.loads(line) for line in (self.root / "stepped-branch" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual([row["learning_rate"] / branch.learning_rate for row in rows], [1.0, 0.5])
        saved = load_resume(self.root / "stepped-branch" / "resume-final.pt")["optimizer_state"]["param_groups"]
        self.assertEqual(saved[0]["lr"], branch.learning_rate / 2)

    def test_branch_rejects_other_setting_changes_and_resume_rejects_schedule_change(self) -> None:
        self.run_training("fixed-trunk", replace(self.config, max_steps=3))
        source = self.root / "fixed-trunk" / "resume-final.pt"
        decayed = replace(self.config, linear_decay_start_step=3, linear_decay_end_step=7)
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("wrong-branch", replace(decayed, weight_decay=0.1), branch_from=source)
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("schedule-resume", decayed, resume=source)
        with self.assertRaisesRegex(TrainingError, "mutually exclusive"):
            self.run_training("both", decayed, resume=source, branch_from=source)
        for name in ("wrong-branch", "schedule-resume", "both"):
            self.assertFalse((self.root / name).exists())

    def test_init_weights_starts_from_export_at_first_row(self) -> None:
        source_config = replace(self.config, max_steps=4)
        self.run_training("source", source_config)
        source = self.root / "source" / "checkpoint.pt"
        expected_weights = dict(load_checkpoint(source).model.state_dict())
        self.train = self.make_dataset("new-train", synthetic_records(seed=29, count=5))
        config = replace(self.config, max_steps=1, learning_rate=0.002, warmup_steps=2, log_every=1)
        original_forward = SquareTransformer.forward
        initial_weights = {}

        def forward(model, tokens):
            if not initial_weights:
                initial_weights.update(deepcopy(model.state_dict()))
            return original_forward(model, tokens)

        with (
            mock.patch.object(SquareTransformer, "forward", forward),
            mock.patch("rshogi_dl.trainer.iter_batches", wraps=iter_batches) as batches,
        ):
            report = self.run_training("initialized", config, init_weights=source)
        self.assert_nested_equal(initial_weights, expected_weights)
        train_calls = [call for call in batches.call_args_list if Path(call.args[0]) == self.train]
        self.assertEqual([call.kwargs["start_record"] for call in train_calls], [0])
        self.assertEqual(report["progress"], {
            "step": 1, "optimizer_updates": 1, "policy_optimizer_updates": 1,
            "epoch": 0, "sample_cursor": 3, "samples_seen": 3,
        })
        output = self.root / "initialized"
        metrics = json.loads((output / "metrics.jsonl").read_text())
        self.assertEqual(metrics["learning_rate"], config.learning_rate / 2)
        provenance = {"path": str(source.resolve()), "sha256": sha256(source.read_bytes()).hexdigest()}
        for document in ("run.json", "report.json"):
            self.assertEqual(json.loads((output / document).read_text())["init_weights"], provenance)

    def test_init_weights_rejects_mismatched_model_and_unloadable_checkpoint(self) -> None:
        config = replace(self.config, max_steps=1)
        self.run_training("source", config)
        source = self.root / "source" / "checkpoint.pt"
        wrong_model = replace(TEST_CONFIG, layers=TEST_CONFIG.layers + 1)
        with self.assertRaisesRegex(TrainingError, "model config differs"):
            self.run_training("wrong-model", config, model_config=wrong_model, init_weights=source)
        corrupt = self.root / "corrupt.pt"
        corrupt.write_bytes(b"invalid checkpoint")
        args = [
            "--train", str(self.train), "--validation", str(self.validation),
            "--run-dir", str(self.root / "bad-checkpoint"), "--max-steps", "1", "--validation-only",
        ]
        for checkpoint, model_config, message in (
            (source, wrong_model, "model config differs"),
            (corrupt, TEST_CONFIG, "cannot load init_weights checkpoint"),
        ):
            with self.subTest(checkpoint=checkpoint), redirect_stderr(StringIO()) as stderr:
                self.assertEqual(main([
                    *args, "--model-config", json.dumps(model_config.to_dict()), "--init-weights", str(checkpoint),
                ]), 2)
                self.assertIn(message, stderr.getvalue())
        self.assertFalse((self.root / "wrong-model").exists())
        self.assertFalse((self.root / "bad-checkpoint").exists())

    def test_init_weights_is_mutually_exclusive_with_resume_and_branch(self) -> None:
        args = ["--train", "train", "--validation", "validation", "--run-dir", "run", "--max-steps", "1"]
        for flag in ("--resume", "--branch-from"):
            with self.subTest(flag=flag), redirect_stderr(StringIO()) as stderr:
                with self.assertRaises(SystemExit) as exited:
                    main([*args, flag, "resume.pt", "--init-weights", "checkpoint.pt"])
                self.assertEqual(exited.exception.code, 2)
                self.assertIn("not allowed with argument", stderr.getvalue())
        for keyword in ("resume", "branch_from"):
            with self.subTest(keyword=keyword), self.assertRaisesRegex(TrainingError, "mutually exclusive"):
                self.run_training("conflicting", init_weights="checkpoint.pt", **{keyword: "resume.pt"})

    def test_init_weights_run_can_resume_without_export(self) -> None:
        config = replace(self.config, max_steps=3, warmup_steps=2, weight_average="ema")
        self.run_training("source", config)
        source = self.root / "source" / "checkpoint-averaged.pt"
        self.run_training("initialized-full", config, init_weights=source)
        self.run_training("initialized-part", replace(config, max_steps=1), init_weights=source)
        source.unlink()
        self.run_training("initialized-resumed", config, resume=self.root / "initialized-part" / "resume-final.pt")
        expected = load_resume(self.root / "initialized-full" / "resume-final.pt")
        actual = load_resume(self.root / "initialized-resumed" / "resume-final.pt")
        self.assert_nested_equal(actual, expected)

    def test_selective_weight_decay_exempts_vectors_and_positions_and_resumes(self) -> None:
        config = replace(self.config, weight_decay=0.1, selective_weight_decay=True)
        self.run_training("selective-full", config)
        expected = load_resume(self.root / "selective-full" / "resume-final.pt")
        groups = expected["optimizer_state"]["param_groups"]
        self.assertEqual([group["weight_decay"] for group in groups], [0.1, 0.0])
        model = SquareTransformer(TEST_CONFIG)
        names = {id(parameter): name for name, parameter in model.named_parameters()}
        split = decay_groups(model, model.parameters(), 0.1, selective=True)
        exempt = {names[id(parameter)] for parameter in split[1]["params"]}
        self.assertEqual(exempt, {
            name for name, parameter in model.named_parameters()
            if parameter.ndim < 2 or name == "position_embedding"
        })
        self.assertEqual([len(group["params"]) for group in groups], [len(group["params"]) for group in split])
        self.run_training("selective-part", replace(config, max_steps=4))
        self.run_training("selective-resume", config, resume=self.root / "selective-part" / "resume-final.pt")
        actual = load_resume(self.root / "selective-resume" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        plain = self.run_training("plain-decay", replace(config, selective_weight_decay=False))
        self.assertNotIn("selective_weight_decay", plain["trainer_config"])
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("selective-mismatch", replace(config, selective_weight_decay=False),
                              resume=self.root / "selective-part" / "resume-final.pt")
        for options in ({"weight_decay": 0.0}, {"optimizer": "nadam"}, {"optimizer": "sgd"}):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, "selective_weight_decay requires"):
                replace(config, **options)

    def test_relative_position_bias_trains_resumes_and_is_exempt_from_weight_decay(self) -> None:
        model_config = replace(TEST_CONFIG, relative_position_bias=True)
        tables = [f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(TEST_CONFIG.layers)]
        model = SquareTransformer(model_config)
        names = {id(parameter): name for name, parameter in model.named_parameters()}
        split = decay_groups(model, model.parameters(), 0.1, selective=True)
        self.assertEqual([group["weight_decay"] for group in split], [0.1, 0.0])
        self.assertEqual({names[id(parameter)] for parameter in split[1]["params"]}, {
            name for name, parameter in model.named_parameters()
            if parameter.ndim < 2 or name == "position_embedding" or name in tables
        })
        self.assertEqual(len(split[0]["params"]) + len(split[1]["params"]), len(names))
        self.assertEqual(len(decay_groups(model, model.parameters(), 0.1, selective=False)), len(names))

        config = replace(self.config, weight_decay=0.1, selective_weight_decay=True)
        full = self.run_training("relative-full", config, model_config=model_config)
        self.assertIs(full["model_config"]["relative_position_bias"], True)
        expected = load_resume(self.root / "relative-full" / "resume-final.pt")
        self.assertIs(expected["model_config"]["relative_position_bias"], True)
        self.assertEqual(
            [len(group["params"]) for group in expected["optimizer_state"]["param_groups"]],
            [len(group["params"]) for group in split],
        )
        for name in tables:
            self.assertEqual(tuple(expected["model_state"][name].shape), (TEST_CONFIG.heads, 289))
        self.run_training("relative-untrained", replace(config, max_steps=1, learning_rate=1e-30),
                          model_config=model_config)
        untrained = load_resume(self.root / "relative-untrained" / "resume-final.pt")["model_state"]
        for name in tables:
            self.assertFalse(torch.equal(expected["model_state"][name], untrained[name]), name)
        self.run_training("relative-part", replace(config, max_steps=4), model_config=model_config)
        self.run_training("relative-resume", config, model_config=model_config,
                          resume=self.root / "relative-part" / "resume-final.pt")
        actual = load_resume(self.root / "relative-resume" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("relative-mismatch", config, resume=self.root / "relative-part" / "resume-final.pt")
        plain = self.run_training("relative-plain", config)
        self.assertNotIn("relative_position_bias", plain["model_config"])
        self.assertNotIn(
            "relative_position_bias", load_resume(self.root / "relative-plain" / "resume-final.pt")["model_config"],
        )

    def test_relative_position_bias_rejects_packed_attention_kernels(self) -> None:
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph-fused-norm", attention_backend="sdpa", fuse_packed_attention=True,
        )
        variants = (
            config,
            replace(config, fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
                    tile_packed_attention_forward=True),
            self.packed_qkv_bias_config(),
        )
        for index, variant in enumerate(variants):
            model_config = replace(
                TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True,
                relative_position_bias=True,
            )
            with self.subTest(index=index), self.assertRaisesRegex(
                TrainingError, "cannot be used with relative_position_bias",
            ):
                self.run_training(f"relative-packed-{index}", variant, model_config=model_config)
            self.assertFalse((self.root / f"relative-packed-{index}").exists())

    def test_board_options_train_and_resume(self) -> None:
        model_config = replace(TEST_CONFIG, ffn_depthwise_conv_kernel=3, rotary_position_2d=True)
        layers = range(TEST_CONFIG.layers)
        convolutions = [f"blocks.{layer}.ffn.board_conv_weight" for layer in layers]
        frequencies = [f"blocks.{layer}.attention.rotary_frequencies" for layer in layers]
        model = SquareTransformer(model_config)
        names = {id(parameter): name for name, parameter in model.named_parameters()}
        split = decay_groups(model, model.parameters(), 0.1, selective=True)
        exempt = {names[id(parameter)] for parameter in split[1]["params"]}
        self.assertLessEqual({*frequencies, *convolutions}, exempt)

        config = replace(self.config, weight_decay=0.1, selective_weight_decay=True)
        full = self.run_training("board-full", config, model_config=model_config)
        self.assertEqual([group["weight_decay"] for group in split], [0.1, 0.0])
        self.assertEqual(full["model_config"], model_config.to_dict())
        expected = load_resume(self.root / "board-full" / "resume-final.pt")
        initial = SquareTransformer(model_config).state_dict()
        for name in (*convolutions, *frequencies):
            self.assertTrue(bool(torch.isfinite(expected["model_state"][name]).all()), name)
            self.assertFalse(torch.equal(expected["model_state"][name], initial[name]), name)
        self.run_training("board-part", replace(config, max_steps=4), model_config=model_config)
        self.run_training("board-resume", config, model_config=model_config,
                          resume=self.root / "board-part" / "resume-final.pt")
        actual = load_resume(self.root / "board-resume" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("board-mismatch", config, resume=self.root / "board-part" / "resume-final.pt")

    def test_board_options_reject_kernels_that_skip_them(self) -> None:
        attention = self.packed_qkv_bias_config()
        model_config = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True,
                               rotary_position_2d=True)
        with self.assertRaisesRegex(TrainingError, "rotary_position_2d"):
            self.run_training("rotary-packed", attention, model_config=model_config)
        ffn = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True, batch_size=256,
            execution="cuda-graph-fused-norm", fuse_norm_cast=True, compile_ffn=True,
            fuse_ffn_expand_bias_gradient=True,
        )
        model_config = replace(TEST_CONFIG, width=256, heads=8, ffn_width=1024, ffn_depthwise_conv_kernel=3)
        with self.assertRaisesRegex(TrainingError, "without the board convolution"):
            self.run_training("conv-fused-ffn", ffn, model_config=model_config)
        self.assertFalse((self.root / "rotary-packed").exists())
        self.assertFalse((self.root / "conv-fused-ffn").exists())

    def test_readout_options_train_and_resume(self) -> None:
        model_config = replace(TEST_CONFIG, value_mean_readout=True, policy_hidden_layer=True, input_conv_kernel=3)
        trained = ("input_conv.weight", "policy_hidden.0.weight", "policy_hidden.0.bias")
        full = self.run_training("readout-full", self.config, model_config=model_config)
        self.assertEqual(full["model_config"], model_config.to_dict())
        expected = load_resume(self.root / "readout-full" / "resume-final.pt")
        initial = SquareTransformer(model_config).state_dict()
        for name in trained:
            self.assertTrue(bool(torch.isfinite(expected["model_state"][name]).all()), name)
            self.assertFalse(torch.equal(expected["model_state"][name], initial[name]), name)
        self.run_training("readout-part", replace(self.config, max_steps=4), model_config=model_config)
        self.run_training("readout-resume", self.config, model_config=model_config,
                          resume=self.root / "readout-part" / "resume-final.pt")
        actual = load_resume(self.root / "readout-resume" / "resume-final.pt")
        self.assert_nested_equal(actual["model_state"], expected["model_state"])
        self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])

    def test_readout_options_use_adamw_under_muon(self) -> None:
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, value_mean_readout=True,
                                          policy_hidden_layer=True, input_conv_kernel=3))
        plain = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        reference = MuonAdamW(plain, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False, batched=True)
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False, batched=True)
        names = optimizer.state_dict()["parameter_names"]
        self.assertEqual(names["muon"], reference.state_dict()["parameter_names"]["muon"])
        self.assertEqual(
            sorted(set(names["adamw"]) - set(reference.state_dict()["parameter_names"]["adamw"])),
            ["input_conv.weight", "policy_hidden.0.bias", "policy_hidden.0.weight"],
        )

    def test_board_options_use_adamw_under_muon(self) -> None:
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, ffn_depthwise_conv_kernel=3,
                                          rotary_position_2d=True))
        plain = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        reference = MuonAdamW(plain, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False, batched=True)
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False, batched=True)
        names = optimizer.state_dict()["parameter_names"]
        self.assertEqual(names["muon"], reference.state_dict()["parameter_names"]["muon"])
        self.assertEqual(
            [name for name in names["adamw"] if "board_conv" in name or "rotary" in name],
            [f"blocks.{layer}.{part}" for layer in range(TEST_CONFIG.layers)
             for part in ("attention.rotary_frequencies", "ffn.board_conv_weight")],
        )

    def test_relative_position_tables_use_adamw_under_muon(self) -> None:
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, relative_position_bias=True))
        tables = [f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(TEST_CONFIG.layers)]
        plain = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        reference = MuonAdamW(plain, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False, batched=True)
        for selective in (False, True):
            optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0.01, capturable=False,
                                  batched=True, selective_weight_decay=selective)
            names = optimizer.state_dict()["parameter_names"]
            self.assertEqual(names["muon"], reference.state_dict()["parameter_names"]["muon"])
            self.assertEqual([name for name in names["adamw"] if "relative_position" in name], tables)
            self.assertEqual(len(names["muon"]) + len(names["adamw"]), len(tuple(model.parameters())))
            decay = {
                id(parameter): group["weight_decay"]
                for group in optimizer._adamw.param_groups for parameter in group["params"]
            }
            for table in model.relative_position_parameters():
                self.assertEqual(decay[id(table)], 0.0 if selective else 0.01)
                self.assertFalse(any(table is parameter for parameter in optimizer._muon_parameters))
            for parameter in model.parameters():
                parameter.grad = torch.ones_like(parameter)
            for layer, name in enumerate(tables):
                model.get_parameter(name).grad.fill_(layer + 2)
            optimizer.step()
            saved = deepcopy(optimizer.state_dict())
            self.assertEqual(len(saved["adamw"]["state"]), len(names["adamw"]))
            for index, state in saved["adamw"]["state"].items():
                name = saved["parameter_names"]["adamw"][index]
                parameter = model.get_parameter(name)
                with self.subTest(selective=selective, parameter=name):
                    self.assertEqual(state["exp_avg"].shape, parameter.shape)
                    torch.testing.assert_close(
                        state["exp_avg"], optimizer._adamw.state[parameter]["exp_avg"], rtol=0, atol=0,
                    )
            optimizer.load_state_dict(saved)

    def test_warmup_can_precede_step_decay(self) -> None:
        config = replace(self.config, max_steps=4, warmup_steps=2, learning_rate_steps=((2, 0.00025),), log_every=1)
        self.run_training("warmup-then-step", config)
        rows = [json.loads(line) for line in (self.root / "warmup-then-step" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual([row["learning_rate"] for row in rows], [0.0005, 0.001, 0.00025, 0.00025])

    def test_direct_hcpe3_trains_one_pass_and_resumes_at_accepted_row(self) -> None:
        train_info = deepcopy(dataset_info(self.train))
        train_info["manifest"]["source_records"] = None
        with (
            mock.patch("rshogi_dl.trainer.is_hcpe3_manifest", return_value=True),
            mock.patch("rshogi_dl.trainer.hcpe3_dataset_info", return_value=train_info),
            mock.patch(
                "rshogi_dl.trainer.iter_hcpe3_batches",
                side_effect=lambda path, batch_size, *, start_row, expected_fingerprint, state, marks: iter_batches(
                    path, batch_size, start_record=start_row,
                ),
            ) as stream,
        ):
            config = replace(self.config, log_every=100)
            full = self.run_training("direct-full", config)
            first = self.run_training("direct-first", replace(config, max_steps=1))
            resumed = self.run_training(
                "direct-resumed", config, resume=self.root / "direct-first" / "resume-final.pt",
            )
            completed = self.run_training(
                "direct-completed", config, resume=self.root / "direct-resumed" / "resume-final.pt",
            )
        self.assertEqual([call.kwargs["start_row"] for call in stream.call_args_list], [0, 0, 3, 5])
        self.assertTrue(all(call.kwargs["state"] is call.kwargs["marks"] is None for call in stream.call_args_list))
        self.assertEqual(first["progress"]["epoch"], 0)
        self.assertEqual(first["progress"]["sample_cursor"], 3)
        self.assertEqual(full["progress"], {
            "step": 2, "optimizer_updates": 2, "policy_optimizer_updates": 2,
            "epoch": 1, "sample_cursor": 5, "samples_seen": 5,
        })
        self.assertEqual(full["progress"], resumed["progress"])
        self.assertEqual(completed["segment_samples"], 0)
        self.assertEqual(resumed["segment_samples"], 2)
        metrics = json.loads((self.root / "direct-resumed" / "metrics.jsonl").read_text())
        self.assertEqual(metrics["samples_seen"], 5)
        uninterrupted, restarted = (
            load_resume(self.root / name / "resume-final.pt") for name in ("direct-full", "direct-resumed")
        )
        for field in ("model_state", "optimizer_state", "scaler_state", "progress", "rng"):
            self.assert_nested_equal(uninterrupted[field], restarted[field])

    def test_compressed_input_resume_matches_npy_training(self) -> None:
        train = self.root / "compressed-train"
        validation = self.root / "compressed-validation"
        compress_dataset(self.train, train)
        compress_dataset(self.validation, validation)
        self.run_training("npy-full")
        run_training(train, validation, self.root / "compressed-full", TEST_CONFIG, self.config)
        first = self.root / "compressed-first"
        run_training(train, validation, first, TEST_CONFIG, replace(self.config, max_steps=3))
        checkpoint = first / "resume-final.pt"
        run_training(train, validation, self.root / "compressed-resumed", TEST_CONFIG, self.config,
                     resume=checkpoint)
        npy = load_resume(self.root / "npy-full" / "resume-final.pt")
        for name in ("compressed-full", "compressed-resumed"):
            result = load_resume(self.root / name / "resume-final.pt")
            for field in ("model_state", "optimizer_state", "scaler_state", "progress", "rng"):
                self.assert_nested_equal(npy[field], result[field])
        with self.assertRaises(ResumeError):
            self.run_training("switch-format", resume=checkpoint)
        with self.assertRaisesRegex(TrainingError, "distinct datasets"):
            run_training(self.train, train, self.root / "duplicate", TEST_CONFIG, self.config)

    def test_nested_packed_sdpa_resume_requires_matching_projections(self) -> None:
        model = replace(
            TEST_CONFIG, packed_qkv=True, nested_blocks=2, smolgen=True, gated_attention=True,
            ffn_activation="swiglu", norm="rmsnorm", linear_bias=False,
        )
        config = replace(self.config, attention_backend="sdpa", max_steps=3, checkpoint_every=2)
        self.run_training("nested", config, model_config=model)
        checkpoint = self.root / "nested" / "resume-0000000002.pt"
        self.run_training("resumed", config, model_config=model, resume=checkpoint)
        full, resumed = (load_resume(self.root / name / "resume-final.pt") for name in ("nested", "resumed"))
        for field in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(full[field], resumed[field])
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training("split", config, model_config=replace(model, packed_qkv=False), resume=checkpoint)

    def test_packed_projection_resume_and_export(self) -> None:
        packed = replace(TEST_CONFIG, packed_qkv=True)
        first, resumed, full = (self.root / name for name in ("packed-first", "packed-resumed", "packed-full"))
        run_training(self.train, self.validation, first, packed, replace(self.config, max_steps=3))
        run_training(self.train, self.validation, full, packed, self.config)
        checkpoint = first / "resume-final.pt"
        run_training(self.train, self.validation, resumed, packed, self.config, resume=checkpoint)
        with self.assertRaises(ResumeError):
            run_training(self.train, self.validation, self.root / "different-layout", TEST_CONFIG, self.config,
                         resume=checkpoint)
        uninterrupted, restarted = (load_resume(path / "resume-final.pt") for path in (full, resumed))
        for key in ("model_state", "optimizer_state", "progress"):
            self.assert_nested_equal(uninterrupted[key], restarted[key])
        model = load_checkpoint(resumed / "checkpoint.pt").model
        self.assertEqual(model.config, packed)
        self.assertTrue(export_onnx(model, self.root / "packed.onnx").is_file())

    def test_cursor_seeks_without_opening_earlier_shards(self) -> None:
        expected = list(iter_batches(self.train, 1))[3:]
        (self.train / "shard-00000000" / "tokens.npy").unlink()
        actual = list(iter_batches(self.train, 1, start_record=3))
        self.assertEqual(len(expected), len(actual))
        for left, right in zip(expected, actual, strict=True):
            self.assertTrue(torch.equal(left.tokens, right.tokens))
        self.assertEqual(list(iter_batches(self.train, 1, start_record=5)), [])
        for cursor in (-1, 6, True):
            with self.assertRaises(DatasetError):
                next(iter_batches(self.train, 1, start_record=cursor))

    def test_manifest_fingerprint_is_constant_work(self) -> None:
        info = dataset_info(self.train)
        (self.train / "shard-00000000" / "metadata.json").unlink()
        self.assertEqual(dataset_info(self.train), info)

    def test_unknown_provenance_and_same_validation_need_explicit_permission(self) -> None:
        with self.assertRaises(TrainingError):
            self.run_training("unapproved", replace(self.config, validation_only=False))
        self.assertFalse((self.root / "unapproved").exists())
        with self.assertRaisesRegex(TrainingError, "distinct"):
            run_training(self.train, self.train, self.root / "same", TEST_CONFIG, self.config)

    def test_config_and_dataset_mismatch_fail_before_optimizer_update(self) -> None:
        self.run_training("first", replace(self.config, max_steps=2))
        checkpoint = self.root / "first" / "resume-final.pt"
        with mock.patch.object(torch.optim.AdamW, "step", side_effect=AssertionError("must not update")):
            with self.assertRaisesRegex(ResumeError, "configuration"):
                self.run_training("wrong-config", replace(self.config, learning_rate=0.02), resume=checkpoint)
            new_train = self.make_dataset("changed", synthetic_records(seed=9, count=5))
            with self.assertRaisesRegex(ResumeError, "dataset"):
                run_training(new_train, self.validation, self.root / "wrong-data", TEST_CONFIG, self.config, resume=checkpoint)
        self.assertFalse((self.root / "wrong-config").exists())
        self.assertFalse((self.root / "wrong-data").exists())

    def test_torn_checkpoint_and_invalid_progress_scheduler_scaler_are_rejected(self) -> None:
        self.run_training("first", replace(self.config, max_steps=2))
        source = self.root / "first" / "resume-final.pt"
        torn = self.root / "torn.pt"
        torn.write_bytes(source.read_bytes()[:300])
        with self.assertRaises(ResumeError):
            self.run_training("torn-run", resume=torn)
        for key, value in (
            ("scheduler_state", {}), ("scaler_state", {"bad": 1}),
            ("progress", {"step": 2, "epoch": 3, "sample_cursor": 1, "samples_seen": 16, "optimizer_updates": 2}),
        ):
            payload = load_resume(source)
            payload[key] = value
            path = self.root / f"bad-{key}.pt"
            torch.save(payload, path)
            with self.subTest(key=key), self.assertRaises(ResumeError):
                self.run_training(f"run-{key}", resume=path)
            self.assertFalse((self.root / f"run-{key}").exists())

    def test_optimizer_hyperparameter_tampering_is_rejected(self) -> None:
        self.run_training("first", replace(self.config, max_steps=2))
        payload = load_resume(self.root / "first" / "resume-final.pt")
        payload["optimizer_state"]["param_groups"][0]["lr"] = 0.75
        path = self.root / "wrong-optimizer.pt"
        torch.save(payload, path)
        with mock.patch.object(torch.optim.AdamW, "step", side_effect=AssertionError("must not update")):
            with self.assertRaisesRegex(ResumeError, "parameter groups"):
                self.run_training("wrong-optimizer", resume=path)
        self.assertFalse((self.root / "wrong-optimizer").exists())

    def test_missing_backbone_and_inconsistent_parameter_updates_are_rejected(self) -> None:
        self.run_training("first", replace(self.config, max_steps=2))
        source = self.root / "first" / "resume-final.pt"
        parameter_names = [name for name, _ in SquareTransformer(TEST_CONFIG).named_parameters()]
        for damage in (
            "missing-backbone", "backbone-step", "negative-second-moment",
            "missing-policy-weight", "missing-policy-both", "policy-bias-step",
        ):
            payload = load_resume(source)
            optimizer = payload["optimizer_state"]
            ids = dict(zip(parameter_names, optimizer["param_groups"][0]["params"], strict=True))
            state = optimizer["state"]
            backbone = ids["position_embedding"]
            policy_weight = ids["policy_head.weight"]
            policy_bias = ids["policy_head.bias"]
            if damage == "missing-backbone":
                del state[backbone]
            elif damage == "backbone-step":
                state[backbone]["step"].fill_(1)
            elif damage == "negative-second-moment":
                state[backbone]["exp_avg_sq"].flatten()[0] = -1
            elif damage == "missing-policy-weight":
                del state[policy_weight]
            elif damage == "missing-policy-both":
                del state[policy_weight]
                del state[policy_bias]
            else:
                state[policy_bias]["step"].fill_(1)
            path = self.root / f"{damage}.pt"
            torch.save(payload, path)
            with mock.patch.object(torch.optim.AdamW, "step", side_effect=AssertionError("must not update")):
                with self.subTest(damage=damage), self.assertRaises(ResumeError):
                    self.run_training(f"run-{damage}", resume=path)
            self.assertFalse((self.root / f"run-{damage}").exists())

    def test_soft_policy_metrics_resume_and_export(self) -> None:
        records = synthetic_records(seed=21, count=3)
        records[0]["policy"] = None
        records[1]["policy"] = [[records[1]["legal_labels"][0], 1]]
        self.train = self.make_dataset("mixed-soft-policy", records)
        model_config = replace(TEST_CONFIG, soft_policy_head=True)
        config = replace(self.config, batch_size=1, max_steps=3, weight_decay=0.1, log_every=1)
        full = self.run_training("soft", config, model_config=model_config, extra_metrics=True)
        first = self.run_training("partial", replace(config, max_steps=1), model_config=model_config)
        self.assertNotIn("soft_policy_ce", first["validation"])
        event = json.loads((self.root / "partial" / "metrics.jsonl").read_text())
        self.assertNotIn("soft_policy_loss", event)
        self.run_training("continued", config, model_config=model_config,
                          resume=self.root / "partial" / "resume-final.pt")
        final = load_resume(self.root / "soft" / "resume-final.pt")
        resumed = load_resume(self.root / "continued" / "resume-final.pt")
        for key in ("model_state", "optimizer_state", "progress"):
            self.assert_nested_equal(final[key], resumed[key])
        events = [json.loads(line) for line in (self.root / "soft" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual(events[0]["soft_policy_loss"], 0)
        self.assertGreater(events[1]["soft_policy_loss"], 0)
        for row in events:
            self.assertAlmostEqual(row["loss"], row["policy_loss"] + row["value_loss"] + 8 * row["soft_policy_loss"], places=5)
        self.assertGreater(full["validation"]["soft_policy_ce"], 0)
        trained = load_checkpoint(self.root / "soft" / "checkpoint.pt").model
        initial = load_checkpoint(self.root / "partial" / "checkpoint.pt").model
        self.assertFalse(torch.equal(trained.soft_policy_head.weight, initial.soft_policy_head.weight))
        deployed = SquareTransformer(TEST_CONFIG)
        deployed.load_state_dict({name: trained.state_dict()[name] for name in deployed.state_dict()})
        path = export_onnx(trained, self.root / "soft.onnx")
        exported = onnx.load(str(path))
        reference = onnx.load_from_string(onnx_bytes(deployed))
        self.assertEqual(exported.graph.output, reference.graph.output)
        self.assertEqual(exported.metadata_props, reference.metadata_props)
        self.assertEqual([n.op_type for n in exported.graph.node], [n.op_type for n in reference.graph.node])
        self.assertFalse(any("soft_policy_head" in p.name for p in exported.graph.initializer))
        tokens = np.array([r["tokens"] for r in synthetic_records(seed=8, count=4)], dtype=np.int64)
        check_parity(deployed, open_session(path, "cpu"), tokens, "cpu")

    def test_auxiliary_heads_train_log_resume_and_export_main_outputs(self) -> None:
        def with_games(records, seed):
            rng = random.Random(seed)
            for index, record in enumerate(records):
                moves = 0 if index % 3 == 2 else rng.randint(1, 120)
                record.update(
                    opponent_label=rng.randrange(POLICY_SIZE) if moves > 1 else None,
                    moves_left=moves, end_flags=rng.choice((0, 4, 8)) if moves else 0,
                )
            return records

        self.train = self.make_dataset("auxiliary-train", with_games(synthetic_records(seed=31, count=6), 1))
        self.validation = self.make_dataset("auxiliary-validation", with_games(synthetic_records(seed=32, count=4), 2))
        model_config = replace(TEST_CONFIG, opponent_policy_head=True, moves_left_head=True, game_end_head=True)
        config = replace(self.config, batch_size=3, max_steps=4, log_every=1, moves_left_loss_weight=0.3)
        full = self.run_training("auxiliary", config, model_config=model_config)
        events = [json.loads(line) for line in (self.root / "auxiliary" / "metrics.jsonl").read_text().splitlines()]
        for row in events:
            self.assertGreater(row["opponent_policy_loss"], 0)
            self.assertGreater(row["moves_left_loss"], 0)
            self.assertGreater(row["game_end_loss"], 0)
            self.assertAlmostEqual(row["loss"], row["policy_loss"] + row["value_loss"] + 0.15 * row["opponent_policy_loss"]
                                   + 0.3 * row["moves_left_loss"] + 0.1 * row["game_end_loss"], places=5)
        for key in ("opponent_policy_ce", "moves_left_mae", "game_end_bce"):
            self.assertGreater(full["validation"][key], 0)

        self.run_training("auxiliary-partial", replace(config, max_steps=2), model_config=model_config)
        self.run_training("auxiliary-resumed", config, model_config=model_config,
                          resume=self.root / "auxiliary-partial" / "resume-final.pt")
        final = load_resume(self.root / "auxiliary" / "resume-final.pt")
        resumed = load_resume(self.root / "auxiliary-resumed" / "resume-final.pt")
        for key in ("model_state", "optimizer_state", "progress"):
            self.assert_nested_equal(final[key], resumed[key])

        trained = load_checkpoint(self.root / "auxiliary" / "checkpoint.pt").model
        deployed = SquareTransformer(TEST_CONFIG)
        deployed.load_state_dict({name: trained.state_dict()[name] for name in deployed.state_dict()})
        path = export_onnx(trained, self.root / "auxiliary.onnx")
        exported = onnx.load(str(path))
        reference = onnx.load_from_string(onnx_bytes(deployed))
        self.assertEqual(exported.graph.output, reference.graph.output)
        self.assertEqual(exported.metadata_props, reference.metadata_props)
        self.assertEqual([n.op_type for n in exported.graph.node], [n.op_type for n in reference.graph.node])
        self.assertFalse(any(name in p.name for p in exported.graph.initializer
                             for name in ("opponent_policy_head", "moves_left_head", "game_end_head")))
        tokens = np.array([r["tokens"] for r in synthetic_records(seed=8, count=4)], dtype=np.int64)
        check_parity(deployed, open_session(path, "cpu"), tokens, "cpu")

    def test_accumulation_weights_auxiliary_losses_by_rows_with_targets(self) -> None:
        records = synthetic_records(seed=46, count=4)
        for index, record in enumerate(records):
            has_targets = index < 3
            record.update(
                opponent_label=100 + index if has_targets else None, moves_left=10 * (index + 1) if has_targets else 0,
                end_flags=4 * (index % 2) if has_targets else 0,
            )
        self.train = self.make_dataset("auxiliary-micros", records)
        model_config = replace(TEST_CONFIG, opponent_policy_head=True, moves_left_head=True, game_end_head=True)
        config = replace(self.config, max_steps=1, batch_size=4, log_every=1)

        def run(steps):
            gradients = []

            def capture_gradients(optimizer, args, kwargs):
                gradients.extend(
                    parameter.grad.detach().clone() if parameter.grad is not None else None
                    for group in optimizer.param_groups for parameter in group["params"]
                )

            name = f"auxiliary-micros-{steps}"
            with register_optimizer_step_pre_hook(capture_gradients):
                self.run_training(name, replace(config, gradient_accumulation_steps=steps), model_config=model_config)
            return gradients, json.loads((self.root / name / "metrics.jsonl").read_text())

        expected_gradients, expected_event = run(1)
        gradients, event = run(2)
        for key in ("loss", "opponent_policy_loss", "moves_left_loss", "game_end_loss"):
            self.assertAlmostEqual(event[key], expected_event[key], delta=2e-6)
        torch.testing.assert_close(gradients, expected_gradients, rtol=2e-5, atol=2e-7)

    def test_auxiliary_heads_require_targets_and_weights_require_heads(self) -> None:
        with self.assertRaisesRegex(TrainingError, "game_end_loss_weight requires game_end_head"):
            self.run_training("weight-only", replace(self.config, game_end_loss_weight=0.2))
        with self.assertRaisesRegex(TrainingError, "moves_left_head require training data with auxiliary targets"):
            self.run_training("no-targets", model_config=replace(TEST_CONFIG, moves_left_head=True))
        self.assertFalse((self.root / "no-targets").exists())

    def test_validation_soft_policy_counts_only_target_rows(self) -> None:
        records = synthetic_records(seed=5, count=3)
        records[0].update(legal_labels=[1, 2], policy=[[1, 1]])
        records[1].update(legal_labels=[], policy=None)
        records[2].update(legal_labels=[1, 2, 3, 4], policy=[[2, 1]])
        path = self.make_dataset("soft-validation", records)
        model = SquareTransformer(replace(TEST_CONFIG, soft_policy_head=True))
        with torch.no_grad():
            model.soft_policy_head.weight.zero_()
            model.soft_policy_head.bias.zero_()
        config = replace(self.config, batch_size=2)
        result = evaluate(model, path, config, torch.device("cpu"), extra_metrics=True)
        self.assertAlmostEqual(result["soft_policy_ce"], (math.log(2) + math.log(4)) / 2, places=6)
        path = self.make_dataset("null-validation", [records[1]])
        result = evaluate(model, path, config, torch.device("cpu"), extra_metrics=True)
        self.assertIsNone(result["soft_policy_ce"])

    def test_soft_policy_rejects_block_compilation_and_fused_forward(self) -> None:
        model = replace(TEST_CONFIG, soft_policy_head=True)
        graph = replace(self.config, execution="cuda-graph", device="cuda", precision="bf16",
                        fused_optimizer=True, attention_backend="sdpa")
        fused = replace(graph, execution="cuda-graph-fused-norm")
        packed = replace(graph, fuse_packed_attention=True)
        backward = replace(packed, fuse_packed_attention_backward=True)
        tiled = replace(backward, tile_packed_attention_backward=True)
        norm = replace(fused, fuse_norm_cast=True)
        ffn = replace(norm, compile_ffn=True, fuse_ffn_expand_bias_gradient=True)
        for config in (
            replace(graph, compile_attention=True), replace(graph, compile_ffn=True),
            packed, backward, tiled, replace(tiled, tile_packed_attention_short_key_first=True),
            replace(packed, tile_packed_attention_forward=True), self.packed_qkv_bias_config(),
            fused, norm, replace(fused, fuse_ffn_residual_norm=True),
            replace(fused, fuse_ffn_residual_norm=True, fuse_ffn_residual_norm_backward=True),
            replace(norm, fuse_attention_residual_norm=True), replace(norm, fuse_final_residual_norm=True),
            ffn, replace(ffn, lookup_ffn_gelu_derivative=True),
        ):
            with self.subTest(config=config), self.assertRaisesRegex(
                TrainingError, "soft_policy_head.*block compilation or fused forward.*eager, compile, or plain cuda-graph",
            ):
                self.run_training("unsupported-soft", config, model_config=model)

    def test_compile_clears_both_policy_heads_without_targets(self) -> None:
        records = synthetic_records(seed=21, count=2)
        records[0]["policy"] = [[records[0]["legal_labels"][0], 1]]
        records[1]["policy"] = None
        self.train = self.make_dataset("alternating-soft", records)
        compile_forward = torch.compile
        observed = []

        def check_gradients(model, present):
            clear_unused_policy_head_gradients(model, present)
            for head in (model.policy_head, model.soft_policy_head):
                for parameter in head.parameters():
                    self.assertEqual(parameter.grad is None, not present)
            observed.append(present)

        with (
            mock.patch("torch.compile", side_effect=lambda fn, **_: compile_forward(fn, backend="aot_eager")),
            mock.patch("rshogi_dl.trainer.clear_unused_policy_head_gradients", side_effect=check_gradients),
        ):
            config = replace(self.config, execution="compile", max_steps=2, batch_size=1, checkpoint_every=1)
            model = replace(TEST_CONFIG, soft_policy_head=True)
            self.run_training("compile-soft", config, model_config=model)
            self.run_training("compile-resumed", config, model_config=model,
                              resume=self.root / "compile-soft" / "resume-0000000001.pt")
        self.assertEqual(observed, [True, False, False])
        full = load_resume(self.root / "compile-soft" / "resume-final.pt")
        resumed = load_resume(self.root / "compile-resumed" / "resume-final.pt")
        for key in ("model_state", "optimizer_state", "progress"):
            self.assert_nested_equal(full[key], resumed[key])

    def test_policy_head_can_have_fewer_updates_and_resume_before_its_first_update(self) -> None:
        records = synthetic_records(seed=21, count=4)
        records[0]["policy"] = None
        records[2]["policy"] = None
        records[3]["policy"] = [[records[3]["legal_labels"][0], 1]]
        self.train = self.make_dataset("partly-null-policy", records)
        config = replace(self.config, batch_size=1, max_steps=4)
        report = self.run_training("policy-full", config)
        self.assertEqual(report["progress"]["optimizer_updates"], 4)
        self.assertEqual(report["progress"]["policy_optimizer_updates"], 2)
        first = self.run_training("policy-first", replace(config, max_steps=1))
        self.assertEqual(first["progress"]["policy_optimizer_updates"], 0)
        self.run_training("policy-resumed", config, resume=self.root / "policy-first" / "resume-final.pt")
        full = load_resume(self.root / "policy-full" / "resume-final.pt")
        resumed = load_resume(self.root / "policy-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(full[field], resumed[field])

    def test_identical_array_content_with_different_split_metadata_is_rejected(self) -> None:
        duplicate = self.make_dataset("duplicate-validation", synthetic_records(seed=3, count=5))
        left, right = dataset_info(self.train), dataset_info(duplicate)
        self.assertNotEqual(left["fingerprint"], right["fingerprint"])
        self.assertEqual(left["manifest"]["dataset_content_sha256"], right["manifest"]["dataset_content_sha256"])
        with self.assertRaisesRegex(TrainingError, "distinct"):
            run_training(self.train, duplicate, self.root / "duplicate-run", TEST_CONFIG, self.config)
        self.assertFalse((self.root / "duplicate-run").exists())

    def test_actual_aot_trainer_preserves_null_head_state_and_resume_with_weight_decay(self) -> None:
        records = synthetic_records(seed=23, count=4)
        records[0]["policy"] = records[2]["policy"] = None
        records[1]["policy"] = [[records[1]["legal_labels"][0], 1]]
        records[3]["policy"] = [[records[3]["legal_labels"][0], 1]]
        self.train = self.make_dataset("aot-alternating-policy", records)
        config = replace(
            self.config, max_steps=4, batch_size=1, weight_decay=0.2,
            execution="compile", checkpoint_every=1,
        )
        original_compile = torch.compile
        def aot_compile(model, **options):
            self.assertEqual(options, {"backend": "inductor", "mode": "default"})
            return original_compile(model, backend="aot_eager")
        with mock.patch("rshogi_dl.trainer.torch.compile", side_effect=aot_compile):
            full_report = self.run_training("aot-full", config)
            first_report = self.run_training("aot-first", replace(config, max_steps=3))
            resumed_report = self.run_training(
                "aot-resumed", config, resume=self.root / "aot-first" / "resume-final.pt",
            )
        self.assertEqual(full_report["progress"]["policy_optimizer_updates"], 2)
        self.assertEqual(first_report["progress"]["sample_cursor"], 3)
        self.assertEqual(first_report["progress"]["policy_optimizer_updates"], 1)
        self.assertEqual(resumed_report["progress"], full_report["progress"])
        full = load_resume(self.root / "aot-full" / "resume-final.pt")
        resumed = load_resume(self.root / "aot-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(full[field], resumed[field])
        before_null = load_resume(self.root / "aot-full" / "resume-0000000002.pt")
        after_null = load_resume(self.root / "aot-full" / "resume-0000000003.pt")
        self.assertEqual(before_null["progress"]["policy_optimizer_updates"], 1)
        self.assertEqual(after_null["progress"]["policy_optimizer_updates"], 1)
        self.assertEqual(after_null["progress"]["optimizer_updates"], 3)
        parameter_names = [name for name, _ in SquareTransformer(TEST_CONFIG).named_parameters()]
        parameter_ids = dict(zip(
            parameter_names, before_null["optimizer_state"]["param_groups"][0]["params"], strict=True,
        ))
        for name in ("policy_head.weight", "policy_head.bias"):
            self.assertTrue(torch.equal(before_null["model_state"][name], after_null["model_state"][name]))
            index = parameter_ids[name]
            self.assert_nested_equal(
                before_null["optimizer_state"]["state"][index],
                after_null["optimizer_state"]["state"][index],
            )
        self.run_training("aot-eager-reference", replace(config, execution="eager"))
        eager = load_resume(self.root / "aot-eager-reference" / "resume-final.pt")
        for name, expected in eager["model_state"].items():
            torch.testing.assert_close(full["model_state"][name], expected, rtol=1e-5, atol=1e-6)

    def test_final_checkpoint_survives_heldout_evaluation_failure(self) -> None:
        config = replace(self.config, max_steps=2)
        with mock.patch("rshogi_dl.trainer.evaluate", side_effect=TrainingError("validation failed")):
            with self.assertRaisesRegex(TrainingError, "validation failed"):
                self.run_training("evaluation-failed", config)
        path = self.root / "evaluation-failed"
        self.assertFalse((path / "report.json").exists())
        self.assertEqual(load_resume(path / "resume-final.pt")["progress"]["step"], 2)
        self.assertEqual(load_checkpoint(path / "checkpoint.pt").step, 2)
        report = self.run_training("evaluation-recovered", self.config, resume=path / "resume-final.pt")
        self.assertEqual(report["progress"]["step"], self.config.max_steps)

    def test_partial_amp_skip_accounting_and_resume_using_cpu_mock(self) -> None:
        original_step = torch.amp.GradScaler.step
        def skipping_step():
            calls = 0
            def step(scaler, optimizer, *args, **kwargs):
                nonlocal calls
                calls += 1
                if calls in (1, 3):
                    return None
                return original_step(scaler, optimizer, *args, **kwargs)
            return step
        config = replace(self.config, max_steps=6, log_every=1, checkpoint_every=2)
        with mock.patch.object(torch.amp.GradScaler, "step", autospec=True, side_effect=skipping_step()):
            full_report = self.run_training("skip-full", config)
        with mock.patch.object(torch.amp.GradScaler, "step", autospec=True, side_effect=skipping_step()):
            first = self.run_training("skip-first", replace(config, max_steps=4))
        self.assertEqual(first["amp_skipped_steps"], 2)
        self.assertEqual(first["progress"]["optimizer_updates"], 2)
        events = [json.loads(line) for line in (self.root / "skip-first" / "metrics.jsonl").read_text().splitlines()]
        self.assertEqual([event["amp_skipped_steps"] for event in events], [1, 1, 2, 2])
        resumed_report = self.run_training("skip-resumed", config, resume=self.root / "skip-first" / "resume-final.pt")
        self.assertEqual(full_report["amp_skipped_steps"], 2)
        self.assertEqual(resumed_report["amp_skipped_steps"], 2)
        full = load_resume(self.root / "skip-full" / "resume-final.pt")
        resumed = load_resume(self.root / "skip-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(full[field], resumed[field])

    def test_no_actual_optimizer_update_is_not_reported_as_training(self) -> None:
        with mock.patch.object(torch.optim.AdamW, "step", return_value=None):
            with self.assertRaisesRegex(TrainingError, "no optimizer update"):
                self.run_training("skipped", replace(self.config, max_steps=1))
        self.assertFalse((self.root / "skipped" / "checkpoint.pt").exists())

    def test_checkpoint_cadence_is_bounded_and_run_never_overwrites(self) -> None:
        self.run_training("cadence", replace(self.config, max_steps=4, checkpoint_every=1))
        files = sorted(path.name for path in (self.root / "cadence").glob("resume*.pt"))
        self.assertEqual(files, ["resume-0000000001.pt", "resume-0000000002.pt", "resume-0000000003.pt", "resume-final.pt"])
        with self.assertRaises(ArtifactPathError):
            self.run_training("cadence")
        with self.assertRaises(ValueError):
            replace(self.config, max_steps=100, checkpoint_every=1)
        for field, value in (("max_steps", 0), ("max_steps", True), ("batch_size", 0), ("learning_rate", float("nan")), ("device", "other"), ("precision", "fp16")):
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                replace(self.config, **{field: value})

    def test_checkpoint_retention_preserves_latest_and_pinned_steps_across_resume(self) -> None:
        config = replace(
            self.config, max_steps=11, checkpoint_every=1,
            checkpoint_keep_latest=3, checkpoint_pin_steps=(2, 9),
        )
        self.run_training("retained", config)
        run = self.root / "retained"
        self.assertEqual(
            sorted(path.name for path in run.glob("resume*.pt")),
            ["resume-0000000002.pt", "resume-0000000008.pt", "resume-0000000009.pt",
             "resume-0000000010.pt", "resume-final.pt"],
        )
        report = self.run_training(
            "retained-resumed",
            replace(config, checkpoint_every=2, checkpoint_keep_latest=1, checkpoint_pin_steps=(4,)),
            resume=run / "resume-0000000002.pt",
        )
        expected = load_resume(run / "resume-final.pt")
        resumed = load_resume(self.root / "retained-resumed" / "resume-final.pt")
        for field in ("model_state", "optimizer_state", "scaler_state", "scheduler_state", "progress", "rng"):
            self.assert_nested_equal(expected[field], resumed[field])
        self.assertEqual(report["trainer_config"]["checkpoint_pin_steps"], (4,))
        self.assertTrue((run / "resume-0000000002.pt").exists())

    def test_checkpoint_save_failure_preserves_previous_checkpoints(self) -> None:
        from rshogi_dl.trainer import atomic_save

        def save(path, payload):
            if path.name == "resume-0000000004.pt":
                raise OSError("checkpoint write failed")
            return atomic_save(path, payload)

        config = replace(self.config, checkpoint_every=1, checkpoint_keep_latest=2, checkpoint_pin_steps=(1,))
        with mock.patch("rshogi_dl.trainer.atomic_save", side_effect=save):
            with self.assertRaisesRegex(OSError, "checkpoint write failed"):
                self.run_training("retention-failure", config)
        self.assertEqual(
            sorted(path.name for path in (self.root / "retention-failure").glob("resume*.pt")),
            ["resume-0000000001.pt", "resume-0000000002.pt", "resume-0000000003.pt"],
        )

    def test_checkpoint_retention_rejects_invalid_settings(self) -> None:
        for options in (
            {"checkpoint_keep_latest": 1},
            {"checkpoint_every": 2, "checkpoint_keep_latest": 0},
            {"checkpoint_every": 2, "checkpoint_pin_steps": (2,)},
            {"checkpoint_every": 2, "checkpoint_keep_latest": 1, "checkpoint_pin_steps": (3,)},
            {"checkpoint_every": 2, "checkpoint_keep_latest": 1, "checkpoint_pin_steps": (8,)},
            {"checkpoint_every": 2, "checkpoint_keep_latest": 1, "checkpoint_pin_steps": (2, 2)},
        ):
            with self.subTest(options=options), self.assertRaises(ValueError):
                replace(self.config, **options)

    def test_missing_policy_keeps_head_grad_none_with_weight_decay(self) -> None:
        records = synthetic_records(seed=12, count=4)
        for record in records:
            record["policy"] = None
        self.train = self.make_dataset("null-policy", records)
        previous = torch.random.get_rng_state()
        try:
            torch.random.default_generator.manual_seed(self.config.seed)
            initial = SquareTransformer(TEST_CONFIG)
        finally:
            torch.random.set_rng_state(previous)
        self.run_training("null-run", replace(self.config, max_steps=2, weight_decay=0.2))
        checkpoint = load_checkpoint(self.root / "null-run" / "checkpoint.pt")
        self.assertTrue(torch.equal(initial.policy_head.weight, checkpoint.model.policy_head.weight))
        self.assertTrue(torch.equal(initial.policy_head.bias, checkpoint.model.policy_head.bias))
        self.assertFalse(torch.equal(initial.value_head[-1].weight, checkpoint.model.value_head[-1].weight))

    def test_heldout_counts_and_brier_match_manual_uniform_model(self) -> None:
        records = synthetic_records(seed=5, count=3)
        records[0].update(legal_labels=[1, 2], policy=[[1, 1]], value=0.0)
        records[1].update(legal_labels=[3, 4, 5], policy=None, value=0.5)
        records[2].update(legal_labels=[], policy=None, value=1.0)
        validation = self.make_dataset("manual-validation", records)
        model = SquareTransformer(TEST_CONFIG)
        with torch.no_grad():
            for parameter in model.parameters():
                parameter.zero_()
        result = evaluate(model, validation, replace(self.config, batch_size=2), torch.device("cpu"))
        self.assertEqual(result["rows"], 3)
        self.assertEqual(result["policy_rows"], 1)
        self.assertAlmostEqual(result["policy_ce"], math.log(2), places=6)
        self.assertAlmostEqual(result["value_bce"], math.log(2), places=6)
        self.assertAlmostEqual(result["value_brier"], 1 / 6, places=6)
        for record in records:
            record["policy"] = None
        validation = self.make_dataset("manual-null-validation", records)
        result = evaluate(model, validation, self.config, torch.device("cpu"), extra_metrics=True)
        self.assertIsNone(result["policy_ce"])
        self.assertEqual(result["policy_rows"], 0)
        for key in ("policy_accuracy", "legal_policy_accuracy", "policy_entropy", "policy_target_entropy", "policy_kl"):
            self.assertIsNone(result[key])

    def test_validation_accuracy_ties_and_soft_policy_entropy(self) -> None:
        records = synthetic_records(seed=5, count=4)
        records[0].update(legal_labels=[2, 0], policy=[[2, 1], [0, 1]], value=0.0)
        records[1].update(legal_labels=[9, 3], policy=[[3, 1]], value=0.5)
        records[2].update(legal_labels=[], policy=None, value=1.0)
        records[3].update(legal_labels=[1, 0], policy=[[1, 3], [0, 1]], value=0.25)
        path = self.make_dataset("tied-targets", records)
        model = SquareTransformer(TEST_CONFIG)
        with torch.no_grad():
            for parameter in model.parameters():
                parameter.zero_()
        result = evaluate(model, path, replace(self.config, batch_size=3), torch.device("cpu"), extra_metrics=True)
        self.assertEqual(result["policy_accuracy"], 1 / 3)
        self.assertEqual(result["legal_policy_accuracy"], 2 / 3)
        self.assertEqual(result["value_accuracy"], 0.5)
        soft_entropy = -0.75 * math.log(0.75) - 0.25 * math.log(0.25)
        target_entropy = (math.log(2) + soft_entropy) / 3
        self.assertAlmostEqual(result["policy_entropy"], math.log(2))
        self.assertAlmostEqual(result["policy_target_entropy"], target_entropy)
        self.assertAlmostEqual(result["policy_kl"], math.log(2) - target_entropy)
        self.assertAlmostEqual(result["value_entropy"], math.log(2))
        self.assertAlmostEqual(result["value_target_entropy"], (math.log(2) + soft_entropy) / 4)

    def test_validation_large_equal_logits_and_nonfinite_illegal_label(self) -> None:
        records = synthetic_records(seed=5, count=1)
        records[0].update(legal_labels=[0, 1], policy=[[0, 1], [1, 1]])
        path = self.make_dataset("equal-logits", records)
        model = SquareTransformer(TEST_CONFIG)
        policy = torch.full((1, 2187), 16777216.0)
        with mock.patch.object(model, "forward", return_value=(policy, torch.zeros(1, 1))):
            result = evaluate(model, path, self.config, torch.device("cpu"), extra_metrics=True)
            self.assertEqual(result["policy_ce"], 0)
            self.assertEqual(result["policy_kl"], 0)
            for invalid in (torch.inf, -torch.inf, torch.nan):
                policy[0, 2] = invalid
                with self.subTest(invalid=invalid), self.assertRaisesRegex(TrainingError, "non-finite.*policy"):
                    evaluate(model, path, self.config, torch.device("cpu"), extra_metrics=True)
                self.assertEqual(evaluate(model, path, self.config, torch.device("cpu"))["policy_ce"], 0)

    def test_default_metric_keys_and_resume_with_metrics_toggled(self) -> None:
        config = replace(self.config, max_steps=3, checkpoint_every=1)
        with (
            mock.patch("rshogi_dl.trainer.tensor_norm", side_effect=AssertionError),
            mock.patch("rshogi_dl.trainer._policy_scores", side_effect=AssertionError),
        ):
            self.run_training("default", config)
        output = self.root / "default"
        events = [json.loads(line) for line in (output / "metrics.jsonl").read_text().splitlines()]
        for event in events:
            self.assertEqual(set(event), {
                "step", "optimizer_updates", "policy_optimizer_updates", "epoch", "sample_cursor", "samples_seen",
                "amp_skipped_steps", "loss", "policy_loss", "value_loss", "seconds",
            })
        report = json.loads((output / "report.json").read_text())
        self.assertEqual(set(report), {
            "training_status", "dataset_validation_only", "cudagraphs_requested", "trainer_config", "model_config",
            "datasets", "progress", "amp_skipped_steps", "setup_seconds", "training_seconds", "segment_samples",
            "samples_per_second", "validation", "resume_checkpoint", "export_checkpoint",
        })
        self.assertEqual(set(report["validation"]), {
            "rows", "policy_rows", "policy_ce", "value_bce", "value_brier", "seconds",
        })
        self.run_training("enabled", replace(config, max_steps=2), extra_metrics=True,
                          resume=output / "resume-0000000001.pt")
        self.run_training("disabled", config, resume=self.root / "enabled/resume-final.pt")
        self.assert_nested_equal(load_resume(output / "resume-final.pt"), load_resume(self.root / "disabled/resume-final.pt"))

    def record_adamw_gradients(self, measured):
        step = torch.optim.AdamW.step

        def record(optimizer, *args, **kwargs):
            gradients = [p.grad.flatten().double() for group in optimizer.param_groups
                         for p in group["params"] if p.grad is not None]
            measured.append(torch.cat(gradients).norm().item())
            return step(optimizer, *args, **kwargs)

        return mock.patch.object(torch.optim.AdamW, "step", record)

    def test_unclipped_gradient_norm_before_optimizer_step(self) -> None:
        measured = []
        with self.record_adamw_gradients(measured):
            self.run_training("unclipped", replace(self.config, max_steps=3, log_every=1), extra_metrics=True)
        events = (self.root / "unclipped/metrics.jsonl").read_text().splitlines()
        for event, expected in zip(events, measured, strict=True):
            self.assertTrue(math.isclose(json.loads(event)["gradient_norm"], expected, rel_tol=1e-6))

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_unclipped_norm_after_policy_free_fallback(self) -> None:
        records = synthetic_records(seed=29, count=14)
        for index, record in enumerate(records):
            record["policy"] = None if index in (10, 11) else [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("mixed-policy", records)
        config = replace(self.config, max_steps=7, batch_size=2, log_every=1, device="cuda", precision="bf16",
                         fused_optimizer=True, execution="cuda-graph", attention_backend="sdpa")
        measured = []
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", 7), self.record_adamw_gradients(measured):
            self.run_training("reference", config)
        for name, enabled in (("plain", False), ("measured", True)):
            report = self.run_training(name, config, extra_metrics=enabled)
            self.assertEqual(report["cuda_graph_replayed_steps"], 2)
            saved = load_resume(self.root / name / "resume-final.pt")
            reference = load_resume(self.root / "reference/resume-final.pt")
            for field in ("model_state", "optimizer_state"):
                self.assert_nested_equal(saved[field], reference[field])
        plain = (self.root / "plain/metrics.jsonl").read_text().splitlines()
        logged = (self.root / "measured/metrics.jsonl").read_text().splitlines()
        for before, after, norm in zip(plain, logged, measured, strict=True):
            event, reference = json.loads(after), json.loads(before)
            self.assertTrue(math.isclose(event.pop("gradient_norm"), norm, rel_tol=1e-6))
            event.pop("weight_norm")
            event.pop("seconds")
            reference.pop("seconds")
            self.assertEqual(event, reference)

    def test_log_norms_match_preclip_gradient_and_saved_weights(self) -> None:
        config = replace(self.config, max_steps=3, checkpoint_every=2, clip_grad_norm=0.01)
        measured = []
        clip = torch.nn.utils.clip_grad_norm_

        def record_gradient(parameters, *args):
            measured.append(torch.cat([p.grad.flatten() for p in parameters if p.grad is not None]).norm().item())
            return clip(parameters, *args)

        with mock.patch.object(torch.nn.utils, "clip_grad_norm_", side_effect=record_gradient):
            self.run_training("norms", config, extra_metrics=True)
        events = [json.loads(line) for line in (self.root / "norms/metrics.jsonl").read_text().splitlines()]
        self.assertEqual([event["step"] for event in events], [2, 3])
        self.assertGreater(measured[1], config.clip_grad_norm)
        self.assertAlmostEqual(events[0]["gradient_norm"], measured[1], places=5)
        self.assertNotIn("gradient_norm", events[1])
        saved = load_resume(self.root / "norms/resume-0000000002.pt")["model_state"]
        model = SquareTransformer(TEST_CONFIG)
        model.load_state_dict(saved)
        expected = torch.cat([p.detach().flatten().double() for p in model.parameters()]).norm().item()
        self.assertTrue(math.isclose(events[0]["weight_norm"], expected, rel_tol=1e-6))

    def test_rng_round_trip_and_caller_rng_preserved(self) -> None:
        state = capture_rng(cuda=False)
        try:
            random.seed(25)
            np.random.seed(26)
            torch.random.default_generator.manual_seed(27)
            saved = capture_rng(cuda=False)
            expected = (random.random(), np.random.random(), torch.rand(4))
            restore_rng(saved, cuda=False)
            actual = (random.random(), np.random.random(), torch.rand(4))
            self.assertEqual(expected[:2], actual[:2])
            self.assertTrue(torch.equal(expected[2], actual[2]))
            before = capture_rng(cuda=False)
            self.run_training("rng-run", replace(self.config, max_steps=1))
            self.assert_nested_equal(before, capture_rng(cuda=False))
        finally:
            restore_rng(state, cuda=False)

    def test_cuda_never_falls_back_to_cpu(self) -> None:
        with mock.patch.object(torch.cuda, "is_available", return_value=False):
            with self.assertRaisesRegex(TrainingError, "no CPU fallback"):
                self.run_training("cuda", replace(self.config, device="cuda"))
        self.assertFalse((self.root / "cuda").exists())

    def test_cuda_graph_replay_warning(self) -> None:
        self.assertIsNone(_graph_replay_warning(126, 256))
        for replays in (125, 0):
            self.assertIn(f"{replays} of the first 256 updates", _graph_replay_warning(replays, 256))

    def test_cuda_graph_requires_cuda_bf16_fused_eager(self) -> None:
        for execution in ("cuda-graph", "cuda-graph-fused-norm"):
            options = {"device": "cuda", "precision": "bf16", "fused_optimizer": True, "execution": execution}
            replace(self.config, **options)
            for invalid in ({"device": "cpu", "precision": "fp32", "fused_optimizer": False},
                            {"precision": "fp16"}, {"fused_optimizer": False},
                            {"compile_mode": "reduce-overhead"}):
                with self.subTest(execution=execution, invalid=invalid), self.assertRaises(ValueError):
                    replace(self.config, **(options | invalid))

    def test_encoder_shape_tuned_forward(self) -> None:
        tokens = next(iter_batches(self.train, 2)).tokens
        config = replace(TEST_CONFIG, layers=5, ffn_only_layers=(0, 2, 3), hand_token_pool=True, packed_qkv=True)
        model = SquareTransformer(config, attention_backend="sdpa")
        with torch.no_grad():
            for i, block in enumerate(model.blocks):
                block.ffn_norm.bias.fill_(0.1 * (i + 1))

        def normalize(x, update, weight, bias, eps, **kwargs):
            x = x + update
            y = torch.nn.functional.layer_norm(x, weight.shape, weight, bias, eps)
            return (x, y) if kwargs.get("return_residual", True) else y.bfloat16()

        module = mock.Mock(ffn_residual_norm=normalize)
        with mock.patch("torch.compile", side_effect=lambda fn, **kwargs: fn), torch.autocast("cpu", dtype=torch.bfloat16):
            expected = model(tokens)
            final_bf16 = model._readout(model._encode(tokens).bfloat16())
            plain = tuned_training_forward(model, 2, fused_norm=False, compile_ffn=True, compile_attention=True)
            torch.testing.assert_close(plain(tokens), expected, rtol=0, atol=0)
            for fuse in (False, True):
                for cast in (False, True):
                    dtypes = []

                    def run_ffn(layer, x):
                        dtypes.append(x.dtype)
                        return layer(x)

                    for final in ((False, True) if cast else (False,)):
                        dtypes.clear()
                        with mock.patch.dict("sys.modules", {"rshogi_dl._ffn_residual_norm": module}):
                            forward = compiled_residual_forward(
                                model, run_ffn=run_ffn, cast_output=cast, fuse_ffn_residual_norm=fuse,
                                fuse_attention_residual_norm=cast, fuse_final_residual_norm=final,
                            )
                        torch.testing.assert_close(forward(tokens), final_bf16 if final else expected, rtol=0, atol=0)
                        self.assertEqual(dtypes, [torch.bfloat16 if cast else torch.float32] * config.layers)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_encoder_shape_fused_loss_and_gradients(self) -> None:
        batch = _transfer(next(iter_batches(self.train, 3)), torch.device("cuda"))
        for indices, pool in (((0, 2, 3), False), ((), True), ((0, 2, 3), True)):
            with self.subTest(indices=indices, pool=pool):
                torch.manual_seed(13)
                config = replace(TEST_CONFIG, layers=4, width=128, ffn_width=512, packed_qkv=True,
                                 ffn_only_layers=indices, hand_token_pool=pool)
                model = SquareTransformer(config, attention_backend="sdpa").cuda()

                def loss_and_gradients(forward):
                    with torch.autocast("cuda", dtype=torch.bfloat16):
                        loss = policy_value_loss(*forward(batch.tokens), batch).total
                    grads = torch.autograd.grad(loss, tuple(model.parameters()))
                    return loss.detach(), torch.cat([g.flatten() for g in grads])

                expected, reference = loss_and_gradients(model)
                for backward in (False, True):
                    fused = tuned_training_forward(
                        model, 3, fused_norm=True, cast_norm=True, fuse_ffn_residual_norm=True,
                        fuse_ffn_residual_norm_backward=backward, fuse_attention_residual_norm=True,
                        fuse_final_residual_norm=True, fuse_packed_attention=not pool,
                        fuse_packed_attention_backward=not pool, tile_packed_attention_backward=not pool,
                        tile_packed_attention_forward=not pool,
                    )
                    actual, grads = loss_and_gradients(fused)
                    torch.testing.assert_close(actual, expected, rtol=1e-3, atol=1e-4)
                    self.assertLess(float((grads - reference).norm() / reference.norm()), 0.02)

    def test_residual_norm_forward_matches_native_without_compiler(self) -> None:
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        tokens = next(iter_batches(self.train, 2)).tokens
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

    def test_tuned_blocks_route_full_batches_only(self) -> None:
        for option in ("compile_ffn", "compile_attention"):
            with self.subTest(option=option), self.assertRaisesRegex(ValueError, "whole-step CUDA Graph"):
                replace(self.config, **{option: True})
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        tokens = next(iter_batches(self.train, 2)).tokens
        for fused_norm in (False, True):
            for compile_ffn, compile_attention in ((True, False), (False, True), (True, True)):
                compiled_batches = {FeedForward.forward: [], SelfAttention.forward: []}

                def compile_mock(fn, **kwargs):
                    if fn not in compiled_batches:
                        return fn
                    self.assertEqual(kwargs["mode"], "max-autotune-no-cudagraphs")

                    def run(layer, inputs):
                        compiled_batches[fn].append(inputs.shape[0])
                        return fn(layer, inputs)

                    return run

                with (
                    self.subTest(fused_norm=fused_norm, ffn=compile_ffn, attention=compile_attention),
                    mock.patch("torch.compile", side_effect=compile_mock),
                ):
                    forward = tuned_training_forward(
                        model, 2, fused_norm=fused_norm, compile_ffn=compile_ffn, compile_attention=compile_attention,
                    )
                    for batch in (tokens, tokens[:1], tokens):
                        for expected, actual in zip(model(batch), forward(batch), strict=True):
                            torch.testing.assert_close(actual, expected, rtol=0, atol=0)
                    expected_batches = [2] * (2 * len(model.blocks))
                    self.assertEqual(compiled_batches[FeedForward.forward], expected_batches if compile_ffn else [])
                    self.assertEqual(compiled_batches[SelfAttention.forward], expected_batches if compile_attention else [])

    def test_fused_norm_cast_moves_the_bf16_conversion(self) -> None:
        with self.assertRaisesRegex(ValueError, "cuda-graph-fused-norm"):
            replace(self.config, fuse_norm_cast=True)
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        tokens = next(iter_batches(self.train, 2)).tokens
        inputs = []

        def run_ffn(layer, value):
            inputs.append(value.dtype)
            return layer(value)

        with mock.patch("torch.compile", side_effect=lambda operation, **kwargs: operation):
            native = compiled_residual_forward(model)
            cast = compiled_residual_forward(model, run_ffn=run_ffn, cast_output=True)
            with torch.autocast("cpu", dtype=torch.bfloat16):
                for expected, actual in zip(native(tokens), cast(tokens), strict=True):
                    torch.testing.assert_close(actual, expected, rtol=0, atol=0)
        self.assertEqual(inputs, [torch.bfloat16] * len(model.blocks))

    def test_ffn_residual_fusion_requires_supported_width_and_packed_qkv(self) -> None:
        with self.assertRaisesRegex(ValueError, "cuda-graph-fused-norm"):
            replace(self.config, fuse_ffn_residual_norm=True)
        with self.assertRaisesRegex(ValueError, "backward requires fuse_ffn_residual_norm"):
            replace(self.config, fuse_ffn_residual_norm_backward=True)
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph-fused-norm", fuse_ffn_residual_norm=True,
        )
        with self.assertRaisesRegex(TrainingError, "fuse_ffn_residual_norm requires width"):
            self.run_training("wrong-model-width", config, model_config=replace(TEST_CONFIG, packed_qkv=True))
        with self.assertRaisesRegex(TrainingError, "packed QKV"):
            self.run_training("unpacked-qkv", config, model_config=replace(TEST_CONFIG, width=128))

    def test_wide_residual_norm_passes_width_validation(self) -> None:
        for width in (320, 384, 512):
            model = replace(TEST_CONFIG, width=width, heads=width // 32, packed_qkv=True)
            for option in ("fuse_ffn_residual_norm", "fuse_attention_residual_norm", "fuse_final_residual_norm"):
                with self.subTest(width=width, option=option), mock.patch.object(torch.version, "cuda", None):
                    config = replace(
                        self.config, device="cuda", precision="bf16", fused_optimizer=True,
                        execution="cuda-graph-fused-norm", fuse_norm_cast=True, **{option: True},
                    )
                    with self.assertRaisesRegex(TrainingError, f"{option} requires NVIDIA CUDA"):
                        self.run_training("wide-norm", config, model_config=model)

    def test_muon_config_and_checkpoint_parameter_partition(self) -> None:
        with self.assertRaisesRegex(ValueError, "requires batched-muon"):
            replace(self.config, fuse_muon_symmetric_polynomial=True)
        for options in ({"optimizer": "muon", "muon_learning_rate": 0.002},
                        {"muon_learning_rate": 0.002},
                        {"optimizer": "batched-muon", "device": "cuda", "precision": "bf16",
                         "fused_optimizer": True}):
            with self.subTest(options=options), self.assertRaises(ValueError):
                replace(self.config, **options)
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0.01,
                              capturable=False, batched=True)
        for p in model.parameters():
            p.grad = torch.ones_like(p)
        optimizer.step()
        saved = deepcopy(optimizer.state_dict())
        optimizer.validate_muon(1)
        names = saved["parameter_names"]
        self.assertIn("blocks.0.attention.qkv.weight", names["muon"])
        self.assertIn("policy_head.weight", names["adamw"])
        self.assertIn("token_embedding.weight", names["adamw"])
        self.assertEqual(len(names["muon"]) + len(names["adamw"]), len(tuple(model.parameters())))
        for slot, tensor, message in (
            ("step", lambda value: value.double(), "AdamW step"),
            ("exp_avg", lambda value: value.half(), "AdamW moments"),
        ):
            corrupted = deepcopy(saved)
            state = corrupted["adamw"]["state"][0]
            state[slot] = tensor(state[slot])
            with self.subTest(slot=slot), self.assertRaisesRegex(ResumeError, message):
                optimizer.load_state_dict(corrupted)
        state = saved["muon"]["state"][0]
        state["momentum_buffer"] = state["momentum_buffer"].double()
        with self.assertRaisesRegex(ResumeError, "momentum buffer"):
            optimizer.load_state_dict(saved)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_recaptures_scheduled_rates_with_prefetch(self) -> None:
        records = synthetic_records(seed=28, count=8)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("scheduled-policy", records)
        for optimizer in ("adamw", "batched-muon"):
            with self.subTest(optimizer=optimizer):
                config = replace(
                    self.config, max_steps=16, batch_size=2, checkpoint_every=8, learning_rate_steps=((8, 0.00025),),
                    device="cuda", precision="bf16", fused_optimizer=True, execution="cuda-graph",
                    attention_backend="sdpa", prefetch_input=True, optimizer=optimizer,
                    muon_learning_rate=0.002 if optimizer != "adamw" else None,
                )
                name = f"scheduled-{optimizer}"
                report = self.run_training(name, config)
                self.assertEqual(report["cuda_graph_replayed_steps"], 8)
                resumed = f"{name}-resumed"
                self.run_training(resumed, config, resume=self.root / name / "resume-0000000008.pt")
                eager = f"{name}-eager"
                with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
                    self.run_training(eager, config)
                expected = load_resume(self.root / eager / "resume-final.pt")
                for run in (name, resumed):
                    actual = load_resume(self.root / run / "resume-final.pt")
                    self.assert_nested_equal(actual["model_state"], expected["model_state"])
                    self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_continuous_rates_and_resume(self) -> None:
        records = synthetic_records(seed=28, count=16)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("cosine-policy", records)
        config = replace(
            self.config, max_steps=16, batch_size=2, checkpoint_every=8, warmup_steps=4, cosine_end_step=15,
            device="cuda", precision="bf16", fused_optimizer=True, execution="cuda-graph",
            attention_backend="sdpa", prefetch_input=True,
        )
        report = self.run_training("cosine-graph", config)
        self.assertEqual(report["cuda_graph_replayed_steps"], 12)
        self.run_training("cosine-resumed", config, resume=self.root / "cosine-graph" / "resume-0000000008.pt")
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            self.run_training("cosine-padded-eager", config)
        expected = load_resume(self.root / "cosine-padded-eager" / "resume-final.pt")
        for name in ("cosine-graph", "cosine-resumed"):
            actual = load_resume(self.root / name / "resume-final.pt")
            self.assert_nested_equal(actual["model_state"], expected["model_state"])
            self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_batched_muon_linear_decay_branch(self) -> None:
        records = synthetic_records(seed=28, count=16)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("linear-policy", records)
        config = replace(
            self.config, max_steps=16, batch_size=2, checkpoint_every=8, warmup_steps=2,
            linear_decay_start_step=8, linear_decay_end_step=16,
            device="cuda", precision="bf16", fused_optimizer=True, execution="cuda-graph",
            attention_backend="sdpa", prefetch_input=True, optimizer="batched-muon", muon_learning_rate=0.002,
        )
        trunk = replace(config, max_steps=8, linear_decay_start_step=0, linear_decay_end_step=0)
        self.run_training("muon-trunk", trunk)
        self.run_training("muon-branch", config, branch_from=self.root / "muon-trunk" / "resume-final.pt")
        report = self.run_training("muon-linear", config)
        self.assertEqual(report["cuda_graph_replayed_steps"], 12)
        self.run_training("muon-linear-resumed", config, resume=self.root / "muon-linear" / "resume-0000000008.pt")
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            self.run_training("muon-linear-eager", config)
        expected = load_resume(self.root / "muon-linear-eager" / "resume-final.pt")
        for name in ("muon-linear", "muon-linear-resumed", "muon-branch"):
            actual = load_resume(self.root / name / "resume-final.pt")
            self.assert_nested_equal(actual["model_state"], expected["model_state"])
            self.assert_nested_equal(actual["optimizer_state"], expected["optimizer_state"])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume("cuda-graph")

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_fused_norm_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume("cuda-graph-fused-norm")

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_muon_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume("cuda-graph", optimizer="muon")

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_batched_muon_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume("cuda-graph", optimizer="batched-muon")

    def test_batched_muon_uses_native_products_on_cpu(self) -> None:
        parameter = torch.nn.Parameter(torch.ones(256, 256))
        parameter.grad = torch.ones_like(parameter)
        optimizer = BatchedMuon([parameter], lr=0.002, weight_decay=0.0)
        with mock.patch.object(optimizer, "_symmetric_polynomial") as symmetric:
            optimizer.step()
            symmetric.assert_not_called()

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_weight_average_matches_padded_eager(self) -> None:
        records = synthetic_records(seed=27, count=8)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("average-policy", records)
        config = replace(
            self.config, max_steps=9, batch_size=2, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph", attention_backend="sdpa", weight_average="ema",
            weight_average_start_step=3, weight_average_every=2, ema_decay=0.5,
        )
        report = self.run_training("average-graph", config)
        self.assertGreater(report["cuda_graph_replayed_steps"], 0)
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            self.run_training("average-eager", config)
        graph = load_resume(self.root / "average-graph" / "resume-final.pt")
        eager = load_resume(self.root / "average-eager" / "resume-final.pt")
        self.assert_nested_equal(graph["model_state"], eager["model_state"])
        self.assert_nested_equal(graph["averaging_state"], eager["averaging_state"])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_clipped_weighted_objective_matches_padded_eager(self) -> None:
        records = synthetic_records(seed=27, count=8)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("clipped-policy", records)
        config = replace(
            self.config, max_steps=9, batch_size=2, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph", attention_backend="sdpa", policy_loss_weight=0.5, clip_grad_norm=0.2,
            adamw_betas=(0.9, 0.95),
        )
        report = self.run_training("clipped-graph", config)
        self.assertGreater(report["cuda_graph_replayed_steps"], 0)
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            self.run_training("clipped-eager", config)
        graph = load_resume(self.root / "clipped-graph" / "resume-final.pt")
        eager = load_resume(self.root / "clipped-eager" / "resume-final.pt")
        self.assert_nested_equal(graph["model_state"], eager["model_state"])
        self.assert_nested_equal(graph["optimizer_state"], eager["optimizer_state"])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_mixed_policy_matches_eager(self) -> None:
        model_config = replace(TEST_CONFIG, soft_policy_head=True)
        config = replace(
            self.config, max_steps=12, batch_size=4, log_every=1, device="cuda", precision="bf16",
            fused_optimizer=True, execution="cuda-graph", attention_backend="sdpa",
            policy_loss_weight=1.3, value_loss_weight=0.7, policy_entropy_weight=0.2,
            soft_policy_weight_scale=0.4,
        )
        for steps, fraction, hcpe3_count, expected_counts in (
            (1, 0.1, 30, [4, 4, 3, 4, 3, 4, 4, 3, 1]),
            (1, 0.3, 29, [3, 3, 3, 3, 2, 3, 3, 3, 3, 2, 1]),
            (1, 0.85, 5, [1, 1, 0, 1, 0, 1, 1, 0, 0]),
            (2, 0.3, 29, [3, 3, 3, 3, 2, 3, 3, 3, 3, 2, 1]),
        ):
            with self.subTest(accumulation_steps=steps, psv_fraction=fraction):
                name = f"{steps}-{fraction}"
                dataset = self.root / f"mixed-policy-{name}"
                dataset.mkdir()
                manifest = psv_fixture(dataset, hcpe3_count=hcpe3_count, psv_count=40)
                self.train = dataset / "psv.json"
                self.train.write_text(json.dumps({**manifest, "psv_fraction": fraction}))
                batches = list(iter_psv_batches(self.train, config.batch_size))
                self.assertEqual([batch.policy_rows.numel() for batch in batches], expected_counts)
                self.assertLess(batches[-1].tokens.shape[0], config.batch_size)
                graph = replace(config, gradient_accumulation_steps=steps, prefetch_input=True)
                eager = replace(graph, execution="eager", prefetch_input=False)
                report = self.run_training(
                    f"mixed-graph-{name}", graph, model_config=model_config, extra_metrics=True,
                )
                self.assertEqual(report["progress"]["step"], len(expected_counts))
                self.assertEqual(report["cuda_graph_replayed_steps"], sum(count > 0 for count in expected_counts[:-1]) - 4)
                self.run_training(f"mixed-eager-{name}", eager, model_config=model_config, extra_metrics=True)
                graph_run = self.root / f"mixed-graph-{name}"
                eager_run = self.root / f"mixed-eager-{name}"
                for actual, expected in zip(
                    (json.loads(line) for line in (graph_run / "metrics.jsonl").read_text().splitlines()),
                    (json.loads(line) for line in (eager_run / "metrics.jsonl").read_text().splitlines()),
                    strict=True,
                ):
                    for key in ("loss", "policy_loss", "value_loss", "soft_policy_loss"):
                        self.assertAlmostEqual(actual[key], expected[key], delta=2e-4)
                actual = load_resume(graph_run / "resume-final.pt")
                expected = load_resume(eager_run / "resume-final.pt")
                torch.testing.assert_close(actual["model_state"], expected["model_state"], rtol=5e-3, atol=5e-5)
                torch.testing.assert_close(
                    actual["optimizer_state"]["state"], expected["optimizer_state"]["state"],
                    rtol=5e-3, atol=5e-5,
                )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_symmetric_muon_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph", optimizer="batched-muon", fuse_muon_symmetric_polynomial=True,
            model_config=replace(TEST_CONFIG, width=256, heads=8, ffn_width=1024, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_batched_muon_matches_stock_updates_with_weight_decay(self) -> None:
        random = torch.Generator(device="cuda").manual_seed(91)
        reference = [torch.nn.Parameter(torch.randn(256, 128, device="cuda", generator=random)) for _ in range(3)]
        candidate = [torch.nn.Parameter(p.detach().clone()) for p in reference]
        options = {"lr": 0.002, "weight_decay": 0.01}
        standard = torch.optim.Muon(reference, **options, adjust_lr_fn="match_rms_adamw")
        batched = BatchedMuon(candidate, **options)
        for _ in range(3):
            before = [p.detach().clone() for p in reference]
            for p, q in zip(reference, candidate, strict=True):
                with torch.no_grad():
                    q.copy_(p)
                p.grad = q.grad = torch.randn(p.shape, device=p.device, generator=random)
            standard.step()
            batched.step()
            for initial, p, q in zip(before, reference, candidate, strict=True):
                torch.testing.assert_close(
                    standard.state[p]["momentum_buffer"], batched.state[q]["momentum_buffer"], rtol=0, atol=0,
                )
                error = torch.linalg.vector_norm(p - q) / torch.linalg.vector_norm(p - initial)
                self.assertLessEqual(float(error.detach()), 0.025)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_symmetric_muon_matches_batched_updates_with_weight_decay(self) -> None:
        rng = torch.Generator(device="cuda").manual_seed(919)
        shapes = ((256, 1024), (1024, 256), (256, 256), (128, 256), (256, 257))
        options = {"lr": 0.002, "weight_decay": 0.01}
        control = [torch.nn.Parameter(torch.randn(shape, device="cuda", generator=rng)) for shape in shapes]
        candidate = [torch.nn.Parameter(p.detach().clone()) for p in control]
        baseline = BatchedMuon(control, **options)
        symmetric = BatchedMuon(candidate, **options, fuse_symmetric_polynomial=True)
        for _ in range(3):
            initial = [p.detach().clone() for p in control]
            for p, q in zip(control, candidate, strict=True):
                with torch.no_grad():
                    q.copy_(p)
                p.grad = q.grad = torch.randn(p.shape, device=p.device, generator=rng)
            baseline.step()
            symmetric.step()
            for before, p, q in zip(initial, control, candidate, strict=True):
                torch.testing.assert_close(
                    baseline.state[p]["momentum_buffer"], symmetric.state[q]["momentum_buffer"], rtol=0, atol=0,
                )
                difference = torch.linalg.vector_norm(p - q) / torch.linalg.vector_norm(p - before)
                self.assertLessEqual(float(difference.detach()), 0.01)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_tuned_ffn_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume("cuda-graph-fused-norm", optimizer="batched-muon", compile_ffn=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_tuned_attention_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", optimizer="batched-muon", compile_ffn=True, compile_attention=True,
            fuse_norm_cast=True, prefetch_input=True,
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_norm_cast_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", optimizer="batched-muon", compile_ffn=True, fuse_norm_cast=True,
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_prefetch_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", optimizer="batched-muon", compile_ffn=True,
            fuse_norm_cast=True, prefetch_input=True,
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_ffn_residual_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", optimizer="batched-muon", compile_ffn=True, compile_attention=True,
            fuse_norm_cast=True, prefetch_input=True, fuse_ffn_residual_norm=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_width_256_ffn_residual_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", optimizer="batched-muon", fuse_norm_cast=True,
            prefetch_input=True, fuse_ffn_residual_norm=True,
            model_config=replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_packed_attention_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, prefetch_input=True, fuse_packed_attention=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_qk_norm_selective_decay_muon_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", "batched-muon", fuse_norm_cast=True, prefetch_input=True,
            fuse_packed_attention=True, fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            tile_packed_attention_forward=True, selective_weight_decay=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True,
                                 qk_norm=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_relative_position_bias_muon_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", "batched-muon", compile_ffn=True, compile_attention=True,
            fuse_norm_cast=True, prefetch_input=True, fuse_ffn_residual_norm=True,
            fuse_ffn_residual_norm_backward=True, fuse_attention_residual_norm=True, fuse_final_residual_norm=True,
            selective_weight_decay=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True,
                                 relative_position_bias=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_relative_position_attention_matches_explicit(self) -> None:
        from rshogi_dl.contract import TOKEN_COUNT

        rng = torch.Generator(device="cuda").manual_seed(73)
        explicit = SelfAttention(256, 8, "explicit", relative_position_bias=True).cuda()
        with torch.no_grad():
            explicit.relative_position_bias_table.normal_(generator=rng)
        explicit.pack_qkv()
        sdpa = SelfAttention(256, 8, "sdpa", relative_position_bias=True).cuda()
        sdpa.pack_qkv()
        sdpa.load_state_dict(explicit.state_dict(), strict=True)
        plain = SelfAttention(256, 8, "sdpa").cuda()
        plain.pack_qkv()
        plain.load_state_dict(explicit.state_dict(), strict=False)
        compiled = torch.compile(SelfAttention.forward, fullgraph=True, dynamic=False, mode="max-autotune-no-cudagraphs")
        tokens = torch.randn((7, TOKEN_COUNT, 256), device="cuda", generator=rng).requires_grad_()
        with torch.autocast("cuda", dtype=torch.bfloat16):
            expected = explicit(tokens)
            outputs = (sdpa(tokens), compiled(sdpa, tokens))
            unbiased = plain(tokens)
        self.assertEqual(expected.dtype, torch.bfloat16)
        upstream = torch.randn(expected.shape, device="cuda", dtype=expected.dtype, generator=rng)
        reference = (expected, *torch.autograd.grad(expected, (tokens, *explicit.parameters()), upstream))
        for output in outputs:
            self.assertEqual(output.dtype, torch.bfloat16)
            gradients = torch.autograd.grad(output, (tokens, *sdpa.parameters()), upstream)
            for want, got in zip(reference, (output, *gradients), strict=True):
                relative = (want.float() - got.float()).norm() / want.float().norm().clamp_min(1e-24)
                self.assertLessEqual(float(relative), 0.01)
        difference = (expected.float() - unbiased.float()).norm() / expected.float().norm()
        self.assertGreater(float(difference), 0.05)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_encoder_attention_matches_explicit(self) -> None:
        self.check_encoder_attention("cuda")

    def check_encoder_attention(self, device) -> None:
        from rshogi_dl.contract import TOKEN_COUNT

        compiled_sdpa = []
        operation = torch.nn.functional.scaled_dot_product_attention

        def inspect_and_compile(graph_module, inputs, *, mode):
            compiled_sdpa.append(any(
                node.op == "call_function" and node.target is operation for node in graph_module.graph.nodes
            ))
            options = torch._inductor.list_mode_options(mode, dynamic=False)
            return torch._inductor.compile(graph_module, inputs, options=options)

        compiled = torch.compile(
            SelfAttention.forward, backend=inspect_and_compile, fullgraph=True, dynamic=False,
            mode="max-autotune-no-cudagraphs",
        )

        def relative_l2(want, got):
            reference = want.detach().float()
            return float((reference - got.detach().float()).norm() / reference.norm())

        def check_eager(attention, tokens, *, expect_sdpa):
            functional = torch.nn.functional
            with mock.patch.object(functional, "scaled_dot_product_attention", wraps=operation) as call:
                output = attention(tokens)
            self.assertEqual(call.called, expect_sdpa, "eager SDPA")
            return output

        for options in (
            dict(smolgen=True), dict(gated_attention=True), dict(rotary_position_2d=True),
            dict(rotary_position_2d=True, gated_attention=True),
            dict(smolgen=True, gated_attention=True, rotary_position_2d=True),
        ):
            with self.subTest(options=options):
                torch.manual_seed(73)
                rng = torch.Generator(device=device).manual_seed(73)
                config = replace(TEST_CONFIG, layers=1, width=256, heads=8, packed_qkv=True, **options)
                explicit = SquareTransformer(config, attention_backend="explicit").blocks[0].attention.to(device)
                if explicit.smolgen is not None:
                    with torch.no_grad():
                        # 小さい初期出力では動的バイアスを外しても差が許容範囲に収まる。
                        explicit.smolgen.generate.weight.mul_(8)
                        explicit.smolgen.project.weight.normal_(std=0.1, generator=rng)
                sdpa = deepcopy(explicit)
                sdpa.attention_backend = "sdpa"
                tokens = torch.randn((7, TOKEN_COUNT, 256), device=device, generator=rng).requires_grad_()
                with torch.autocast(device, dtype=torch.bfloat16):
                    expected = check_eager(explicit, tokens, expect_sdpa=False)
                    compiled_sdpa.clear()
                    outputs = {
                        "sdpa": check_eager(sdpa, tokens, expect_sdpa=True),
                        "compiled": compiled(sdpa, tokens),
                    }
                self.assertEqual(compiled_sdpa, [True], "compiled SDPA")
                self.assertEqual(expected.dtype, torch.bfloat16)
                upstream = torch.randn(expected.shape, device=device, dtype=expected.dtype, generator=rng)
                # 回転なしでは key の bias 勾配が理論上 0 なので、qkv.bias は分割せずに比較する。
                reference = torch.autograd.grad(expected, (tokens, *explicit.parameters()), upstream)
                names = ("tokens", *dict(explicit.named_parameters()))
                for path, output in outputs.items():
                    with self.subTest(path=path):
                        self.assertEqual(output.dtype, torch.bfloat16)
                        self.assertLessEqual(relative_l2(expected, output), 0.01, "output")
                        gradients = torch.autograd.grad(output, (tokens, *sdpa.parameters()), upstream)
                        for name, want, got in zip(names, reference, gradients, strict=True):
                            self.assertLessEqual(relative_l2(want, got), 0.01, name)
                for field in ("smolgen", "gate", "rotary_frequencies"):
                    if getattr(explicit, field) is not None:
                        disabled = deepcopy(explicit)
                        setattr(disabled, field, None)
                        with torch.no_grad(), torch.autocast(device, dtype=torch.bfloat16):
                            self.assertGreater(relative_l2(expected, disabled(tokens)), 0.05, field)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_shared_attention_backward_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True),
        )

    def test_tiled_attention_backward_requires_shared_scores(self) -> None:
        with self.assertRaisesRegex(ValueError, "requires fuse_packed_attention_backward"):
            replace(self.config, tile_packed_attention_backward=True)

    def test_attention_short_key_first_requires_tiled_backward(self) -> None:
        with self.assertRaisesRegex(ValueError, "tile_packed_attention_short_key_first requires"):
            replace(self.config, tile_packed_attention_short_key_first=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_tiled_attention_backward_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True),
        )

    def test_tiled_attention_forward_requires_packed_projection(self) -> None:
        with self.assertRaisesRegex(ValueError, "requires fuse_packed_attention"):
            replace(self.config, tile_packed_attention_forward=True)

    def packed_qkv_bias_config(self) -> TrainerConfig:
        return replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True, batch_size=256,
            execution="cuda-graph-fused-norm", attention_backend="sdpa", compile_attention=True,
            fuse_ffn_residual_norm=True, fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            tile_packed_attention_forward=True, fuse_packed_qkv_bias_gradient=True,
        )

    def test_packed_qkv_bias_gradient_requires_tiled_attention(self) -> None:
        with self.assertRaisesRegex(ValueError, "fuse_packed_qkv_bias_gradient requires tiled attention"):
            replace(self.config, fuse_packed_qkv_bias_gradient=True)

    def test_packed_qkv_bias_gradient_rejects_unsupported_batch_size(self) -> None:
        config = replace(self.packed_qkv_bias_config(), batch_size=128)
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True)
        with self.assertRaisesRegex(TrainingError, "fuse_packed_qkv_bias_gradient requires width 256"):
            self.run_training("unsupported-batch", config, model_config=model)

    @unittest.skipUnless(torch.version.cuda is not None and torch.cuda.is_available(), "requires NVIDIA CUDA")
    def test_cuda_graph_gradient_accumulation_with_fused_production_flags(self) -> None:
        device = torch.cuda.get_device_properties()
        if device.major < 8 or device.shared_memory_per_block_optin < 64 * 1024:
            self.skipTest("requires Ampere or newer and 64 KiB shared memory per block")
        batch_size = 512
        max_steps = 9
        policy_free_step, wide_legal_step = 7, 8
        policy_free_end = policy_free_step * batch_size
        wide_legal_row = (wide_legal_step - 1) * batch_size
        records = synthetic_records(seed=61, count=max_steps * batch_size)
        for index, record in enumerate(records):
            if policy_free_end - batch_size // 2 <= index < policy_free_end:
                record["policy"] = None
            elif record["policy"] is None:
                record["policy"] = [[record["legal_labels"][0], 1]]
        records[wide_legal_row]["legal_labels"] = list(range(513))
        records[wide_legal_row]["policy"] = [[0, 1]]
        self.train = self.make_dataset("fused-accumulation", records, shard_records=batch_size)
        # 非決定的な fused kernel の差が、更新を重ねるたびに重みに蓄積するのを抑える。
        common = dict(
            batch_size=batch_size, max_steps=max_steps, device="cuda", precision="bf16", fused_optimizer=True,
            clip_grad_norm=0.05, log_every=1, deterministic=False, optimizer="batched-muon",
            learning_rate=1e-9, muon_learning_rate=1e-9, weight_decay=0.0, adamw_betas=(0.9, 0.95),
        )
        accumulated = replace(
            self.packed_qkv_bias_config(), **common, gradient_accumulation_steps=2, prefetch_input=True,
            compile_ffn=True, fuse_ffn_residual_norm_backward=True,
            fuse_attention_residual_norm=True, fuse_final_residual_norm=True,
            fuse_ffn_expand_bias_gradient=True, lookup_ffn_gelu_derivative=True,
            fuse_muon_symmetric_polynomial=True,
        )
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=1024, packed_qkv=True)

        def run(name, config):
            report = self.run_training(name, config, model_config=model, extra_metrics=True)
            rows = [json.loads(line) for line in (self.root / name / "metrics.jsonl").read_text().splitlines()]
            self.assertEqual([row["step"] for row in rows], list(range(1, max_steps + 1)))
            return report, rows

        graph_steps = []
        try_update = AccumulatingStepGraph.try_update

        def track_update(graph, batches):
            accepted = try_update(graph, batches)
            graph_steps.append((accepted, graph.replays))
            return accepted

        with mock.patch.object(AccumulatingStepGraph, "try_update", track_update):
            graph, graph_metrics = run("fused-graph", accumulated)
        self.assertEqual(graph["cuda_graph_replayed_steps"], 3)
        self.assertEqual(
            [step for step, (accepted, _) in enumerate(graph_steps, 1) if not accepted],
            [policy_free_step, wide_legal_step],
        )
        self.assertEqual([replays for _, replays in graph_steps], [0, 0, 0, 0, 1, 2, 2, 2, 3])
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", max_steps):
            eager, eager_metrics = run("fused-eager", accumulated)
        self.assertEqual(eager["cuda_graph_replayed_steps"], 0)
        single, single_metrics = run("single-batch-eager", replace(self.config, **common))
        self.assertEqual(graph["progress"], eager["progress"])
        self.assertEqual(graph["progress"], single["progress"])
        self.assertEqual(graph["progress"]["samples_seen"], max_steps * batch_size)
        for actual, expected, full_batch in zip(graph_metrics, eager_metrics, single_metrics, strict=True):
            step = actual["step"]
            self.assertGreater(actual["gradient_norm"], accumulated.clip_grad_norm)
            for key in ("loss", "policy_loss", "value_loss", "gradient_norm"):
                with self.subTest(step=step, metric=key, reference="fused-eager"):
                    self.assertAlmostEqual(actual[key], expected[key], delta=2e-5 * abs(expected[key]))
                # 方策 loss は教師あり行だけで平均するため、一括計算との比較は graph 適格な更新に限る。
                if step not in (policy_free_step, wide_legal_step):
                    with self.subTest(step=step, metric=key, reference="single-batch-eager"):
                        self.assertAlmostEqual(actual[key], full_batch[key], delta=1e-3 * abs(full_batch[key]))

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_packed_qkv_bias_gradient_matches_unfused(self) -> None:
        from rshogi_dl._packed_attention import packed_attention_forward
        from rshogi_dl.contract import TOKEN_COUNT

        rng = torch.Generator(device="cuda").manual_seed(937)
        attention = SelfAttention(256, 8, "sdpa").cuda()
        attention.pack_qkv()
        inputs = torch.randn((256, TOKEN_COUNT, 256), device="cuda", dtype=torch.bfloat16, generator=rng)
        inputs.requires_grad_()
        flags = dict(shared_backward=True, tiled_backward=True, tiled_forward=True)
        with torch.autocast("cuda", dtype=torch.bfloat16):
            baseline = packed_attention_forward(attention, inputs, **flags)
            candidates = [
                packed_attention_forward(
                    attention, inputs, **flags, fuse_qkv_bias_gradient=bias, short_key_first=short,
                )
                for bias, short in ((True, False), (False, True), (True, True))
            ]
        upstream = torch.randn(baseline.shape, device="cuda", dtype=baseline.dtype, generator=rng)
        parameters = inputs, *attention.parameters()
        base_grads = torch.autograd.grad(baseline, parameters, upstream)
        for candidate in candidates:
            torch.testing.assert_close(baseline, candidate, rtol=0, atol=0)
            candidate_grads = torch.autograd.grad(candidate, parameters, upstream)
            for want, got in zip(base_grads, candidate_grads, strict=True):
                reference = want.float()
                relative = (reference - got.float()).norm() / reference.norm().clamp_min(1e-24)
                self.assertLessEqual(float(relative.detach()), 0.01)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_packed_qkv_bias_gradient_resume(self) -> None:
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True)
        self.check_fixed_shape_graph_resume(self.packed_qkv_bias_config(), model, "fuse_packed_qkv_bias_gradient")

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_plain_cuda_graph_soft_policy_resume(self) -> None:
        self.check_cuda_graph_resume("cuda-graph", model_config=replace(TEST_CONFIG, soft_policy_head=True))

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_qk_norm_production_shape_resume(self) -> None:
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True, qk_norm=True)
        config = replace(
            self.packed_qkv_bias_config(), optimizer="batched-muon", muon_learning_rate=0.002,
            weight_decay=0.05, selective_weight_decay=True,
        )
        self.check_fixed_shape_graph_resume(config, model, "selective_weight_decay")
        saved = load_resume(self.root / "fixed-graph" / "resume-final.pt")["optimizer_state"]
        names = saved["parameter_names"]["adamw"]
        for index, state in saved["adamw"]["state"].items():
            parameter = dict(SquareTransformer(model).named_parameters())[names[index]]
            self.assertEqual(state["exp_avg"].shape, parameter.shape)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_relative_position_bias_production_shape_resume(self) -> None:
        model = replace(
            TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=1024, packed_qkv=True, relative_position_bias=True,
        )
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True, batch_size=256,
            execution="cuda-graph-fused-norm", attention_backend="sdpa", compile_attention=True, compile_ffn=True,
            fuse_norm_cast=True, fuse_ffn_residual_norm=True, fuse_ffn_residual_norm_backward=True,
            fuse_attention_residual_norm=True, fuse_final_residual_norm=True,
            optimizer="batched-muon", muon_learning_rate=0.002, weight_decay=0.05, selective_weight_decay=True,
        )
        self.check_fixed_shape_graph_resume(config, model, "selective_weight_decay")
        saved = load_resume(self.root / "fixed-graph" / "resume-final.pt")
        names = saved["optimizer_state"]["parameter_names"]
        tables = [f"blocks.{layer}.attention.relative_position_bias_table" for layer in range(model.layers)]
        self.assertEqual([name for name in names["adamw"] if "relative_position" in name], tables)
        self.assertFalse([name for name in names["muon"] if "relative_position" in name])
        parameters = dict(SquareTransformer(model).named_parameters())
        for index, state in saved["optimizer_state"]["adamw"]["state"].items():
            self.assertEqual(state["exp_avg"].shape, parameters[names["adamw"][index]].shape)
        for name in tables:
            self.assertTrue(bool(torch.isfinite(saved["model_state"][name]).all()), name)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_attention_short_key_first_resume(self) -> None:
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True)
        config = replace(self.packed_qkv_bias_config(), tile_packed_attention_short_key_first=True)
        self.check_fixed_shape_graph_resume(config, model, "tile_packed_attention_short_key_first")

    def check_fixed_shape_graph_resume(self, config, model, option) -> None:
        records = synthetic_records(seed=29, count=6 * 256 + 1)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("full-policy", records, shard_records=512)
        config = replace(config, max_steps=12, checkpoint_every=6)
        full = self.run_training("fixed-graph", config, model_config=model)
        self.assertEqual(full["cuda_graph_replayed_steps"], 7)
        checkpoint = self.root / "fixed-graph" / "resume-0000000006.pt"
        with self.assertRaisesRegex(ResumeError, "configuration differs"):
            self.run_training(
                "fixed-without-fusion", replace(config, **{option: False}),
                model_config=model, resume=checkpoint,
            )
        resumed = self.run_training("fixed-resumed", config, model_config=model, resume=checkpoint)
        self.assertEqual(resumed["cuda_graph_replayed_steps"], 1)
        want = load_resume(self.root / "fixed-graph" / "resume-final.pt")
        got = load_resume(self.root / "fixed-resumed" / "resume-final.pt")
        for name in ("model_state", "optimizer_state", "progress", "rng"):
            self.assert_nested_equal(want[name], got[name])

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_tiled_attention_forward_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_forward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=128, heads=4, ffn_width=256, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_tiled_attention_and_ffn_norm_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            tile_packed_attention_forward=True, fuse_ffn_residual_norm=True,
            fuse_ffn_residual_norm_backward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=224, heads=7, ffn_width=512, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_packed_attention_matches_native(self) -> None:
        from rshogi_dl._packed_attention import packed_attention_forward
        from rshogi_dl.contract import TOKEN_COUNT

        rng = torch.Generator(device="cuda").manual_seed(73)
        for width, qk_norm in ((128, False), (256, False), (256, True)):
            with self.subTest(width=width, qk_norm=qk_norm):
                attention = SelfAttention(width, width // 32, "sdpa", qk_norm).cuda()
                if qk_norm:
                    with torch.no_grad():
                        attention.query_norm_weight.uniform_(0.5, 1.5, generator=rng)
                        attention.key_norm_weight.uniform_(0.5, 1.5, generator=rng)
                attention.pack_qkv()
                tokens = torch.randn((7, TOKEN_COUNT, width), device="cuda", generator=rng).requires_grad_()
                with torch.autocast("cuda", dtype=torch.bfloat16):
                    expected = attention(tokens)
                    actual = packed_attention_forward(attention, tokens)
                    shared = packed_attention_forward(attention, tokens, shared_backward=True)
                    tiled = packed_attention_forward(attention, tokens, shared_backward=True, tiled_backward=True)
                    tiled_forward = packed_attention_forward(attention, tokens, tiled_forward=True)
                    tiled_forward_shared = packed_attention_forward(attention, tokens, shared_backward=True, tiled_forward=True)
                    both_tiled = packed_attention_forward(
                        attention, tokens, shared_backward=True, tiled_backward=True, tiled_forward=True,
                    )
                params = (tokens, *tuple(attention.parameters()))
                upstream = torch.randn(expected.shape, device="cuda", dtype=expected.dtype, generator=rng)
                reference_grads = torch.autograd.grad(expected, params, upstream)
                candidate_grads = torch.autograd.grad(actual, params, upstream)
                shared_grads = torch.autograd.grad(shared, params, upstream)
                tiled_grads = torch.autograd.grad(tiled, params, upstream)
                torch.testing.assert_close(shared, actual, atol=0, rtol=0)
                torch.testing.assert_close(tiled, actual, atol=0, rtol=0)
                for variant in (shared_grads, tiled_grads):
                    for want, got in zip(reference_grads, variant, strict=True):
                        relative = (want.float() - got.float()).norm() / want.float().norm().clamp_min(1e-24)
                        self.assertLessEqual(float(relative), 0.01)
                for left, right in zip((expected, *reference_grads), (actual, *candidate_grads), strict=True):
                    relative = (left.float() - right.float()).norm() / left.float().norm().clamp_min(1e-24)
                    self.assertLessEqual(float(relative), 0.01)
                for output in (tiled_forward, tiled_forward_shared, both_tiled):
                    gradients = torch.autograd.grad(output, params, upstream)
                    for left, right in zip((expected, *reference_grads), (output, *gradients), strict=True):
                        relative = (left.float() - right.float()).norm() / left.float().norm().clamp_min(1e-24)
                        self.assertLessEqual(float(relative), 0.01)
                with mock.patch.object(attention.qkv, "forward", wraps=attention.qkv.forward) as projection:
                    fallback = packed_attention_forward(attention, tokens)
                projection.assert_called_once()
                torch.testing.assert_close(fallback, attention(tokens), atol=0, rtol=0)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_width_224_ffn_residual_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, prefetch_input=True, fuse_ffn_residual_norm=True,
            model_config=replace(TEST_CONFIG, layers=2, width=224, heads=7, ffn_width=512, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_ffn_residual_fused_backward_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_ffn_residual_norm=True,
            fuse_ffn_residual_norm_backward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=224, heads=7, ffn_width=512, packed_qkv=True),
        )

    def test_attention_residual_norm_requires_norm_cast(self) -> None:
        with self.assertRaisesRegex(ValueError, "fuse_attention_residual_norm requires fuse_norm_cast"):
            replace(self.config, fuse_attention_residual_norm=True)

    def test_attention_residual_norm_rejects_unsupported_width(self) -> None:
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph-fused-norm", fuse_norm_cast=True, fuse_attention_residual_norm=True,
        )
        with self.assertRaisesRegex(TrainingError, "fuse_attention_residual_norm requires width"):
            self.run_training("unsupported-width", config, model_config=replace(TEST_CONFIG, width=64, heads=2))

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_attention_residual_norm_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_attention_residual_norm=True,
            model_config=replace(TEST_CONFIG, layers=2, width=224, heads=7, ffn_width=512),
        )

    def test_final_residual_norm_requires_norm_cast(self) -> None:
        with self.assertRaisesRegex(ValueError, "fuse_final_residual_norm requires fuse_norm_cast"):
            replace(self.config, fuse_final_residual_norm=True)

    def test_ffn_expand_bias_gradient_requires_compiled_bf16_inputs(self) -> None:
        with self.assertRaisesRegex(ValueError, "fuse_ffn_expand_bias_gradient requires compile_ffn and fuse_norm_cast"):
            replace(self.config, fuse_ffn_expand_bias_gradient=True)

    def test_ffn_gelu_derivative_lookup_requires_fused_bias_gradient(self) -> None:
        with self.assertRaisesRegex(ValueError, "lookup_ffn_gelu_derivative requires fuse_ffn_expand_bias_gradient"):
            replace(self.config, lookup_ffn_gelu_derivative=True)

    def test_ffn_expand_bias_gradient_rejects_unsupported_shape(self) -> None:
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True, batch_size=256,
            execution="cuda-graph-fused-norm", fuse_norm_cast=True, compile_ffn=True,
            fuse_ffn_expand_bias_gradient=True,
        )
        model = replace(TEST_CONFIG, width=256, heads=8, ffn_width=512)
        with self.assertRaisesRegex(TrainingError, "fuse_ffn_expand_bias_gradient requires width 256"):
            self.run_training("unsupported-ffn-width", config, model_config=model)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_ffn_expand_bias_gradient_matches_unfused(self) -> None:
        from rshogi_dl._ffn_expand_bias import fused_ffn_forward
        from rshogi_dl.contract import TOKEN_COUNT

        rng = torch.Generator(device="cuda").manual_seed(577)
        layer = FeedForward(256, 1024).cuda()
        inputs = torch.randn((256, TOKEN_COUNT, 256), device="cuda", dtype=torch.bfloat16, generator=rng)
        inputs.requires_grad_()
        with torch.autocast("cuda", dtype=torch.bfloat16):
            baseline = layer(inputs)
            fused = fused_ffn_forward(layer, inputs)
        torch.testing.assert_close(baseline, fused, rtol=0, atol=0)
        upstream = torch.randn(baseline.shape, device="cuda", dtype=baseline.dtype, generator=rng)
        parameters = inputs, *layer.parameters()
        want = torch.autograd.grad(baseline, parameters, upstream)
        got = torch.autograd.grad(fused, parameters, upstream)
        for left, right in zip(want, got, strict=True):
            reference = left.float()
            relative = (reference - right.float()).norm() / reference.norm().clamp_min(1e-24)
            self.assertLessEqual(float(relative), 0.01)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_ffn_expand_bias_gradient_resume(self) -> None:
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=1024, packed_qkv=True)
        config = replace(
            self.packed_qkv_bias_config(), compile_ffn=True, fuse_ffn_expand_bias_gradient=True,
        )
        self.check_fixed_shape_graph_resume(config, model, "fuse_ffn_expand_bias_gradient")

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_ffn_gelu_derivative_lookup_matches_inline(self) -> None:
        from rshogi_dl._ffn_expand_bias import _gelu_bias_gradient, gelu_derivative_table

        device = torch.device("cuda")
        rng = torch.Generator(device=device).manual_seed(629)
        inputs = torch.randn((24_576, 256), device=device, dtype=torch.bfloat16, generator=rng)
        weights = torch.randn((256, 1024), device=device, dtype=torch.bfloat16, generator=rng) * 0.04
        bits = torch.arange(65_536, device=device, dtype=torch.int32).to(torch.int16)
        values = bits.view(torch.bfloat16).repeat(384).reshape(24_576, 1024)
        derivative_table = gelu_derivative_table(device)
        results = []
        for table in (None, derivative_table):
            gradient = torch.empty_like(values)
            partials = torch.empty((192, 1024), device=device)
            _gelu_bias_gradient[(192 * 16,)](
                inputs, weights, values, gradient, partials, table, num_warps=4, num_stages=3,
            )
            results.append((gradient, partials))
        for inline, lookup in zip(*results, strict=True):
            torch.testing.assert_close(lookup, inline, rtol=0, atol=0, equal_nan=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_ffn_gelu_derivative_lookup_resume(self) -> None:
        model = replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=1024, packed_qkv=True)
        config = replace(
            self.packed_qkv_bias_config(), compile_ffn=True, fuse_ffn_expand_bias_gradient=True,
            lookup_ffn_gelu_derivative=True,
        )
        self.check_fixed_shape_graph_resume(config, model, "lookup_ffn_gelu_derivative")

    def test_final_residual_norm_rejects_unsupported_width(self) -> None:
        config = replace(
            self.config, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph-fused-norm", fuse_norm_cast=True, fuse_final_residual_norm=True,
        )
        with self.assertRaisesRegex(TrainingError, "fuse_final_residual_norm requires width"):
            self.run_training("unsupported-width", config, model_config=replace(TEST_CONFIG, width=64, heads=2))

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_final_residual_resume_after_eager_fallback(self) -> None:
        self.check_cuda_graph_resume(
            "cuda-graph-fused-norm", fuse_norm_cast=True, fuse_attention_residual_norm=True,
            fuse_final_residual_norm=True, fuse_ffn_residual_norm=True, fuse_ffn_residual_norm_backward=True,
            fuse_packed_attention=True, fuse_packed_attention_backward=True, tile_packed_attention_backward=True,
            tile_packed_attention_forward=True,
            model_config=replace(TEST_CONFIG, layers=2, width=256, heads=8, ffn_width=512, packed_qkv=True),
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_ffn_residual_fusion_matches_native(self) -> None:
        for width in (128, 192, 224, 256):
            for fuse_backward in (False, True):
                with self.subTest(width=width, fuse_backward=fuse_backward):
                    self.check_ffn_residual_fusion(width, fuse_backward)

    def check_ffn_residual_fusion(self, width: int, fuse_backward: bool) -> None:
        from rshogi_dl._ffn_residual_norm import ffn_residual_norm

        rng = torch.Generator(device="cuda").manual_seed(111)
        shape = (7, 97, width)
        residual = torch.randn(shape, device="cuda", generator=rng).requires_grad_()
        update = torch.randn(shape, device="cuda", dtype=torch.bfloat16, generator=rng).requires_grad_()
        weight, bias = (
            torch.randn(width, device="cuda", generator=rng).requires_grad_() for _ in range(2)
        )
        params = residual, update, weight, bias
        added = residual + update
        reference = added, torch.nn.functional.layer_norm(added, (width,), weight, bias).bfloat16()
        candidate = ffn_residual_norm(*params, 1e-5, fuse_backward=fuse_backward)
        for expected, actual in zip(reference, candidate, strict=True):
            torch.testing.assert_close(actual, expected, rtol=0, atol=0)
        upstream = tuple(torch.randn(x.shape, dtype=x.dtype, device="cuda", generator=rng) for x in reference)
        expected = torch.autograd.grad(reference, params, upstream)
        actual = torch.autograd.grad(candidate, params, upstream)
        for left, right in zip(expected, actual, strict=True):
            err = torch.linalg.vector_norm(left.float() - right.float()) / torch.linalg.vector_norm(left.float())
            self.assertLessEqual(float(err), 0.00015)

    def check_encoder_graph(self, **options) -> None:
        model = replace(TEST_CONFIG, width=128, heads=4, ffn_width=256, packed_qkv=True, **options)
        graph = replace(
            self.config, max_steps=8, batch_size=2, log_every=1, device="cuda", precision="bf16",
            fused_optimizer=True, execution="cuda-graph", attention_backend="sdpa",
        )
        records = synthetic_records(seed=11, count=16)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("encoder", records)

        def initialized_model(*args, **kwargs):
            network = SquareTransformer(*args, **kwargs)
            with torch.no_grad():
                for attention in network._attentions():
                    if attention.smolgen is not None:
                        attention.smolgen.project.weight.normal_(std=0.1)
            return network

        with mock.patch("rshogi_dl.trainer.SquareTransformer", side_effect=initialized_model):
            report = self.run_training("encoder-graph", graph, model_config=model)
            self.assertGreater(report["cuda_graph_replayed_steps"], 0)
            self.run_training("encoder-eager", replace(graph, execution="eager"), model_config=model)
        actual, expected = self.root / "encoder-graph", self.root / "encoder-eager"
        metrics, baseline = (
            [json.loads(line) for line in (path / "metrics.jsonl").read_text().splitlines()]
            for path in (actual, expected)
        )
        self.assertEqual(len(metrics), graph.max_steps)
        for left, right in zip(metrics, baseline, strict=True):
            for key in ("loss", "policy_loss", "value_loss"):
                self.assertAlmostEqual(left[key], right[key], delta=2e-4)
        result, reference = (load_resume(path / "resume-final.pt") for path in (actual, expected))
        torch.testing.assert_close(result["model_state"], reference["model_state"], rtol=5e-3, atol=5e-5)
        torch.testing.assert_close(
            result["optimizer_state"]["state"], reference["optimizer_state"]["state"], rtol=5e-3, atol=5e-5,
        )
        self.check_cuda_graph_resume("cuda-graph", model_config=model)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_smolgen_matches_eager_and_resumes(self) -> None:
        self.check_encoder_graph(smolgen=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_combined_encoder_matches_eager_and_resumes(self) -> None:
        self.check_encoder_graph(
            smolgen=True, gated_attention=True, rotary_position_2d=True, input_conv_kernel=3,
            ffn_activation="swiglu", norm="rmsnorm", linear_bias=False,
        )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_nested_encoder_matches_eager_and_resumes(self) -> None:
        self.check_encoder_graph(nested_blocks=2)

    def check_compiled_encoder(self, **options):
        from .test_block_execution import randomize_projections

        torch.compiler.reset()
        model = replace(TEST_CONFIG, width=128, heads=2 if options.get("nested_blocks") else 4,
                        ffn_width=256, packed_qkv=True, **options)
        cast = model.norm_placement == "pre"
        packed = cast and not model.smolgen
        graph = replace(
            self.config, max_steps=8, batch_size=2, log_every=1, device="cuda", precision="bf16",
            fused_optimizer=True, execution="cuda-graph-fused-norm", attention_backend="sdpa",
            compile_attention=True, compile_ffn=True, fuse_norm_cast=cast, fuse_packed_attention=packed,
        )
        records = synthetic_records(seed=11, count=16)
        for record in records:
            record["policy"] = [[record["legal_labels"][0], 1]]
        self.train = self.make_dataset("compiled-encoder", records)

        def initialize(*args, **kwargs):
            network = SquareTransformer(*args, **kwargs)
            randomize_projections(network)
            return network

        with mock.patch("rshogi_dl.trainer.SquareTransformer", side_effect=initialize):
            report = self.run_training("compiled-graph", graph, model_config=model)
            self.assertGreater(report["cuda_graph_replayed_steps"], 0)
            paths = report["resolved_execution"]
            self.assertEqual(paths["attention"], "packed-kernel" if packed else "sdpa")
            self.assertTrue(paths["attention_compiled"] and paths["ffn_compiled"])
            if model.nested_blocks:
                self.assertEqual(paths["inner_attention_residual_norm"], "compiled")
            with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", graph.max_steps):
                eager = self.run_training("compiled-eager", graph, model_config=model)
            self.assertEqual(eager["cuda_graph_replayed_steps"], 0)
            actual, expected = self.root / "compiled-graph", self.root / "compiled-eager"
            metrics, baseline = (
                [json.loads(line) for line in (path / "metrics.jsonl").read_text().splitlines()]
                for path in (actual, expected)
            )
            self.assertEqual(len(metrics), graph.max_steps)
            for left, right in zip(metrics, baseline, strict=True):
                for key in ("loss", "policy_loss", "value_loss"):
                    self.assertAlmostEqual(left[key], right[key], delta=2e-4)
            result, reference = (load_resume(path / "resume-final.pt") for path in (actual, expected))
            self.assertNotIn("resolved_execution", result)
            torch.testing.assert_close(result["model_state"], reference["model_state"], rtol=5e-3, atol=5e-5)
            torch.testing.assert_close(result["optimizer_state"]["state"], reference["optimizer_state"]["state"],
                                       rtol=5e-3, atol=5e-5)
            self.check_cuda_graph_resume(
                graph.execution, model_config=model, compile_attention=True, compile_ffn=True,
                fuse_norm_cast=cast, fuse_packed_attention=packed,
            )

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_nested_graph(self):
        self.check_compiled_encoder(nested_blocks=2, rotary_position_2d=True, gated_attention=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_post_norm_shared_projection_graph(self):
        self.check_compiled_encoder(norm_placement="post", residual_depth_scaling=True, weight_init="fan_avg",
                                    smolgen=True, smolgen_shared_projection=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_smolgen_graph(self):
        self.check_compiled_encoder(smolgen=True)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_compiled_combined_graph(self):
        from .test_block_execution import COMBINED

        self.check_compiled_encoder(**COMBINED)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_wide_residual_fusion_matches_native(self) -> None:
        for width in (320, 384, 512):
            for backward in (False, True):
                for residual in (False, True):
                    with self.subTest(width=width, fuse_backward=backward, return_residual=residual):
                        self.check_wide_residual_fusion(width, backward, residual)

    def check_wide_residual_fusion(self, width: int, fuse_backward: bool, return_residual: bool) -> None:
        from rshogi_dl._ffn_residual_norm import ffn_residual_norm

        rng = torch.Generator(device="cuda").manual_seed(111)
        shape = (7, 97, width)
        residual = torch.randn(shape, device="cuda", generator=rng).requires_grad_()
        update = torch.randn(shape, device="cuda", dtype=torch.bfloat16, generator=rng).requires_grad_()
        weight, bias = (torch.randn(width, device="cuda", generator=rng).requires_grad_() for _ in range(2))
        params = residual, update, weight, bias
        added = residual + update
        normalized = torch.nn.functional.layer_norm(added, (width,), weight, bias).bfloat16()
        result = ffn_residual_norm(
            *params, 1e-5, fuse_backward=fuse_backward, return_residual=return_residual,
        )
        if return_residual:
            actual_added, output = result
            reference, candidate = (added, normalized), result
        else:
            output = result
            actual_added = output.grad_fn.saved_tensors[0]
            reference, candidate = (normalized,), (output,)
        torch.testing.assert_close(actual_added, added, rtol=0, atol=0)
        self.assertEqual(output.dtype, torch.bfloat16)
        upstream = tuple(torch.randn(x.shape, dtype=x.dtype, device="cuda", generator=rng) for x in reference)
        expected = torch.autograd.grad(reference, params, upstream)
        actual = torch.autograd.grad(candidate, params, upstream)
        names = ("output", "residual_grad", "update_grad", "weight_grad", "bias_grad")
        for name, left, right in zip(names, (normalized, *expected), (output, *actual), strict=True):
            with self.subTest(tensor=name):
                err = torch.linalg.vector_norm(left.float() - right.float()) / torch.linalg.vector_norm(left.float())
                self.assertLessEqual(float(err), 1.5e-4)

    def check_cuda_graph_resume(self, execution: str, optimizer: str = "adamw", *,
                                compile_ffn: bool = False, compile_attention: bool = False, fuse_norm_cast: bool = False,
                                prefetch_input: bool = False, fuse_ffn_residual_norm: bool = False,
                                fuse_ffn_residual_norm_backward: bool = False,
                                fuse_packed_attention: bool = False, fuse_packed_attention_backward: bool = False,
                                tile_packed_attention_backward: bool = False,
                                fuse_muon_symmetric_polynomial: bool = False,
                                tile_packed_attention_forward: bool = False,
                                fuse_attention_residual_norm: bool = False,
                                fuse_final_residual_norm: bool = False,
                                selective_weight_decay: bool = False,
                                model_config=TEST_CONFIG) -> None:
        records = synthetic_records(seed=29, count=19)
        for index, record in enumerate(records):
            record["policy"] = None if index in (10, 11, 12) else [[record["legal_labels"][0], 1]]
        records[14]["legal_labels"] = list(range(513))
        records[14]["policy"] = [[0, 1]]
        self.train = self.make_dataset("mixed-policy", records)
        config = replace(
            self.config, max_steps=19, batch_size=2, checkpoint_every=4, weight_decay=0.01,
            device="cuda", precision="bf16", fused_optimizer=True, execution=execution,
            attention_backend="sdpa", optimizer=optimizer,
            muon_learning_rate=0.002 if optimizer != "adamw" else None,
            compile_ffn=compile_ffn,
            compile_attention=compile_attention,
            fuse_norm_cast=fuse_norm_cast,
            prefetch_input=prefetch_input,
            fuse_ffn_residual_norm=fuse_ffn_residual_norm,
            fuse_ffn_residual_norm_backward=fuse_ffn_residual_norm_backward,
            fuse_packed_attention=fuse_packed_attention,
            fuse_packed_attention_backward=fuse_packed_attention_backward,
            tile_packed_attention_backward=tile_packed_attention_backward,
            fuse_muon_symmetric_polynomial=fuse_muon_symmetric_polynomial,
            tile_packed_attention_forward=tile_packed_attention_forward,
            fuse_attention_residual_norm=fuse_attention_residual_norm,
            fuse_final_residual_norm=fuse_final_residual_norm,
            selective_weight_decay=selective_weight_decay,
        )
        full = self.run_training("graph", config, model_config=model_config)
        self.assertEqual(full["cuda_graph_replayed_steps"], 8)
        self.assertEqual(full["progress"]["optimizer_updates"], 19)
        self.assertEqual(full["progress"]["policy_optimizer_updates"], 17)
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            eager = self.run_training("padded-eager", config, model_config=model_config)
        self.assertEqual(eager["cuda_graph_replayed_steps"], 0)
        expected = load_resume(self.root / "padded-eager" / "resume-final.pt")
        for step in (4, 8):
            path = self.root / "graph" / f"resume-{step:010d}.pt"
            resumed = self.run_training(f"graph-resumed-{step}", config, model_config=model_config, resume=path)
            self.assertEqual(resumed["progress"], full["progress"])
            self.assertGreater(resumed["cuda_graph_replayed_steps"], 0)
        for option in ("fuse_ffn_residual_norm_backward", "fuse_attention_residual_norm", "fuse_final_residual_norm"):
            if getattr(config, option):
                with self.assertRaisesRegex(ResumeError, "configuration differs"):
                    self.run_training(
                        f"resume-without-{option}", replace(config, **{option: False}),
                        model_config=model_config, resume=self.root / "graph/resume-0000000008.pt",
                    )
        runs = ["graph", "graph-resumed-4", "graph-resumed-8"]
        if prefetch_input:
            synchronous = replace(config, prefetch_input=False)
            self.run_training("synchronous", synchronous, model_config=model_config)
            self.run_training(
                "resume-without-prefetch", synchronous, model_config=model_config,
                resume=self.root / "graph/resume-0000000008.pt",
            )
            self.run_training(
                "resume-with-prefetch", config, model_config=model_config,
                resume=self.root / "synchronous/resume-0000000008.pt",
            )
            runs.extend(("synchronous", "resume-without-prefetch", "resume-with-prefetch"))
        for name in runs:
            checkpoint = load_resume(self.root / name / "resume-final.pt")
            for field in ("model_state", "optimizer_state", "progress", "rng"):
                self.assert_nested_equal(expected[field], checkpoint[field])

    def test_prefetch_requires_cuda_graph(self) -> None:
        with self.assertRaisesRegex(ValueError, "prefetch_input requires whole-step CUDA Graph execution"):
            replace(self.config, prefetch_input=True)

    def test_compile_mode_validation_forwarding_and_resume_identity(self) -> None:
        for options in (
            {"compile_mode": "max-autotune-no-cudagraphs"},
            {"execution": "compile", "compile_mode": "reduce-overhead"},
            {"execution": "compile", "compile_mode": "max-autotune"},
            {"execution": "compile", "compile_mode": "unknown"},
        ):
            with self.subTest(options=options), self.assertRaises(ValueError):
                replace(self.config, **options)
        config = replace(
            self.config, max_steps=1, execution="compile",
            compile_mode="max-autotune-no-cudagraphs",
        )
        with (
            mock.patch("rshogi_dl.trainer.torch.compile", side_effect=lambda model, **options: model) as compile_model,
            mock.patch("rshogi_dl.trainer.torch.compiler.cudagraph_mark_step_begin") as marker,
        ):
            report = self.run_training("compile-mock", config)
        compile_model.assert_called_once()
        self.assertEqual(compile_model.call_args.kwargs, {
            "backend": "inductor", "mode": "max-autotune-no-cudagraphs",
        })
        marker.assert_not_called()
        self.assertFalse(report["cudagraphs_requested"])
        checkpoint = self.root / "compile-mock" / "resume-final.pt"
        self.assertEqual(load_resume(checkpoint)["trainer_config"]["compile_mode"], config.compile_mode)
        with self.assertRaisesRegex(ResumeError, "configuration"):
            self.run_training("different-mode", replace(config, max_steps=2, compile_mode="default"), resume=checkpoint)
        payload = load_resume(checkpoint)
        del payload["trainer_config"]["compile_mode"]
        missing = self.root / "missing-compile-mode.pt"
        torch.save(payload, missing)
        with self.assertRaisesRegex(ResumeError, "configuration fields"):
            self.run_training("missing-mode", config, resume=missing)


class ScalerValidationTest(unittest.TestCase):
    def test_fp16_scaler_keys_types_ranges_and_disabled_state(self) -> None:
        valid = {
            "scale": 65536.0, "growth_factor": 2.0, "backoff_factor": 0.5,
            "growth_interval": 2000, "_growth_tracker": 3,
        }
        validate_scaler_state(valid, enabled=True)
        validate_scaler_state({**valid, "scale": 1024.0, "_growth_tracker": 1999}, enabled=True)
        validate_scaler_state({}, enabled=False)
        cases = {
            "scale": (0.0, -1.0, True, 1, float("inf"), float("nan"), 1e-50, 1e40, 0.1),
            "growth_factor": (True, 1, 1.0, 0.0, 3.0, float("inf")),
            "backoff_factor": (True, 0.0, 1.0, -0.5, 0.25, float("nan")),
            "growth_interval": (True, 0, -1, 1.5, 1000, 2**40),
            "_growth_tracker": (True, -1, 2000, 1.0, 2**35),
        }
        for key, values in cases.items():
            for value in values:
                with self.subTest(key=key, value=value), self.assertRaises(ResumeError):
                    validate_scaler_state({**valid, key: value}, enabled=True)
        for state in ({}, {**valid, "extra": 0}, {key: value for key, value in valid.items() if key != "scale"}, []):
            with self.subTest(state=state), self.assertRaises(ResumeError):
                validate_scaler_state(state, enabled=True)
        with self.assertRaises(ResumeError):
            validate_scaler_state(valid, enabled=False)
        with self.assertRaisesRegex(ResumeError, "hyperparameters"):
            validate_scaler_state({**valid, "growth_interval": 2**40, "_growth_tracker": 2**35}, enabled=True)


if __name__ == "__main__":
    unittest.main()
