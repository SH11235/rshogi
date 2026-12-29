from dataclasses import replace
from importlib.util import find_spec
import os
import unittest
from unittest import mock

import torch

from rshogi_dl._optimizers import MuonAdamW, _symmetric_shape
from rshogi_dl._residual_norm import compiled_residual_forward
from rshogi_dl._tuned_blocks import tuned_training_forward
from rshogi_dl.model import SelfAttention, SquareTransformer, TEST_CONFIG
from rshogi_dl.trainer import TrainerConfig, TrainingError, _resolved_execution, run_training

from . import test_model


COMBINED = dict(smolgen=True, gated_attention=True, rotary_position_2d=True,
                ffn_activation="swiglu", norm="rmsnorm", linear_bias=False, input_conv_kernel=3)
SHAPES = (
    {}, *test_model.EncoderOptionsTest.options, COMBINED,
    dict(ffn_only_layers=(0,)), dict(rotary_position_2d=True, gated_attention=True, qk_norm=True),
    dict(whole_board_channels=4, smolgen=True, smolgen_shared_projection=True, smolgen_norm=True,
         from_to_policy=True, value_mean_readout=True, residual_depth_scaling=True, weight_init="fan_avg"),
)


@torch.no_grad()
def randomize_projections(model):
    for attention in model._attentions():
        if attention.smolgen is not None and attention.smolgen.project is not None:
            attention.smolgen.project.weight.normal_(std=0.1)
    if model.smolgen_projection is not None:
        model.smolgen_projection.weight.normal_(std=0.1)


def graph_config(**options):
    return TrainerConfig(max_steps=1, batch_size=256, device="cuda", precision="bf16", fused_optimizer=True,
                         execution="cuda-graph-fused-norm", attention_backend="sdpa", **options)


class BlockExecutionTest(unittest.TestCase):
    @mock.patch("torch.compile", side_effect=lambda fn, **kwargs: fn)
    def test_outputs_and_gradients(self, compile_mock):
        torch.manual_seed(33)
        tokens = test_model.token_batch(13, 2)
        for options in SHAPES:
            model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, **options), attention_backend="sdpa")
            randomize_projections(model)

            def evaluate(forward):
                with torch.autocast("cpu", dtype=torch.bfloat16, enabled=amp):
                    outputs = forward(tokens)
                grads = torch.autograd.grad(sum(x.sum() for x in outputs), tuple(model.parameters()))
                return outputs, grads

            for amp in (False, True):
                expected, gradients = evaluate(model)
                for fused, cast in ((False, False), (True, False), (True, True)):
                    with self.subTest(options=options, autocast=amp, fused=fused, cast=cast):
                        forward = tuned_training_forward(model, 2, fused_norm=fused, cast_norm=cast,
                                                         compile_attention=True, compile_ffn=True)
                        actual, grads = evaluate(forward)
                        torch.testing.assert_close(actual, expected, rtol=0, atol=0)
                        torch.testing.assert_close(grads, gradients)

    def test_full_graph_with_nested_rms_and_gates(self):
        compile_fn = torch.compile

        def compile_eager(fn, **kwargs):
            self.assertTrue(kwargs["fullgraph"])
            return compile_fn(fn, fullgraph=True, dynamic=kwargs["dynamic"], backend="eager")

        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, nested_blocks=2, **COMBINED),
                                  attention_backend="sdpa")
        randomize_projections(model)
        tokens = test_model.token_batch(29, 2)
        with mock.patch("torch.compile", side_effect=compile_eager):
            forward = tuned_training_forward(model, 2, fused_norm=True, cast_norm=True,
                                             compile_attention=True, compile_ffn=True)
        for batch in (tokens, tokens[:1]):
            with torch.autocast("cpu", dtype=torch.bfloat16):
                torch.testing.assert_close(forward(batch), model(batch), rtol=0, atol=0)

    def test_inner_residual_and_first_attention_dtype(self):
        tokens = test_model.token_batch(17, 2)
        for depth in (0, 2):
            model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True, nested_blocks=depth))
            inputs, kernels, compiled = [], [], []

            def attention(layer, x):
                inputs.append(x.dtype)
                return layer(x)

            def kernel(x, update, weight, bias, eps, **kwargs):
                kernels.append(x.dtype)
                x = x + update
                y = torch.nn.functional.layer_norm(x, weight.shape, weight, bias, eps).bfloat16()
                return (x, y) if kwargs.get("return_residual", True) else y

            def compile_norm(fn, **kwargs):
                self.assertEqual(kwargs, dict(fullgraph=True, dynamic=True))

                def execute(x, *args):
                    compiled.append(x.dtype)
                    return fn(x, *args)

                return execute

            with (mock.patch.dict("sys.modules", {"rshogi_dl._ffn_residual_norm": mock.Mock(ffn_residual_norm=kernel)}),
                  mock.patch("torch.compile", side_effect=compile_norm), torch.autocast("cpu", dtype=torch.bfloat16)):
                forward = compiled_residual_forward(
                    model, run_attention=attention, cast_output=True, fuse_ffn_residual_norm=True,
                    fuse_attention_residual_norm=True, fuse_final_residual_norm=True,
                )
                forward(tokens)
            self.assertEqual(inputs, [torch.bfloat16] * 4 if depth else [torch.float32, torch.bfloat16])
            self.assertEqual(kernels, [torch.float32] * (2 if depth else 4))
            self.assertEqual(compiled, [torch.bfloat16] * (4 if depth else 0))

    def test_swiglu_residual_gradients(self):
        torch.manual_seed(46)
        tokens = test_model.token_batch(11, 2)

        def kernel(x, update, weight, bias, eps, *, fuse_backward, fp32_output):
            x = x + update
            y = torch.nn.functional.layer_norm(x, weight.shape, weight, bias, eps)
            return x, y if fp32_output else y.bfloat16()

        def evaluate(forward):
            with torch.autocast("cpu", dtype=torch.bfloat16):
                outputs = forward(tokens)
            return outputs, torch.autograd.grad(sum(x.sum() for x in outputs), tuple(model.parameters()))

        for indices in ((), (0,), (1,)):
            with self.subTest(ffn_only_layers=indices):
                model = SquareTransformer(replace(TEST_CONFIG, ffn_activation="swiglu", ffn_only_layers=indices))
                module = mock.Mock(ffn_residual_norm=kernel)
                with mock.patch.dict("sys.modules", {"rshogi_dl._ffn_residual_norm": module}):
                    forward = compiled_residual_forward(
                        model, cast_output=True, fuse_attention_residual_norm=True,
                        fuse_ffn_residual_norm=indices == (1,),
                    )
                torch.testing.assert_close(evaluate(forward), evaluate(model), rtol=0, atol=0)

    def test_nested_residual_kernel_validation(self):
        model = replace(TEST_CONFIG, width=128, packed_qkv=True, nested_blocks=2)
        with self.assertRaisesRegex(TrainingError, "fuse_attention_residual_norm.*nested_blocks.*BF16"):
            run_training("", "", "", model, graph_config(fuse_norm_cast=True, fuse_attention_residual_norm=True))
        for backward in (False, True):
            config = graph_config(fuse_ffn_residual_norm=True, fuse_ffn_residual_norm_backward=backward)
            with self.assertRaisesRegex(TrainingError, "fuse_ffn_residual_norm.*two outer layers"):
                run_training("", "", "", replace(model, layers=1), config)

    def test_post_norm_bf16_inductor(self):
        torch.manual_seed(19)
        config = replace(TEST_CONFIG, layers=4, norm_placement="post", weight_init="fan_avg",
                         residual_depth_scaling=True, packed_qkv=True)
        model = SquareTransformer(config, attention_backend="sdpa")
        # LayerNorm のリダクション順の差を除き、直前の残差和までを厳密に比較する。
        for block in model.blocks:
            block.attention_norm = block.ffn_norm = torch.nn.Identity()
        tokens = test_model.token_batch(31, 2)
        compile_fn = torch.compile
        graphs = []
        counts = []

        def backend(graph, inputs):
            graphs.append(graph)
            return torch._inductor.compile(graph, inputs)

        def compile_norm(fn, **kwargs):
            compiled = compile_fn(fn, backend=backend, **kwargs)

            def normalize(norm, residual, update):
                result = compiled(norm, residual, update)
                counts.append(len(graphs))
                torch.testing.assert_close(result, norm(residual + update))
                return result

            return normalize

        with mock.patch("torch.compile", side_effect=compile_norm):
            forward = compiled_residual_forward(model)
        with torch.autocast("cpu", dtype=torch.bfloat16):
            expected = model(tokens)
            actual = forward(tokens)
        self.assertEqual(len(graphs), 1)
        torch.testing.assert_close(actual, expected, rtol=0, atol=0)
        parameters = tuple(model.parameters())
        grads = torch.autograd.grad(sum(x.sum() for x in actual), parameters)
        reference = torch.autograd.grad(sum(x.sum() for x in expected), parameters)
        torch.testing.assert_close(grads, reference, rtol=0, atol=0)

        counts.clear()
        model = SquareTransformer(config, attention_backend="sdpa")
        with mock.patch("torch.compile", side_effect=compile_norm):
            forward = compiled_residual_forward(model)
        with torch.autocast("cpu", dtype=torch.bfloat16):
            forward(tokens)
        self.assertEqual(len(counts), 2 * config.layers)
        self.assertEqual(counts[1:], [counts[1]] * (len(counts) - 1))

    def test_rotate_packed(self):
        for qk_norm in (False, True):
            attention = SelfAttention(128, 4, qk_norm=qk_norm, rotary_position_2d=True).double()
            attention.pack_qkv()
            packed = attention.normalize_packed(attention.qkv(torch.randn(2, 96, 128, dtype=torch.double)))
            angles = attention.rotary_angles()
            q, k, v = (attention._split_heads(part) for part in packed.chunk(3, dim=-1))
            expected = [attention._rotate(x, angles.cos(), angles.sin()) for x in (q, k)] + [v]
            actual = [attention._split_heads(x) for x in attention.rotate_packed(packed).chunk(3, dim=-1)]
            torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10)

    @unittest.skipUnless(find_spec("triton"), "requires Triton to import the packed kernel")
    def test_packed_fallback(self):
        from rshogi_dl._packed_attention import packed_attention_forward

        for options in (dict(rotary_position_2d=True), dict(gated_attention=True),
                        dict(rotary_position_2d=True, gated_attention=True, qk_norm=True, linear_bias=False)):
            config = replace(TEST_CONFIG, width=128, packed_qkv=True, **options)
            layer = SquareTransformer(config).blocks[0].attention.double()
            x = torch.randn(2, 96, 128, dtype=torch.double, requires_grad=True)
            upstream = torch.randn_like(x)
            expected, actual = layer(x), packed_attention_forward(layer, x)
            torch.testing.assert_close(actual, expected, rtol=1e-8, atol=1e-10)
            parameters = (x, *layer.parameters())
            torch.testing.assert_close(torch.autograd.grad(actual, parameters, upstream),
                                       torch.autograd.grad(expected, parameters, upstream), rtol=1e-6, atol=1e-10)

    def test_nested_attention_width(self):
        model = replace(TEST_CONFIG, layers=6, width=384, heads=6, ffn_width=576, nested_blocks=2, packed_qkv=True)
        config = graph_config(fuse_packed_attention=True)
        with self.assertRaisesRegex(TrainingError, "head width of 32"):
            run_training("", "", "", replace(model, heads=12), config)
        with (mock.patch("torch.version.cuda", "enabled"),
              mock.patch("rshogi_dl.trainer.resolve_new_artifact", side_effect=FileExistsError),
              self.assertRaises(FileExistsError)):
            run_training("", "", "", model, config)

    def test_resolved_execution(self):
        model = replace(TEST_CONFIG, width=256, heads=8, packed_qkv=True, ffn_width=1024)
        config = graph_config(
            compile_attention=True, compile_ffn=True, fuse_norm_cast=True, fuse_packed_attention=True,
            fuse_packed_attention_backward=True, tile_packed_attention_backward=True, tile_packed_attention_forward=True,
            fuse_packed_qkv_bias_gradient=True, fuse_ffn_expand_bias_gradient=True,
            fuse_attention_residual_norm=True, fuse_ffn_residual_norm=True, fuse_final_residual_norm=True,
        )
        self.assertEqual(_resolved_execution(model, config, None), dict(
            attention="packed-kernel-bias-gradient", attention_compiled=True, ffn_compiled=True,
            ffn="bias-gradient-kernel", attention_residual_norm="kernel", ffn_residual_norm="kernel",
            final_residual_norm="kernel",
        ))
        for options in (dict(qk_norm=True), dict(ffn_only_layers=(1,))):
            self.assertEqual(_resolved_execution(replace(model, **options), config, None)["attention"], "packed-kernel")
        nested = replace(model, nested_blocks=2)
        for execution, path in (("cuda-graph", "native"), ("cuda-graph-fused-norm", "compiled")):
            result = _resolved_execution(nested, replace(graph_config(), execution=execution), None)
            self.assertEqual(result["inner_attention_residual_norm"], path)
            self.assertEqual(result["attention_residual_norm"], "native")
        post = _resolved_execution(replace(model, norm_placement="post"), graph_config(), None)
        self.assertEqual(post["ffn_residual_norm"], "compiled")
        self.assertEqual(post["final_residual_norm"], "native")

    def test_muon_counts(self):
        model = SquareTransformer(replace(TEST_CONFIG, packed_qkv=True))
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0, capturable=True, batched=True)
        result = _resolved_execution(model.config, graph_config(), optimizer)
        self.assertEqual(result["muon_matrices"], 8)
        self.assertEqual(result["muon_symmetric_matrices"], 0)
        self.assertTrue(_symmetric_shape((768, 256), 2))
        for shape, count in (((256, 257), 1), ((128, 256), 1), ((256, 256), 32768)):
            self.assertFalse(_symmetric_shape(shape, count))


def relative_error(actual, reference):
    return float((actual.float() - reference.float()).norm() / reference.float().norm().clamp_min(1e-24))


@unittest.skipUnless(os.environ.get("RSHOGI_DL_RUN_CUDA_TESTS") == "1", "requires an idle BF16 CUDA device")
class CudaBlockExecutionTest(unittest.TestCase):
    def test_attention_outputs_and_gradients(self):
        from rshogi_dl._packed_attention import packed_attention_forward

        torch.manual_seed(73)
        x = torch.randn(7, 96, 256, device="cuda", requires_grad=True)
        upstream = torch.randn_like(x, dtype=torch.bfloat16)

        def evaluate(layer, operation):
            with torch.autocast("cuda", dtype=torch.bfloat16):
                y = operation(layer, x)
            return (y, *torch.autograd.grad(y, (x, *layer.parameters()), upstream))

        for options in (dict(smolgen=True), dict(rotary_position_2d=True), dict(gated_attention=True),
                        dict(rotary_position_2d=True, gated_attention=True)):
            with self.subTest(options=options):
                torch.compiler.reset()
                config = replace(TEST_CONFIG, layers=1, width=256, heads=8, packed_qkv=True, **options)
                model = SquareTransformer(config).cuda()
                randomize_projections(model)
                layer = model.blocks[0].attention
                reference = evaluate(layer, SelfAttention.forward)
                layer.attention_backend = "sdpa"
                operations = [SelfAttention.forward]
                if not config.smolgen:
                    operations.append(packed_attention_forward)
                for operation in operations:
                    compiled = torch.compile(operation, fullgraph=True, dynamic=False, mode="max-autotune-no-cudagraphs")
                    for forward in (operation, compiled):
                        for actual, expected in zip(evaluate(layer, forward), reference, strict=True):
                            self.assertLessEqual(relative_error(actual, expected), 0.01)
                for name in options:
                    without = SquareTransformer(replace(config, **{name: False}), attention_backend="sdpa").cuda()
                    other = without.blocks[0].attention
                    other.load_state_dict(layer.state_dict(), strict=False)
                    self.assertGreater(relative_error(evaluate(other, SelfAttention.forward)[0], reference[0]), 0.05)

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

        post = dict(norm_placement="post", residual_depth_scaling=True, weight_init="fan_avg")
        for options in (*SHAPES, post, dict(post, smolgen=True, smolgen_shared_projection=True),
                        dict(ffn_activation="swiglu", ffn_only_layers=(0,))):
            with self.subTest(options=options):
                torch.compiler.reset()
                config = replace(TEST_CONFIG, width=128, heads=2 if options.get("nested_blocks") else 4,
                                 ffn_width=256, packed_qkv=True, **options)
                explicit = SquareTransformer(config).cuda()
                randomize_projections(explicit)
                sdpa = SquareTransformer(config, attention_backend="sdpa").cuda()
                sdpa.load_state_dict(explicit.state_dict())
                _, reference = evaluate(explicit, explicit, False)
                expected, eager = evaluate(sdpa, sdpa, True)
                kernel = config.norm == "layernorm" and config.norm_placement == "pre"
                packed = config.norm_placement == "pre" and not (config.smolgen or config.relative_position_bias)
                tuned = tuned_training_forward(
                    sdpa, 3, fused_norm=True, cast_norm=config.norm_placement == "pre", compile_attention=True, compile_ffn=True,
                    fuse_attention_residual_norm=kernel, fuse_ffn_residual_norm=kernel,
                    fuse_ffn_residual_norm_backward=kernel, fuse_final_residual_norm=kernel,
                    fuse_packed_attention=packed, fuse_packed_attention_backward=packed,
                    tile_packed_attention_forward=packed, tile_packed_attention_backward=packed,
                )
                loss, grads = evaluate(sdpa, tuned, True)
                torch.testing.assert_close(loss, expected, rtol=1e-3, atol=1e-4)
                self.assertLess(relative_error(torch.cat([g.flatten() for g in grads]),
                                               torch.cat([g.flatten() for g in eager])), 0.02)
                for (name, _), actual, native, target in zip(sdpa.named_parameters(), grads, eager, reference, strict=True):
                    self.assertLessEqual(relative_error(actual, target), 1.5 * relative_error(native, target) + 0.01, name)

    def test_muon_symmetric_count(self):
        config = replace(TEST_CONFIG, width=256, heads=8, ffn_width=512, packed_qkv=True)
        model = SquareTransformer(config).cuda()
        optimizer = MuonAdamW(model, lr=0.001, muon_lr=0.002, weight_decay=0, capturable=True,
                              batched=True, fuse_symmetric_polynomial=True)
        self.assertEqual(optimizer.matrix_counts(), (8, 8))
