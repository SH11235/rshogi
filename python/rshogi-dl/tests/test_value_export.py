"""値だけの ONNX と通常の ONNX の比較。"""

from dataclasses import replace
from pathlib import Path
import subprocess
import unittest

import numpy as np
import onnx
import onnxruntime
import torch

from rshogi_dl import export
from rshogi_dl.contract import CPU_PARITY_ATOL, TOKEN_COUNT
from rshogi_dl.model import TEST_CONFIG, SquareTransformer

from .support import artifact_tempdir, env_binary
from .test_token_feature_model import _fixture_tokens, _perturb_features, _rows


def _values(data, inputs):
    options = onnxruntime.SessionOptions()
    options.intra_op_num_threads = 1
    session = onnxruntime.InferenceSession(data, options, providers=["CPUExecutionProvider"])
    return session.run(["output_value"], {"tokens": inputs.numpy()})[0]


class ValueExportTest(unittest.TestCase):
    def test_cpu_parity(self):
        tokens, plies = _fixture_tokens()
        self.assertEqual(len(tokens[:, -1].unique()), 2)
        for options in (
            {}, dict(smolgen=True),
            dict(smolgen=True, smolgen_shared_projection=True, smolgen_norm=True),
            dict(smolgen=True, rotary_position_2d=True, qk_norm=True, relative_position_bias=True,
                 gated_attention=True, norm_placement="post", ffn_activation="swiglu", hl_gauss=True),
            dict(packed_qkv=True, norm="rmsnorm", qk_norm=True, linear_bias=False),
            dict(hand_token_pool=True, ffn_only_layers=(1,)),
            dict(position_features=True, attack_features=True, move_geometry_bias=True),
            dict(value_mean_readout=True), dict(value_square_channels=3, whole_board_channels=4),
            dict(ffn_depthwise_conv_kernel=3), dict(nested_blocks=2), dict(layers=8, loop_steps=2),
            dict(residual_conv_blocks=2),
        ):
            with self.subTest(options=options):
                torch.manual_seed(42)
                config = replace(TEST_CONFIG, **options)
                model = SquareTransformer(config).eval()
                _perturb_features(model)
                with torch.no_grad():
                    for name, weight in model.named_parameters():
                        if name.endswith(("smolgen.project.weight", "smolgen_projection.weight",
                                          "relative_position_bias_table", "board_conv_weight")):
                            weight.normal_(std=0.2)
                inputs = _rows(tokens, plies, config) if config.attack_features or config.position_features else tokens
                full = export.onnx_bytes(model)
                data = export.onnx_bytes(model, value_only=True)
                graph = onnx.load_from_string(data).graph
                self.assertEqual([out.name for out in graph.output], ["output_value"])
                self.assertFalse(any("policy" in node.name for node in graph.node))
                self.assertFalse(any("policy" in w.name for w in graph.initializer))
                np.testing.assert_allclose(_values(data, inputs), _values(full, inputs),
                                           atol=CPU_PARITY_ATOL, rtol=0)

    def test_fused_packed_attention(self):
        config = replace(TEST_CONFIG, packed_qkv=True, qk_norm=True, smolgen=True,
                         smolgen_shared_projection=True, rotary_position_2d=True)
        model = SquareTransformer(config)
        torch.nn.init.normal_(model.smolgen_projection.weight, std=0.2)
        tokens, _ = _fixture_tokens()
        fused = export.onnx_bytes(model, value_only=True, ort_fusion=True)
        np.testing.assert_allclose(_values(fused, tokens), _values(export.onnx_bytes(model), tokens),
                                   atol=CPU_PARITY_ATOL, rtol=0)

    def test_query_and_projection_shapes(self):
        for shared, mean in ((False, False), (True, False), (True, True)):
            config = replace(TEST_CONFIG, smolgen=True, smolgen_shared_projection=shared, value_mean_readout=mean)
            model = SquareTransformer(config)
            data = export.onnx_bytes(model, value_only=True)
            graph = onnx.load_from_string(data).graph
            shapes = {v.name: [d.dim_value for d in v.type.tensor_type.shape.dim] for v in graph.value_info}
            scores = [shapes[n.input[0]][-2:] for n in graph.node if n.op_type == "Softmax"]
            queries = TOKEN_COUNT if mean else 1
            self.assertEqual(scores, [[TOKEN_COUNT, TOKEN_COUNT], [queries, TOKEN_COUNT]])
            self.assertIn([config.smolgen_codes, queries * TOKEN_COUNT], [list(w.dims) for w in graph.initializer])

    def test_removing_the_policy_output_alone_is_insufficient(self):
        proto = onnx.load_from_string(export.onnx_bytes(SquareTransformer(TEST_CONFIG)))
        del proto.graph.output[0]
        onnx.helper.set_model_props(proto, export.expected_metadata(TEST_CONFIG, value_only=True))
        with self.assertRaisesRegex(export.ExportError, "outside the value graph"):
            export.verify_onnx_bytes(proto.SerializeToString(), TEST_CONFIG, value_only=True)

    def test_value_output_requires_sigmoid(self):
        model = SquareTransformer(replace(TEST_CONFIG, gated_attention=True))
        torch.nn.init.zeros_(model.value_head[-1].weight)
        torch.nn.init.constant_(model.value_head[-1].bias, 0.5)
        proto = onnx.load_from_string(export.onnx_bytes(model, value_only=True))
        output = next(node for node in proto.graph.node if "output_value" in node.output)
        self.assertEqual(output.op_type, "Sigmoid")
        output.op_type = "Identity"
        with self.assertRaisesRegex(export.ExportError, "Sigmoid"):
            export.verify_onnx_bytes(proto.SerializeToString(), model.config, value_only=True)

    def test_fused_hl_gauss_value(self):
        model = SquareTransformer(replace(TEST_CONFIG, hl_gauss=True))
        export.onnx_bytes(model, value_only=True, ort_fusion=True)

    def test_unused_initializer(self):
        model = SquareTransformer(TEST_CONFIG)
        proto = onnx.load_from_string(export.onnx_bytes(model, value_only=True))
        proto.graph.initializer.append(onnx.helper.make_tensor("unused", onnx.TensorProto.FLOAT, [1], [0.0]))
        with self.assertRaisesRegex(export.ExportError, "unused initializer"):
            export.verify_onnx_bytes(proto.SerializeToString(), TEST_CONFIG, value_only=True)

    def test_value_only_rejects_unused_sparse_initializer(self):
        proto = onnx.load_from_string(export.onnx_bytes(SquareTransformer(TEST_CONFIG), value_only=True))
        values = onnx.helper.make_tensor("sparse", onnx.TensorProto.FLOAT, [1], [1.0])
        indices = onnx.helper.make_tensor("indices", onnx.TensorProto.INT64, [1], [0])
        proto.graph.sparse_initializer.append(onnx.helper.make_sparse_tensor(values, indices, [2]))
        with self.assertRaisesRegex(export.ExportError, "unused initializer: sparse"):
            export.verify_onnx_bytes(proto.SerializeToString(), TEST_CONFIG, value_only=True)

    def test_value_only_accepts_used_sparse_initializer(self):
        proto = onnx.load_from_string(export.onnx_bytes(SquareTransformer(TEST_CONFIG), value_only=True))
        graph = proto.graph
        dense = next(tensor for tensor in graph.initializer if tensor.dims)
        flat = onnx.numpy_helper.to_array(dense).ravel()
        indices = np.flatnonzero(flat).astype(np.int64)
        values = onnx.numpy_helper.from_array(flat[indices], dense.name)
        graph.sparse_initializer.append(onnx.helper.make_sparse_tensor(
            values, onnx.numpy_helper.from_array(indices), dense.dims
        ))
        graph.initializer.remove(dense)
        export.verify_onnx_bytes(proto.SerializeToString(), TEST_CONFIG, value_only=True)

    def test_contract(self):
        model = SquareTransformer(TEST_CONFIG)
        data = export.onnx_bytes(model, value_only=True, ort_fusion=True)
        with self.assertRaises(export.ExportError):
            export.verify_onnx_bytes(data, TEST_CONFIG, ort_fusion=True)
        with self.assertRaises(export.ExportError):
            export.verify_onnx_bytes(export.onnx_bytes(model), TEST_CONFIG, value_only=True)
        proto = onnx.load_from_string(data)
        metadata = {prop.key: prop.value for prop in proto.metadata_props}
        self.assertEqual(metadata.pop("rshogi.value_only"), "true")
        self.assertNotIn("rshogi.policy_format", metadata)
        onnx.helper.set_model_props(proto, metadata)
        with self.assertRaisesRegex(export.ExportError, "metadata"):
            export.verify_onnx_bytes(proto.SerializeToString(), TEST_CONFIG, value_only=True, ort_fusion=True)

    def test_rescore_psv(self):
        binary = env_binary(self, "RSHOGI_RESCORE_BIN")
        fixture = Path(__file__).resolve().parents[3] / "crates/tools/tests/fixtures/psv_to_hcpe3_sample.psv"
        for features in (False, True):
            with self.subTest(features=features), artifact_tempdir() as directory:
                root = Path(directory)
                source = root / "input.psv"
                source.write_bytes(fixture.read_bytes()[:3 * 40])
                torch.manual_seed(23)
                model = SquareTransformer(replace(TEST_CONFIG, position_features=features, attack_features=features))
                full = export.export_onnx(model, root / "full.onnx")
                value = export.export_onnx(model, root / "value.onnx", value_only=True)

                def run(path, output, *extra):
                    return subprocess.run([
                        binary, "--dlshogi-onnx-model", path,
                        "--input", source, "--output-dir", root / output,
                        "--onnx-gpu-id=-1", "--onnx-batch-size", "2", *extra,
                    ], capture_output=True, text=True, timeout=30)

                for path in (full, value):
                    result = run(path, path.stem)
                    self.assertEqual(result.returncode, 0, result.stderr)
                rows = (root / "value" / source.name).read_bytes()
                self.assertEqual(len(rows), 3 * 40)
                self.assertEqual(rows, (root / "full" / source.name).read_bytes())
                result = run(value, "expand", "--expand-output-dir", root / "children")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("output_policy", result.stderr)
                proto = onnx.load(value)
                proto.metadata_props.add(key="rshogi.policy_format", value="direction-destination-2187-v1")
                bad = root / "bad.onnx"
                onnx.save(proto, bad)
                result = run(bad, "conflict")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("rshogi.policy_format", result.stderr)
