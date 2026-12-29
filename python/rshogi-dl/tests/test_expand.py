"""小さいモデルの重みを層・幅・FFN 幅を増やした構成に写した直後の出力一致と、写した checkpoint からの学習。"""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
from dataclasses import replace
from io import StringIO
import json
from pathlib import Path
import random
import unittest

import torch
from torch.nn import functional

from rshogi_dl import expand, token_features
from rshogi_dl.checkpoint import load_checkpoint
from rshogi_dl.model import ModelConfig, SquareTransformer
from rshogi_dl.sharded import convert_jsonl
from rshogi_dl.trainer import TrainerConfig, run_training
from rshogi_dl.trainer_checkpoint import export_checkpoint

from .support import artifact_tempdir, random_tokens, synthetic_records, write_jsonl
from .test_token_feature_model import _fixture_tokens

BASE = ModelConfig(layers=2, width=32, heads=4, ffn_width=64)
SOURCES = {
    "plain": BASE,
    "pooled-hands": replace(BASE, hand_token_pool=True),
    "rmsnorm": replace(BASE, norm="rmsnorm"),
    "packed-qkv": replace(BASE, packed_qkv=True),
    "packed-rmsnorm": replace(BASE, packed_qkv=True, norm="rmsnorm"),
    "packed-no-bias": replace(BASE, packed_qkv=True, linear_bias=False),
    "position-options": replace(
        BASE, qk_norm=True, relative_position_bias=True, rotary_position_2d=True, ffn_depthwise_conv_kernel=3,
    ),
    "packed-qk-norm": replace(BASE, packed_qkv=True, qk_norm=True),
    "auxiliary-heads": replace(
        BASE, soft_policy_head=True, opponent_policy_head=True, moves_left_head=True, game_end_head=True,
    ),
    "input-features": replace(BASE, attack_features=True, position_features=True),
    "value-mean-readout": replace(BASE, value_mean_readout=True),
}
# 32 -> 48 は整数倍でない幅の拡張。
GROWTHS = {
    "width": {"width": 48, "heads": 6},
    "ffn": {"ffn_width": 96},
    "layers": {"layers": 3},
    "all": {"layers": 4, "width": 64, "heads": 8, "ffn_width": 160},
}


def _randomized(config: ModelConfig, seed: int = 7) -> SquareTransformer:
    """初期値の 1・0 から全 parameter を離し、写し方の誤りが出力に出るようにする。"""
    torch.manual_seed(seed)
    model = SquareTransformer(config)
    with torch.no_grad():
        for parameter in model.parameters():
            parameter.add_(0.3 * torch.randn_like(parameter))
    return model.eval()


def _inputs(config: ModelConfig) -> torch.Tensor:
    if config.attack_features or config.position_features:
        tokens, plies = _fixture_tokens()
        context = token_features.context_columns(tokens, plies) if config.position_features else None
        return token_features.encode_rows(tokens, context, attacks=config.attack_features)
    rng = random.Random(11)
    return torch.tensor([random_tokens(rng) for _ in range(6)])


def _outputs(model: SquareTransformer, inputs: torch.Tensor) -> list[torch.Tensor]:
    with torch.no_grad():
        if model.config.attack_features or model.config.position_features:
            return list(model.forward_rows(inputs))
        policy, value, auxiliary = model.forward_with_auxiliary(inputs)
        return [policy, value, *(auxiliary[name] for name in sorted(auxiliary))]


class ExpandOutputTest(unittest.TestCase):
    def test_ffn_only_is_not_expandable(self) -> None:
        source = replace(BASE, ffn_only_layers=(0,))
        for config in (source, BASE):
            with self.assertRaisesRegex(expand.ExpandError, "ffn_only_layers"):
                expand.check_expansion(config, replace(source, layers=3))

    def test_expanded_model_keeps_outputs_in_float64(self) -> None:
        for source_name, source_config in SOURCES.items():
            source = _randomized(source_config).double()
            inputs = _inputs(source_config)
            want = _outputs(source, inputs)
            for growth_name, sizes in GROWTHS.items():
                with self.subTest(source=source_name, growth=growth_name):
                    target_config = replace(source_config, **sizes)
                    expanded = expand.expand_model(source, target_config, seed=3)
                    self.assertEqual(expanded.config, target_config)
                    got = _outputs(expanded, inputs)
                    self.assertEqual(len(got), len(want))
                    for got_output, want_output in zip(got, want, strict=True):
                        torch.testing.assert_close(got_output, want_output, rtol=0, atol=1e-9)

    def test_expanded_model_keeps_outputs_in_float32(self) -> None:
        source = _randomized(SOURCES["packed-qkv"])
        inputs = _inputs(source.config)
        expanded = expand.expand_model(source, replace(source.config, **GROWTHS["all"]), seed=3)
        self.assertEqual(expanded.token_embedding.weight.dtype, torch.float32)
        for got, want in zip(_outputs(expanded, inputs), _outputs(source, inputs), strict=True):
            torch.testing.assert_close(got, want, rtol=0, atol=1e-4)

    def test_same_width_copies_old_weights_bit_for_bit(self) -> None:
        source = _randomized(SOURCES["position-options"])
        expanded = expand.expand_model(source, replace(source.config, layers=3, ffn_width=96), seed=3)
        state = expanded.state_dict()
        for name, old in source.state_dict().items():
            with self.subTest(name=name):
                self.assertTrue(torch.equal(state[name][tuple(slice(0, size) for size in old.shape)], old))

    def test_new_parts_start_silent_but_receive_gradients(self) -> None:
        source = _randomized(BASE)
        expanded = expand.expand_model(source, replace(BASE, **GROWTHS["all"]), seed=3).train()
        new_block = expanded.blocks[BASE.layers]
        for layer in (new_block.attention.output, new_block.ffn.project):
            self.assertEqual(layer.weight.abs().sum().item(), 0.0)
            self.assertEqual(layer.bias.abs().sum().item(), 0.0)
        self.assertEqual(expanded.token_embedding.weight[:, BASE.width:].abs().sum().item(), 0.0)
        self.assertEqual(expanded.blocks[0].ffn.project.weight[:, BASE.ffn_width:].abs().sum().item(), 0.0)
        self.assertEqual(expanded.value_head[2].weight[:, BASE.width:].abs().sum().item(), 0.0)
        policy, value = expanded(_inputs(BASE))
        (functional.log_softmax(policy, dim=1).mean() + value.square().mean()).backward()
        for gradient in (
            expanded.token_embedding.weight.grad[:, BASE.width:],
            expanded.blocks[0].ffn.project.weight.grad[:, BASE.ffn_width:],
            expanded.blocks[0].attention.output.weight.grad[:, BASE.width:],
            new_block.attention.output.weight.grad,
            new_block.ffn.project.weight.grad,
            expanded.value_head[2].weight.grad[:, BASE.width:],
        ):
            self.assertGreater(gradient.abs().sum().item(), 0.0)

    def test_seed_fixes_the_new_weights(self) -> None:
        source = _randomized(BASE)
        target_config = replace(BASE, **GROWTHS["all"])
        first = expand.expand_model(source, target_config, seed=5).state_dict()
        second = expand.expand_model(source, target_config, seed=5).state_dict()
        other = expand.expand_model(source, target_config, seed=6).state_dict()
        self.assertTrue(all(torch.equal(first[name], second[name]) for name in first))
        self.assertFalse(all(torch.equal(first[name], other[name]) for name in first))

    def test_parameters_without_a_rule_are_refused(self) -> None:
        tensor = torch.zeros(4)
        with self.assertRaisesRegex(expand.ExpandError, "no expansion rule"):
            expand._map_parameter("blocks.0.ffn.gate.weight", tensor, tensor, BASE, 1.0)

    def test_rejects_changes_that_cannot_keep_outputs(self) -> None:
        source = SquareTransformer(BASE)
        cases = {
            "fewer layers": replace(BASE, layers=1),
            "narrower": replace(BASE, width=16, heads=2),
            "smaller ffn": replace(BASE, ffn_width=32),
            "head width": replace(BASE, width=64, heads=4),
            "more heads only": replace(BASE, heads=8),
            "option": replace(BASE, layers=3, qk_norm=True),
            "same": BASE,
        }
        for name, target_config in cases.items():
            with self.subTest(case=name), self.assertRaises(expand.ExpandError):
                expand.expand_model(source, target_config, seed=0)

    def test_rejects_unsupported_architectures(self) -> None:
        for options in (
            {"policy_hidden_layer": True}, {"input_conv_kernel": 3}, {"smolgen": True},
            {"gated_attention": True}, {"ffn_activation": "swiglu"}, {"nested_blocks": 2},
        ):
            source = replace(BASE, **options)
            with self.subTest(options=options), self.assertRaisesRegex(expand.ExpandError, "do not support expansion"):
                expand.expand_model(SquareTransformer(source), replace(source, layers=3), seed=0)


class ExpandCheckpointTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = artifact_tempdir()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def _main(self, *args: str) -> tuple[int, str, str]:
        stdout, stderr = StringIO(), StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = expand.main(list(args))
        return code, stdout.getvalue(), stderr.getvalue()

    def test_cli_output_initializes_a_training_run(self) -> None:
        source_config = SOURCES["packed-qkv"]
        source_path = export_checkpoint(self.root / "source.pt", _randomized(source_config), None, step=9, seed=1)
        output = self.root / "expanded" / "checkpoint.pt"
        code, stdout, stderr = self._main(
            "--checkpoint", str(source_path), "--output", str(output), "--layers", "3", "--width", "48",
            "--ffn-width", "96", "--seed", "4",
        )
        self.assertEqual((code, stderr), (0, ""))
        target_config = replace(source_config, layers=3, width=48, heads=6, ffn_width=96)
        self.assertEqual(json.loads(stdout)["model_config"], target_config.to_dict())
        expanded = load_checkpoint(output)
        self.assertEqual((expanded.model.config, expanded.step, expanded.seed), (target_config, 0, 4))
        inputs = _inputs(source_config)
        for got, want in zip(_outputs(expanded.model, inputs), _outputs(load_checkpoint(source_path).model, inputs),
                             strict=True):
            torch.testing.assert_close(got, want, rtol=0, atol=1e-4)

        data = {}
        for name, seed in (("train", 3), ("validation", 4)):
            records = self.root / f"{name}.jsonl"
            write_jsonl(records, synthetic_records(seed=seed, count=6))
            data[name] = self.root / name
            convert_jsonl(
                records, data[name], shard_records=3,
                teacher_kind="synthetic-validation-targets", split=name, training_status="validation-only",
            )
        config = TrainerConfig(
            max_steps=2, batch_size=3, seed=17, threads=1, deterministic=True, validation_only=True,
            validation_batches=0,
        )
        report = run_training(
            data["train"], data["validation"], self.root / "run", target_config, config, init_weights=output,
        )
        self.assertEqual(report["progress"]["step"], 2)
        self.assertEqual(report["init_weights"]["path"], str(output.resolve()))

    def test_cli_rejects_without_writing(self) -> None:
        source_path = export_checkpoint(self.root / "source.pt", SquareTransformer(BASE), None, step=0, seed=0)
        output = self.root / "rejected.pt"
        code, stdout, stderr = self._main(
            "--checkpoint", str(source_path), "--output", str(output), "--width", "36",
        )
        self.assertEqual((code, stdout), (2, ""))
        self.assertIn("error:", stderr)
        self.assertFalse(output.exists())
        code, _, stderr = self._main("--checkpoint", str(source_path), "--output", str(source_path), "--layers", "3")
        self.assertEqual(code, 2)
        self.assertIn("overwrite", stderr)
        for name, content in (("empty.pt", b""), ("text.pt", b"not a checkpoint")):
            broken = self.root / name
            broken.write_bytes(content)
            with self.subTest(input=name):
                code, stdout, stderr = self._main("--checkpoint", str(broken), "--output", str(output), "--layers", "3")
                self.assertEqual((code, stdout), (2, ""))
                self.assertIn("error:", stderr)
                self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
