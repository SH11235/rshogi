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
