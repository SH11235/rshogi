# /// script
# requires-python = ">=3.10"
# dependencies = ["onnx>=1.17,<2"]
# ///
"""基本入力の全要素を使うテスト用 ONNX を生成する。"""

import argparse
from pathlib import Path

import onnx
from onnx import TensorProto, helper


def make_model() -> onnx.ModelProto:
    board_channels, hand_channels = 62, 57
    policy_size = 2187
    element_count = (board_channels + hand_channels) * 81
    groups = (element_count + policy_size - 1) // policy_size
    float_type, int_type = TensorProto.FLOAT, TensorProto.INT64
    tensor, info, node = helper.make_tensor, helper.make_tensor_value_info, helper.make_node

    initializers = [
        tensor("start", float_type, [], [1]),
        tensor("limit", float_type, [], [element_count + 1]),
        tensor("step", float_type, [], [1]),
        tensor("value_scale", float_type, [], [2**26]),
        tensor("sum_axis", int_type, [1], [1]),
        tensor("policy_padding", int_type, [4], [0, 0, 0, groups * policy_size - element_count]),
        tensor("policy_shape", int_type, [3], [0, groups, policy_size]),
    ]
    nodes = [
        node("Flatten", ["input1"], ["board"]),
        node("Flatten", ["input2"], ["hand"]),
        node("Concat", ["board", "hand"], ["planes"], axis=1),
        node("Range", ["start", "limit", "step"], ["weights"]),
        node("Mul", ["planes", "weights"], ["weighted"]),
        node("ReduceSum", ["weighted", "sum_axis"], ["sum"], keepdims=1),
        node("Div", ["sum", "value_scale"], ["output_value"]),
        node("Pad", ["weighted", "policy_padding"], ["padded"]),
        node("Reshape", ["padded", "policy_shape"], ["grouped"]),
        node("ReduceSum", ["grouped", "sum_axis"], ["output_policy"], keepdims=0),
    ]
    graph = helper.make_graph(
        nodes,
        "weighted_basic_planes",
        [
            info("input1", float_type, ["batch", board_channels, 9, 9]),
            info("input2", float_type, ["batch", hand_channels, 9, 9]),
        ],
        [
            info("output_policy", float_type, ["batch", policy_size]),
            info("output_value", float_type, ["batch", 1]),
        ],
        initializers,
    )
    return helper.make_model(graph, opset_imports=[helper.make_opsetid("", 13)], ir_version=8)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output_dir", type=Path)
    args = parser.parse_args()

    model = make_model()
    onnx.checker.check_model(model)
    onnx.save(model, args.output_dir / "basic-planes.onnx")


if __name__ == "__main__":
    main()
