from __future__ import annotations

import importlib.util
from pathlib import Path
import unittest

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper
import onnxruntime as ort

_SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'compact_basic_onnx.py'
_SPEC = importlib.util.spec_from_file_location('compact_basic_onnx', _SCRIPT)
compact_basic_onnx = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(compact_basic_onnx)


def _linear_model(opset: int) -> onnx.ModelProto:
    """全入力要素に別々の 2 の冪を掛けて足すので、1 bit のずれも出力に現れる。"""
    board, hand = 62 * 81, 57 * 81
    rng = np.random.default_rng(7)
    weights = np.ldexp(1.0, rng.integers(-20, 0, size=(board + hand, 3))).astype(np.float32)
    node = helper.make_node
    graph = helper.make_graph(
        [
            node('Flatten', ['input1'], ['board']),
            node('Flatten', ['input2'], ['hand']),
            node('Concat', ['board', 'hand'], ['planes'], axis=1),
            node('MatMul', ['planes', 'weights'], ['output_policy']),
            node('ReduceSum', ['output_policy'], ['output_value'], axes=[1], keepdims=1)
            if opset < 13
            else node('ReduceSum', ['output_policy', 'axis'], ['output_value'], keepdims=1),
        ],
        'linear_basic_planes',
        [
            helper.make_tensor_value_info('input1', TensorProto.FLOAT, ['batch', 62, 9, 9]),
            helper.make_tensor_value_info('input2', TensorProto.FLOAT, ['batch', 57, 9, 9]),
        ],
        [
            helper.make_tensor_value_info('output_policy', TensorProto.FLOAT, ['batch', 3]),
            helper.make_tensor_value_info('output_value', TensorProto.FLOAT, ['batch', 1]),
        ],
        [numpy_helper.from_array(weights, 'weights')]
        + ([helper.make_tensor('axis', TensorProto.INT64, [1], [1])] if opset >= 13 else []),
    )
    return helper.make_model(graph, opset_imports=[helper.make_opsetid('', opset)], ir_version=7)


def _run(model: onnx.ModelProto, feeds: dict[str, np.ndarray]) -> list[np.ndarray]:
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    session = ort.InferenceSession(
        model.SerializeToString(), options, providers=['CPUExecutionProvider']
    )
    return session.run(['output_policy', 'output_value'], feeds)


class PackBasicTest(unittest.TestCase):
    def test_bit_packed_inputs_reproduce_float_outputs_bit_for_bit(self):
        rows = 6
        rng = np.random.default_rng(3)
        density = np.linspace(0.0, 1.0, rows)[:, None, None, None]
        board = (rng.random((rows, 62, 9, 9)) < density).astype(np.float32)
        hand_bits = rng.random((rows, 57)) < np.linspace(1.0, 0.0, rows)[:, None]
        hand = np.broadcast_to(hand_bits[:, :, None, None], (rows, 57, 9, 9)).astype(np.float32)
        packed = {
            'input1_packed': np.packbits(
                board.reshape(rows, -1).astype(np.uint8), axis=1, bitorder='little'
            ),
            'input2_packed': np.packbits(hand_bits.astype(np.uint8), axis=1, bitorder='little'),
        }
        self.assertEqual(packed['input1_packed'].shape, (rows, 628))
        self.assertEqual(packed['input2_packed'].shape, (rows, 8))

        for opset in (9, 10, 13):
            with self.subTest(opset=opset):
                source = _linear_model(opset)
                expected = _run(source, {'input1': board, 'input2': hand})
                converted = compact_basic_onnx.pack_basic(_linear_model(opset))
                onnx.checker.check_model(converted, full_check=True)
                actual = _run(converted, packed)
                for want, got in zip(expected, actual):
                    np.testing.assert_array_equal(got.view(np.uint32), want.view(np.uint32))

    def test_bit_packed_conversion_rejects_reserved_names(self):
        model = _linear_model(13)
        model.graph.node[0].output[0] = 'rshogi_input1_bits'
        model.graph.node[2].input[0] = 'rshogi_input1_bits'
        with self.assertRaisesRegex(ValueError, 'reserved'):
            compact_basic_onnx.pack_basic(model)


if __name__ == '__main__':
    unittest.main()
