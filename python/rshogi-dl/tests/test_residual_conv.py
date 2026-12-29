"""残差畳み込みの幹・更新対象・推論用の融合。"""

import json
import os
import unittest
from contextlib import nullcontext
from dataclasses import replace
from pathlib import Path
from unittest import mock

import onnxruntime
import torch

from rshogi_dl import export
from rshogi_dl._norm_statistics import recompute_batch_norm
from rshogi_dl._optimizers import MuonAdamW
from rshogi_dl._residual_conv import ChannelBatchNorm
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.checkpoint import load_checkpoint
from rshogi_dl.contract import CPU_PARITY_ATOL, CPU_PARITY_RTOL, METADATA_MODEL_CONFIG, ONNX_INPUT_NAME
from rshogi_dl.model import (
    TEST_CONFIG,
    ExportModule,
    ModelConfig,
    SelfAttention,
    SquareTransformer,
)
from rshogi_dl.sharded import convert_jsonl
from rshogi_dl.trainer import TrainerConfig, run_training
from rshogi_dl.trainer_checkpoint import load_resume

from .support import artifact_tempdir, synthetic_records, write_jsonl

CONV = ModelConfig(0, 32, 1, 1, residual_conv_blocks=1)
MIXED = replace(TEST_CONFIG, residual_conv_blocks=2)


def inputs():
    tokens = export.example_inputs(TEST_CONFIG, 3)
    tokens[1, 81] += 1
    tokens[2, 95] += 1
    return tokens


class ResidualConvTest(unittest.TestCase):
    def setUp(self):
        torch.manual_seed(17)

    def test_hand_and_turn(self):
        model = SquareTransformer(CONV).eval()
        policy, value = model(inputs())
        self.assertTrue((policy[0] != policy[1]).view(27, 81).any(0).all())
        self.assertNotEqual(value[0].item(), value[2].item())

    def test_inference_config_without_auxiliary_activation(self):
        config = replace(CONV, moves_left_head=True, dense_activation="mish")
        metadata = export.expected_metadata(config)
        self.assertEqual(ModelConfig.from_dict(json.loads(metadata[METADATA_MODEL_CONFIG])), CONV)

    def test_groups(self):
        model = SquareTransformer(MIXED)
        opt = MuonAdamW(model, lr=0.001, muon_lr=0.01, weight_decay=0.1, capturable=False, batched=False)
        expected = {p for name, p in model.named_parameters() if name.startswith("blocks.") and p.ndim == 2}
        self.assertEqual(set(opt._muon_parameters), expected)

    @torch.no_grad()
    def test_folding_and_export(self):
        model = SquareTransformer(MIXED).eval()
        for layer in model.modules():
            if isinstance(layer, ChannelBatchNorm):
                layer.weight.normal_()
                layer.bias.normal_()
                layer.running_mean.normal_()
                layer.running_var.uniform_(0.5, 1.5)
        tokens = inputs()
        expected = ExportModule(model)(tokens)
        data = export.onnx_bytes(model, ort_fusion=False)
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        session = onnxruntime.InferenceSession(data, options, providers=["CPUExecutionProvider"])
        outputs = session.run(None, {ONNX_INPUT_NAME: tokens.numpy()})
        for actual, target in zip(outputs, expected, strict=True):
            torch.testing.assert_close(torch.from_numpy(actual), target, rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)

    @torch.no_grad()
    def test_attention_options(self):
        for name in ("relative_position_bias", "move_geometry_bias"):
            with self.subTest(name=name):
                full = SelfAttention(32, 4, **{name: True})
                board = SelfAttention(32, 4, token_count=81, **{name: True})
                table = full.relative_position_bias_table.normal_()
                board.relative_position_bias_table.copy_(table[:, :7] if name == "move_geometry_bias" else table)
                torch.testing.assert_close(board.relative_position_bias(), full.relative_position_bias()[:, :81, :81])

    def test_mixed_stage_gradients(self):
        tokens = inputs()[:2]
        config = ModelConfig(2, 8, 1, 8, residual_conv_blocks=2, packed_qkv=True,
                             smolgen=True, smolgen_shared_projection=True)
        reference = SquareTransformer(config).double()
        model = SquareTransformer(config, attention_backend="sdpa").double()
        model.load_state_dict(reference.state_dict())
        compile_op = torch.compile
        with mock.patch("torch.compile", lambda fn, **kw: compile_op(fn, backend="eager", fullgraph=kw["fullgraph"])):
            forward = tuned_training_forward(model, 2, fused_norm=False, compile_residual_conv=True,
                                             compile_attention=True, compile_ffn=True)
        expected = reference(tokens)
        actual = forward(tokens)
        torch.testing.assert_close(actual, expected)
        gradients = torch.autograd.grad(sum(x.sum() for x in actual), tuple(model.parameters()))
        target = torch.autograd.grad(sum(x.sum() for x in expected), tuple(reference.parameters()))
        torch.testing.assert_close(gradients, target)

    @torch.no_grad()
    def test_mixed_post_norm_export(self):
        config = ModelConfig(1, 8, 1, 8, residual_conv_blocks=1, norm_placement="post",
                             hand_count_broadcast=True, from_to_policy=True, dense_activation="mish")
        model = SquareTransformer(config).eval()
        model.hand_feature_projection.weight.normal_(std=0.02)
        tokens = inputs()
        tokens[0, 40] = 1
        forward = tuned_training_forward(model, len(tokens), fused_norm=False)
        policy, value = forward(tokens)
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        session = onnxruntime.InferenceSession(export.onnx_bytes(model, ort_fusion=False), options,
                                               providers=["CPUExecutionProvider"])
        outputs = session.run(None, {ONNX_INPUT_NAME: tokens.numpy()})
        for actual, expected in zip(outputs, (policy, value.sigmoid()), strict=True):
            torch.testing.assert_close(torch.from_numpy(actual), expected, rtol=CPU_PARITY_RTOL, atol=CPU_PARITY_ATOL)

    def test_batch_statistics(self):
        model = SquareTransformer(CONV).eval()
        norms = [m for m in model.modules() if isinstance(m, ChannelBatchNorm)]
        means = {m: [] for m in norms}
        variances = {m: [] for m in norms}

        def record(layer, args):
            x = args[0].movedim(1, 0).flatten(1)
            means[layer].append(x.mean(1))
            variances[layer].append(x.var(1, unbiased=True))

        for layer in norms:
            layer.register_forward_pre_hook(record)
        seen = []
        model.register_forward_pre_hook(lambda _, args: seen.append(args[0]))
        tokens = inputs().repeat(3, 1)[:7]
        tokens[:, 0] = torch.arange(7)
        recompute_batch_norm(model, tokens.int(), 3, nullcontext(), mirror=True)
        expected = tokens[:6].clone()
        expected[1::2, :81] = expected[1::2, :81].reshape(-1, 9, 9).flip(1).flatten(1)
        torch.testing.assert_close(torch.cat(seen), expected)
        for layer in norms:
            torch.testing.assert_close(layer.running_mean, torch.stack(means[layer]).mean(0))
            torch.testing.assert_close(layer.running_var, torch.stack(variances[layer]).mean(0))


class ConvTrainingTest(unittest.TestCase):
    def setUp(self):
        tmp = artifact_tempdir()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for split, seed in (("train", 3), ("validation", 4)):
            path = self.root / f"{split}.jsonl"
            records = synthetic_records(seed, 7)
            for record in records:
                record["policy"] = [[record["legal_labels"][0], 1]]
            if split == "train":
                self.tokens = torch.tensor([r["tokens"] for r in records], dtype=torch.int32)
            write_jsonl(path, records)
            convert_jsonl(path, self.root / split, shard_records=2, teacher_kind="synthetic-validation-targets",
                          split=split, training_status="validation-only")
        self.config = TrainerConfig(max_steps=4, batch_size=4, threads=1, seed=17, validation_only=True)

    def train(self, name, config, **kwargs):
        return run_training(self.root / "train", self.root / "validation", self.root / name, CONV, config, **kwargs)

    @mock.patch("rshogi_dl._norm_statistics._MIN_ROWS", 9)
    def test_average_resume_across_epochs(self):
        self.addCleanup(torch.set_num_threads, torch.get_num_threads())
        torch.set_num_threads(1)
        config = replace(self.config, weight_average="ema", checkpoint_every=2,
                         gradient_accumulation_steps=2, mirror_augmentation=True)
        self.train("ema", config)
        full = self.root / "ema"
        self.train("resumed", config, resume=full / "resume-0000000002.pt")
        state = load_resume(full / "resume-final.pt")
        other = load_resume(self.root / "resumed" / "resume-final.pt")
        for key in ("model_state", "averaging_state", "norm_statistics_tokens"):
            torch.testing.assert_close(state[key], other[key], rtol=0, atol=0)
        tokens = state["norm_statistics_tokens"]
        torch.testing.assert_close(tokens, self.tokens.repeat(2, 1)[-10:])
        expected = SquareTransformer(CONV)
        expected.load_state_dict(state["averaging_state"]["weights"])
        recompute_batch_norm(expected, tokens, 2, nullcontext(), mirror=True)
        averaged = load_checkpoint(full / "checkpoint-averaged.pt").model
        torch.testing.assert_close(averaged.state_dict(), expected.state_dict(), rtol=0, atol=0)
        raw = load_checkpoint(full / "checkpoint.pt").model
        torch.testing.assert_close(raw.state_dict(), state["model_state"], rtol=0, atol=0)

    @unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
    def test_cuda_graph_statistics(self):
        if not torch.cuda.is_available() or not torch.cuda.is_bf16_supported(including_emulation=False):
            self.skipTest("requires BF16 CUDA")
        config = replace(self.config, device="cuda", precision="bf16", execution="cuda-graph",
                         attention_backend="sdpa", fused_optimizer=True, max_steps=9, gradient_accumulation_steps=2)
        report = self.train("graph", config)
        self.assertGreater(report["cuda_graph_replayed_steps"], 0)
        with mock.patch("rshogi_dl._step_graph._WARMUP_STEPS", config.max_steps):
            self.train("eager", config)
        graph = load_resume(self.root / "graph" / "resume-final.pt")
        eager = load_resume(self.root / "eager" / "resume-final.pt")
        torch.testing.assert_close(graph["model_state"], eager["model_state"], rtol=0, atol=0)
