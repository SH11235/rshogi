# /// script
# requires-python = ">=3.10"
# dependencies = ["onnx>=1.17,<2"]
# ///
"""基本形式の ONNX に uint8 の入力と持駒・王手 plane の展開を追加する。

--packed では、二値の plane を 1 要素 1 bit に詰めた uint8 の入力にし、ビットの展開も前置する。
"""

import argparse
from pathlib import Path

import onnx
from onnx import TensorProto, helper


BOARD_CHANNELS = 62
HAND_CHANNELS = 57
BOARD_BITS = BOARD_CHANNELS * 81
PACKED1_BYTES = (BOARD_BITS + 7) // 8
PACKED2_BYTES = (HAND_CHANNELS + 7) // 8


def _check_source(model: onnx.ModelProto, min_opset: int, added: set[str]) -> dict:
    if model.ir_version < 4:
        raise ValueError("the model requires ONNX IR version >= 4 to use a shape initializer")
    graph = model.graph
    if not any(
        opset.domain == "" and opset.version >= min_opset for opset in model.opset_import
    ):
        raise ValueError(f"the model requires the default ONNX opset >= {min_opset}")
    inputs = {entry.name: entry for entry in graph.input}
    if set(inputs) != {"input1", "input2"}:
        raise ValueError("expected only input1 and input2")
    for name, channels in (("input1", BOARD_CHANNELS), ("input2", HAND_CHANNELS)):
        tensor = inputs[name].type.tensor_type
        dims = tensor.shape.dim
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
    if names.intersection(added):
        raise ValueError("the graph already uses a reserved input or intermediate name")
    return inputs


def _prepend(graph: onnx.GraphProto, nodes: list[onnx.NodeProto]) -> None:
    for node in reversed(nodes):
        graph.node.insert(0, node)


def compact_basic(model: onnx.ModelProto) -> onnx.ModelProto:
    """元の演算と出力を維持し、入力名を input1_u8 / input2_u8 に変える。"""
    added = {"input1_u8", "input2_u8", "rshogi_input2_f32", "rshogi_expand_shape"}
    inputs = _check_source(model, 8, added)
    graph = model.graph
    for name, entry in inputs.items():
        entry.name = f"{name}_u8"
        entry.type.tensor_type.elem_type = TensorProto.UINT8
    dims = inputs["input2"].type.tensor_type.shape.dim
    dims[2].dim_value = 1
    dims[3].dim_value = 1
    # Expand は入力側の batch とチャネルをブロードキャスト規則で保つ。
    graph.initializer.append(
        helper.make_tensor("rshogi_expand_shape", TensorProto.INT64, [4], [1, 1, 9, 9])
    )
    _prepend(
        graph,
        [
            helper.make_node("Cast", ["input1_u8"], ["input1"], to=TensorProto.FLOAT),
            helper.make_node("Cast", ["input2_u8"], ["rshogi_input2_f32"], to=TensorProto.FLOAT),
            helper.make_node("Expand", ["rshogi_input2_f32", "rshogi_expand_shape"], ["input2"]),
        ],
    )
    return model


_PACKED_CONSTANTS = {
    "rshogi_bit_scales": (TensorProto.FLOAT, [8], [2.0**-bit for bit in range(8)]),
    "rshogi_half": (TensorProto.FLOAT, [], [0.5]),
    "rshogi_two": (TensorProto.FLOAT, [], [2.0]),
    "rshogi_input1_bytes_shape": (TensorProto.INT64, [3], [0, PACKED1_BYTES, 1]),
    "rshogi_input1_bits_shape": (TensorProto.INT64, [2], [0, PACKED1_BYTES * 8]),
    "rshogi_input1_shape": (TensorProto.INT64, [4], [0, BOARD_CHANNELS, 9, 9]),
    "rshogi_input2_bytes_shape": (TensorProto.INT64, [3], [0, PACKED2_BYTES, 1]),
    "rshogi_input2_bits_shape": (TensorProto.INT64, [2], [0, PACKED2_BYTES * 8]),
    "rshogi_input2_shape": (TensorProto.INT64, [4], [0, HAND_CHANNELS, 1, 1]),
    "rshogi_expand_shape": (TensorProto.INT64, [4], [1, 1, 9, 9]),
}


_SLICE_ENDS = {"input1": BOARD_BITS, "input2": HAND_CHANNELS}


def _default_opset(model: onnx.ModelProto) -> int:
    versions = [opset.version for opset in model.opset_import if opset.domain in ("", "ai.onnx")]
    return max(versions, default=0)


def _unpack_nodes(
    name: str, output: str, opset: int
) -> tuple[list[onnx.NodeProto], set[str], list[onnx.TensorProto]]:
    """{name}_packed の各バイトを LSB から 8 要素の 0/1 に展開し、output に書く。"""
    prefix = f"rshogi_{name}"

    def local(suffix: str) -> str:
        return f"{prefix}_{suffix}"

    node = helper.make_node
    # TensorRT の ONNX parser には BitShift が無いので、f32 の Floor で桁を取り出す。
    # 255 以下の整数と 2 の冪の積は FP16 でも丸めなしで表せる。
    nodes = [
        node("Cast", [f"{name}_packed"], [local("bytes")], to=TensorProto.FLOAT),
        node("Reshape", [local("bytes"), local("bytes_shape")], [local("column")]),
        node("Mul", [local("column"), "rshogi_bit_scales"], [local("scaled")]),
        node("Floor", [local("scaled")], [local("high")]),
        node("Mul", [local("high"), "rshogi_half"], [local("halved")]),
        node("Floor", [local("halved")], [local("higher")]),
        node("Mul", [local("higher"), "rshogi_two"], [local("doubled")]),
        node("Sub", [local("high"), local("doubled")], [local("bits")]),
        node("Reshape", [local("bits"), local("bits_shape")], [local("flat")]),
    ]
    end = _SLICE_ENDS[name]
    constants = []
    # Slice は opset 10 で範囲の指定が属性から入力に変わった。
    if opset >= 10:
        bounds = [local("slice_start"), local("slice_end"), local("slice_axis")]
        constants = [
            helper.make_tensor(bound, TensorProto.INT64, [1], [value])
            for bound, value in zip(bounds, (0, end, 1))
        ]
        nodes.append(node("Slice", [local("flat"), *bounds], [local("planes")]))
    else:
        nodes.append(
            node("Slice", [local("flat")], [local("planes")], starts=[0], ends=[end], axes=[1])
        )
    nodes.append(node("Reshape", [local("planes"), local("shape")], [output]))
    produced = {out for entry in nodes for out in entry.output}
    produced.update(constant.name for constant in constants)
    return nodes, produced, constants


def pack_basic(model: onnx.ModelProto) -> onnx.ModelProto:
    """元の演算と出力を維持し、入力をビット詰めの input1_packed / input2_packed に変える。

    input1_packed は盤上の 62 plane を plane・升の順に LSB から詰めた 628 バイト、
    input2_packed は持駒・王手の 57 plane を 1 plane 1 bit で詰めた 8 バイト。
    """
    opset = _default_opset(model)
    board_nodes, board_names, board_constants = _unpack_nodes("input1", "input1", opset)
    hand_nodes, hand_names, hand_constants = _unpack_nodes("input2", "rshogi_input2_hand", opset)
    added = (
        {"input1_packed", "input2_packed"}
        | set(_PACKED_CONSTANTS)
        | (board_names - {"input1"})
        | hand_names
    )
    inputs = _check_source(model, 8, added)
    graph = model.graph
    for name, size in (("input1", PACKED1_BYTES), ("input2", PACKED2_BYTES)):
        tensor = inputs[name].type.tensor_type
        inputs[name].name = f"{name}_packed"
        tensor.elem_type = TensorProto.UINT8
        batch = onnx.TensorShapeProto.Dimension()
        batch.CopyFrom(tensor.shape.dim[0])
        del tensor.shape.dim[:]
        tensor.shape.dim.append(batch)
        tensor.shape.dim.add().dim_value = size
    for name, (dtype, dims, values) in _PACKED_CONSTANTS.items():
        graph.initializer.append(helper.make_tensor(name, dtype, dims, values))
    graph.initializer.extend([*board_constants, *hand_constants])
    _prepend(
        graph,
        [
            *board_nodes,
            *hand_nodes,
            helper.make_node("Expand", ["rshogi_input2_hand", "rshogi_expand_shape"], ["input2"]),
        ],
    )
    return model


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--packed",
        action="store_true",
        help="1 局面 636 バイトのビット詰めの入力にする (input1_packed / input2_packed)",
    )
    args = parser.parse_args()
    if args.source.resolve() == args.output.resolve() or args.output.exists():
        parser.error("output must be a new file")
    convert = pack_basic if args.packed else compact_basic
    model = convert(onnx.load(args.source))
    onnx.checker.check_model(model)
    onnx.save(model, args.output)


if __name__ == "__main__":
    main()
