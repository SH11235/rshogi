from dataclasses import replace
import os
import unittest
from unittest import mock

import torch

from rshogi_dl._residual_norm import compiled_residual_forward
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.model import SelfAttention, SquareTransformer, TEST_CONFIG

from . import test_model


COMBINED = dict(smolgen=True, gated_attention=True, rotary_position_2d=True,
                ffn_activation="swiglu", norm="rmsnorm", linear_bias=False, input_conv_kernel=3)


@torch.no_grad()
def randomize_projections(model):
    for attention in model._attentions():
        if attention.smolgen is not None:
            attention.smolgen.project.weight.normal_(std=0.1)


class BlockExecutionTest(unittest.TestCase):
    @mock.patch("torch.compile", lambda fn, **_: fn)
    def test_outputs_and_gradients(self):
        torch.manual_seed(33)
        tokens = test_model.token_batch(13, 2)
        for options in (dict(COMBINED, residual_depth_scaling=True, weight_init="fan_avg"), dict(nested_blocks=2)):
            model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, **options), attention_backend="sdpa")
            randomize_projections(model)

            def evaluate(forward):
                with torch.autocast("cpu", dtype=torch.bfloat16):
                    outputs = forward(tokens)
                grads = torch.autograd.grad(sum(x.sum() for x in outputs), tuple(model.parameters()))
                return outputs, grads

            with self.subTest(options=options):
                expected, gradients = evaluate(model)
                forward = tuned_training_forward(model, 2, fused_norm=True, cast_norm=True,
                                                 compile_attention=True, compile_ffn=True)
                actual, grads = evaluate(forward)
                torch.testing.assert_close(actual, expected, rtol=0, atol=0)
                torch.testing.assert_close(grads, gradients)

    def test_kernel_output_precision(self):
        tokens = test_model.token_batch(11, 8)

        def kernel(x, update, weight, bias, eps, *, fuse_backward, fp32_output=False, return_residual=True):
            x = x + update
            y = torch.nn.functional.layer_norm(x, weight.shape, weight, bias, eps)
            y = y if fp32_output else y.bfloat16()
            return (x, y) if return_residual else y

        def evaluate(model, forward):
            with torch.autocast("cpu", dtype=torch.bfloat16):
                value = forward(tokens)[1]
            # 方策は CPU の行列積が入力の並びで変わるので、価値だけを比べる。
            return value, torch.autograd.grad(value.sum(), tuple(model.parameters()), allow_unused=True)

        module = mock.Mock(ffn_residual_norm=kernel)
        for options, final in ((dict(ffn_activation="swiglu", ffn_only_layers=(1,)), False),
                               (dict(value_mean_readout=True), True), (dict(value_square_channels=4), True)):
            with self.subTest(options=options):
                torch.manual_seed(46)
                model = SquareTransformer(replace(TEST_CONFIG, **options))
                with mock.patch.dict("sys.modules", {"rshogi_dl._ffn_residual_norm": module}):
                    forward = compiled_residual_forward(
                        model, cast_output=True, fuse_attention_residual_norm=True,
                        fuse_ffn_residual_norm=True, fuse_final_residual_norm=final,
                    )
                actual, gradients = evaluate(model, forward)
                expected, reference = evaluate(model, model)
                torch.testing.assert_close(actual, expected, rtol=0, atol=0)
                for grad, target in zip(gradients, reference, strict=True):
                    torch.testing.assert_close(grad, target, rtol=0, atol=0)

    def test_post_norm_bf16_inductor(self):
        torch.manual_seed(19)
        config = replace(TEST_CONFIG, layers=1, norm_placement="post", weight_init="fan_avg",
                         residual_depth_scaling=True, packed_qkv=True)
        model = SquareTransformer(config, attention_backend="sdpa")
        # LayerNorm のリダクション順の差を除き、直前の残差和までを厳密に比較する。
        for block in model.blocks:
            block.attention_norm = block.ffn_norm = torch.nn.Identity()
        tokens = test_model.token_batch(31, 2)
        forward = compiled_residual_forward(model)
        with torch.autocast("cpu", dtype=torch.bfloat16):
            expected = model(tokens)
            actual = forward(tokens)
        torch.testing.assert_close(actual, expected, rtol=0, atol=0)
        parameters = tuple(model.parameters())
        grads = torch.autograd.grad(sum(x.sum() for x in actual), parameters)
        reference = torch.autograd.grad(sum(x.sum() for x in expected), parameters)
        torch.testing.assert_close(grads, reference, rtol=0, atol=0)

    @mock.patch("torch.compile", lambda fn, **_: fn)
    def test_joint_smolgen_projection(self):
        from copy import deepcopy
        from rshogi_dl.trainer import MuonAdamW

        torch.manual_seed(103)
        for shared, channels in ((False, 4), (True, 16)):
            config = replace(TEST_CONFIG, packed_qkv=True, smolgen=True, smolgen_channels=channels,
                             linear_bias=not shared, smolgen_shared_projection=shared, smolgen_norm=shared)
            reference = SquareTransformer(config, attention_backend="sdpa")
            if shared:
                with torch.no_grad():
                    reference.smolgen_projection.weight.normal_(std=0.1)
            else:
                randomize_projections(reference)
            initial = {name: p.detach().clone() for name, p in reference.named_parameters()}
            model = deepcopy(reference)
            forward = tuned_training_forward(model, 2, fused_norm=False, compile_attention=True,
                                             fuse_smolgen_projection=True)
            for size in (2, 1):
                tokens = test_model.token_batch(13, size)
                with mock.patch.object(SelfAttention, "joint_projection", autospec=True,
                                       side_effect=SelfAttention.joint_projection) as joint:
                    actual = forward(tokens)
                    self.assertEqual(joint.call_count, config.layers if size == 2 else 0)
                expected = reference(tokens)
                torch.testing.assert_close(actual, expected)
                for outputs in (actual, expected):
                    sum(x.square().mean() for x in outputs).backward()
            for param, target in zip(model.parameters(), reference.parameters(), strict=True):
                torch.testing.assert_close(param.grad, target.grad, atol=1e-6, rtol=1e-4)
            for network in (reference, model):
                MuonAdamW(network, lr=0.00025, muon_lr=0.001, weight_decay=0.01,
                          capturable=False, batched=True).step()
            # Muon は反復の前に勾配を BF16 に丸めるため、更新量の相対誤差を比較する。
            expected_params = dict(reference.named_parameters())
            for name, param in model.named_parameters():
                actual_step = param.detach() - initial[name]
                expected_step = expected_params[name].detach() - initial[name]
                torch.testing.assert_close(actual_step.norm(), expected_step.norm(), rtol=0.05, atol=1e-6)
                self.assertLessEqual((actual_step - expected_step).norm(), 0.05 * expected_step.norm() + 1e-6, name)

    def test_joint_smolgen_configuration(self):
        from rshogi_dl.trainer import TrainerConfig, TrainingError, _config_dict, _resolved_execution, run_training

        base = TrainerConfig(max_steps=1, device="cuda", precision="bf16", fused_optimizer=True,
                             execution="cuda-graph", attention_backend="sdpa")
        self.assertNotIn("fuse_smolgen_projection", _config_dict(base))
        with self.assertRaisesRegex(ValueError, "requires compile_attention"):
            replace(base, fuse_smolgen_projection=True)
        options = replace(base, compile_attention=True, fuse_smolgen_projection=True)
        self.assertTrue(_config_dict(options)["fuse_smolgen_projection"])
        with self.assertRaisesRegex(ValueError, "without fuse_packed_qkv_bias_gradient"):
            replace(options, fuse_packed_qkv_bias_gradient=True)
        for model in (replace(TEST_CONFIG, smolgen=True), replace(TEST_CONFIG, packed_qkv=True)):
            with self.assertRaisesRegex(TrainingError, "requires smolgen and packed_qkv"):
                run_training("train", "validation", "run", model, options)
        model = replace(TEST_CONFIG, smolgen=True, packed_qkv=True)
        self.assertEqual(_resolved_execution(model, options, None)["smolgen_projection"], "joint-qkv")

    def test_smolgen_requires_both_attention_tiles(self):
        from rshogi_dl.trainer import TrainerConfig, TrainingError, run_training

        config = replace(TEST_CONFIG, width=64, heads=2, packed_qkv=True, smolgen=True)
        model = SquareTransformer(config, attention_backend="sdpa")
        for forward, backward in ((False, False), (True, False), (False, True)):
            flags = dict(fuse_packed_attention=True, fuse_packed_attention_backward=True,
                         tile_packed_attention_forward=forward, tile_packed_attention_backward=backward)
            training = TrainerConfig(max_steps=1, device="cuda", precision="bf16", fused_optimizer=True,
                                     execution="cuda-graph", attention_backend="sdpa", **flags)
            with self.subTest(forward=forward, backward=backward):
                with self.assertRaisesRegex(TrainingError, "smolgen requires tile_packed_attention"):
                    run_training("train", "validation", "run", config, training)
                with self.assertRaisesRegex(ValueError, "smolgen requires tile_packed_attention"):
                    tuned_training_forward(model, 2, fused_norm=False, **flags)

    def test_single_layer_resolved_attention(self):
        from rshogi_dl.trainer import TrainerConfig, _resolved_execution

        training = TrainerConfig(
            max_steps=1, batch_size=256, device="cuda", precision="bf16", fused_optimizer=True,
            execution="cuda-graph-fused-norm", attention_backend="sdpa", compile_attention=True,
            fuse_norm_cast=True, fuse_ffn_residual_norm=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_forward=True,
            tile_packed_attention_backward=True, fuse_packed_qkv_bias_gradient=True,
        )
        for smolgen, expected in ((True, "packed-kernel-bias-gradient"), (False, "packed-kernel")):
            with self.subTest(smolgen=smolgen):
                model = replace(TEST_CONFIG, layers=1, width=256, heads=8, packed_qkv=True, smolgen=smolgen)
                self.assertEqual(_resolved_execution(model, training, optimizer=None)["attention"], expected)

    def test_rotate_packed(self):
        attention = SelfAttention(64, 2, qk_norm=False, rotary_position_2d=True).double()
        attention.pack_qkv()
        packed = attention.qkv(torch.randn(1, 96, 64, dtype=torch.double))
        angles = attention.rotary_angles()
        q, k, v = (attention._split_heads(part) for part in packed.chunk(3, dim=-1))
        expected = [attention._rotate(x, angles.cos(), angles.sin()) for x in (q, k)] + [v]
        actual = [attention._split_heads(x) for x in attention.rotate_packed(packed).chunk(3, dim=-1)]
        torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10)


def relative_error(actual, reference):
    return float((actual.float() - reference.float()).norm() / reference.float().norm().clamp_min(1e-24))


@unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
class CudaBlockExecutionTest(unittest.TestCase):
    def test_tiled_attention_bias_against_double(self):
        from rshogi_dl._packed_attention import _PackedAttention

        torch.manual_seed(37)
        packed = torch.randn(3, 96, 3 * 64, device="cuda", dtype=torch.bfloat16, requires_grad=True)
        bias = torch.randn(3, 2, 96, 96, device="cuda", dtype=torch.bfloat16, requires_grad=True)
        grad = torch.randn(3, 2, 96, 32, device="cuda", dtype=torch.bfloat16)

        def evaluate(x, b, short=None):
            q, k, v = x.view(3, 96, 3, 2, 32).permute(2, 0, 3, 1, 4).unbind()
            if x.dtype == torch.float64:
                output = ((q @ k.mT) * (32 ** -0.5) + b).softmax(-1) @ v
            elif short is None:
                output = torch.nn.functional.scaled_dot_product_attention(q, k, v, attn_mask=b)
            else:
                output = _PackedAttention.apply(x, 2, True, True, True, short, b)
            return output.detach(), *torch.autograd.grad(output, (x, b), grad.to(x.dtype))

        reference = evaluate(packed.double(), bias.double())
        native = evaluate(packed, bias)
        for short in (False, True):
            fused = evaluate(packed, bias, short)
            padded = torch.nn.functional.pad(packed, (0, 16))[..., :packed.shape[-1]]
            torch.testing.assert_close(evaluate(padded, bias, short), fused, rtol=0, atol=0)
            for name, got, base, target in zip(("output", "packed", "bias"), fused, native, reference, strict=True):
                with self.subTest(short=short, tensor=name):
                    self.assertLessEqual(relative_error(got, target), 1.5 * relative_error(base, target))

    def test_smolgen_fused_projection_loss_and_gradients(self):
        from rshogi_dl._packed_attention import _ProjectionWithBiasGradient
        from rshogi_dl.loss import policy_value_loss
        from rshogi_dl.trainer import _transfer
        from .test_model_loss_compile import make_batch

        torch.manual_seed(41)
        batch = _transfer(make_batch(11, [True] * 256, 8), torch.device("cuda"))
        config = replace(TEST_CONFIG, layers=2, width=256, heads=8, packed_qkv=True, smolgen=True,
                         smolgen_norm=True, smolgen_shared_projection=True)
        model = SquareTransformer(config, attention_backend="sdpa").cuda()
        with torch.no_grad():
            model.smolgen_projection.weight.normal_(std=0.1)

        def evaluate(forward):
            with torch.autocast("cuda", dtype=torch.bfloat16):
                loss = policy_value_loss(*forward(batch.tokens), batch).total
            return loss.detach(), torch.autograd.grad(loss, tuple(model.parameters()))

        expected, reference = evaluate(model)
        options = dict(
            fused_norm=True, cast_norm=True, compile_attention=True, fuse_ffn_residual_norm=True,
            fuse_packed_attention=True, fuse_packed_attention_backward=True, tile_packed_attention_forward=True,
            tile_packed_attention_backward=True, fuse_packed_qkv_bias_gradient=True,
        )
        # AOTAutograd は逆伝播をまとめるため、層ごとの呼び出しは eager で数える。
        with mock.patch("torch.compile", lambda fn, **_: fn):
            eager = tuned_training_forward(model, 256, **options)
        with mock.patch.object(_ProjectionWithBiasGradient, "apply", wraps=_ProjectionWithBiasGradient.apply) as apply:
            with torch.autocast("cuda", dtype=torch.bfloat16):
                eager(batch.tokens)
            self.assertEqual(apply.call_count, config.layers)

        loss, gradients = evaluate(tuned_training_forward(model, 256, **options))
        torch.testing.assert_close(loss, expected, rtol=1e-3, atol=1e-4)
        for (name, _), actual, target in zip(model.named_parameters(), gradients, reference, strict=True):
            self.assertLessEqual(relative_error(actual, target), 0.05, name)

        options.update(fuse_packed_qkv_bias_gradient=False, fuse_smolgen_projection=True)
        loss, gradients = evaluate(tuned_training_forward(model, 256, **options))
        torch.testing.assert_close(loss, expected, rtol=1e-3, atol=1e-4)
        for (name, _), actual, target in zip(model.named_parameters(), gradients, reference, strict=True):
            self.assertLessEqual(relative_error(actual, target), 0.05, name)

    def test_fused_loss_and_gradients(self):
        from rshogi_dl.loss import policy_value_loss
        from rshogi_dl.trainer import _transfer
        from .test_model_loss_compile import make_batch

        torch.manual_seed(13)
        batch = _transfer(make_batch(11, [True, True, True], 8), torch.device("cuda"))

        def evaluate(model, forward, bf16):
            with torch.autocast("cuda", dtype=torch.bfloat16, enabled=bf16):
                loss = policy_value_loss(*forward(batch.tokens), batch).total
            return loss.detach(), torch.autograd.grad(loss, tuple(model.parameters()))

        torch.compiler.reset()
        config = replace(TEST_CONFIG, width=128, heads=2, ffn_width=256, packed_qkv=True, nested_blocks=2,
                         rotary_position_2d=True, gated_attention=True, qk_norm=True)
        explicit = SquareTransformer(config).cuda()
        sdpa = SquareTransformer(config, attention_backend="sdpa").cuda()
        sdpa.load_state_dict(explicit.state_dict())
        _, reference = evaluate(explicit, explicit, False)
        expected, eager = evaluate(sdpa, sdpa, True)
        tuned = tuned_training_forward(
            sdpa, 3, fused_norm=True, cast_norm=True, compile_attention=True, compile_ffn=True,
            fuse_ffn_residual_norm=True, fuse_ffn_residual_norm_backward=True, fuse_final_residual_norm=True,
            fuse_packed_attention=True, fuse_packed_attention_backward=True,
            tile_packed_attention_forward=True, tile_packed_attention_backward=True,
        )
        loss, grads = evaluate(sdpa, tuned, True)
        torch.testing.assert_close(loss, expected, rtol=1e-3, atol=1e-4)
        for (name, _), actual, native, target in zip(sdpa.named_parameters(), grads, eager, reference, strict=True):
            self.assertLessEqual(relative_error(actual, target), 1.5 * relative_error(native, target) + 0.01, name)
