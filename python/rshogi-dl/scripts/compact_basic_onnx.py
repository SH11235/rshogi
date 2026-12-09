# /// script
# requires-python = ">=3.10"
# dependencies = ["onnx>=1.17,<2"]
# ///
"""基本形式の ONNX に uint8 の入力と持駒・王手 plane の展開を追加する。"""

import argparse
from pathlib import Path

import onnx
from onnx import TensorProto, helper


def compact_basic(model: onnx.ModelProto) -> onnx.ModelProto:
    """元の演算と出力を維持し、入力名を input1_u8 / input2_u8 に変える。"""
    if model.ir_version < 4:
        raise ValueError("the model requires ONNX IR version >= 4 to use a shape initializer")
    graph = model.graph
    if not any(
        opset.domain == "" and opset.version >= 8 for opset in model.opset_import
    ):
        raise ValueError("the model requires the default ONNX opset >= 8")
    inputs = {entry.name: entry for entry in graph.input}
    if set(inputs) != {"input1", "input2"}:
        raise ValueError("expected only input1 and input2")
    shapes = {name: entry.type.tensor_type.shape.dim for name, entry in inputs.items()}
    for name, channels in (("input1", 62), ("input2", 57)):
        tensor = inputs[name].type.tensor_type
        dims = shapes[name]
        if (
            tensor.elem_type != TensorProto.FLOAT
            or len(dims) != 4
            or [dim.dim_value for dim in dims[1:]] != [channels, 9, 9]
        ):
            raise ValueError(f"{name} must be float32 [batch,{channels},9,9]")

    initializers = {tensor.name for tensor in graph.initializer} | {
        tensor.values.name for tensor in graph.sparse_initializer
    }
    if initializers.intersection(inputs):
        raise ValueError("the two model inputs cannot be initializers")
    names = initializers | {
        info.name for info in (*graph.input, *graph.output, *graph.value_info)
    }
    names.update(name for node in graph.node for name in node.output)
    added = {"input1_u8", "input2_u8", "rshogi_input2_f32", "rshogi_expand_shape"}
    if names.intersection(added):
        raise ValueError("the graph already uses a reserved input or intermediate name")

    for name, entry in inputs.items():
        entry.name = f"{name}_u8"
        entry.type.tensor_type.elem_type = TensorProto.UINT8
    shapes["input2"][2].dim_value = 1
    shapes["input2"][3].dim_value = 1
    # Expand は入力側の batch とチャネルをブロードキャスト規則で保つ。
    graph.initializer.append(
        helper.make_tensor("rshogi_expand_shape", TensorProto.INT64, [4], [1, 1, 9, 9])
    )
    prefix = [
        helper.make_node("Cast", ["input1_u8"], ["input1"], to=TensorProto.FLOAT),
        helper.make_node("Cast", ["input2_u8"], ["rshogi_input2_f32"], to=TensorProto.FLOAT),
        helper.make_node("Expand", ["rshogi_input2_f32", "rshogi_expand_shape"], ["input2"]),
    ]
    for node in reversed(prefix):
        graph.node.insert(0, node)
    return model


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.source.resolve() == args.output.resolve() or args.output.exists():
        parser.error("output must be a new file")
    model = compact_basic(onnx.load(args.source))
    onnx.checker.check_model(model)
    onnx.save(model, args.output)


if __name__ == "__main__":
    main()
