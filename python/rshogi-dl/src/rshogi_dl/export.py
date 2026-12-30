"""checkpoint を engine 用の ONNX に書き出す。

``python -m rshogi_dl.export --checkpoint CKPT --output OUT.onnx``
"""

from __future__ import annotations

import argparse
from dataclasses import replace
import io
import json
import sys
from pathlib import Path

import numpy as np
import onnx
import onnxruntime
import torch

from ._residual_conv import fold_batch_norm
from ._value_export import ValueExport
from .checkpoint import CheckpointError, load_checkpoint
from .contract import (
    ARCHITECTURE,
    CONTEXT_BLACK_TO_MOVE,
    METADATA_ARCHITECTURE,
    METADATA_INPUT_FORMAT,
    METADATA_MODEL_CONFIG,
    METADATA_POLICY_FORMAT,
    METADATA_TRAINING_STATUS,
    METADATA_VALUE_FORMAT,
    METADATA_VALUE_ONLY,
    ONNX_INPUT_NAME,
    ONNX_OPSET,
    ONNX_POLICY_NAME,
    ONNX_VALUE_NAME,
    POLICY_FORMAT,
    POLICY_SIZE,
    TOKEN_COUNT,
    TOKEN_ID_RANGES,
    TRAINING_STATUS,
    VALUE_FORMAT,
)
from . import token_features
from .model import AUXILIARY_HEADS, ExportModule, ModelConfig, SquareTransformer
from .paths import ArtifactPathError, resolve_new_artifact


class ExportError(RuntimeError):
    """書き出した ONNX が契約を満たさない。"""


def expected_metadata(config: ModelConfig, *, value_only: bool = False) -> dict[str, str]:
    """ONNX に記録する metadata。"""
    inference_config = config.to_dict()
    for name in ("soft_policy_head", *AUXILIARY_HEADS):
        inference_config.pop(name, None)
    if config.residual_conv_blocks and not (config.from_to_policy or config.policy_hidden_layer):
        inference_config.pop("dense_activation", None)
    return {
        METADATA_INPUT_FORMAT: config.input_format,
        **({METADATA_VALUE_ONLY: "true"} if value_only else {METADATA_POLICY_FORMAT: POLICY_FORMAT}),
        METADATA_VALUE_FORMAT: VALUE_FORMAT,
        METADATA_ARCHITECTURE: ARCHITECTURE,
        METADATA_MODEL_CONFIG: json.dumps(inference_config, sort_keys=True),
        METADATA_TRAINING_STATUS: TRAINING_STATUS,
    }


def _example_tokens(batch_size: int) -> torch.Tensor:
    row = [low for low, _ in TOKEN_ID_RANGES]
    assert row[-1] == CONTEXT_BLACK_TO_MOVE
    return torch.tensor([row] * batch_size, dtype=torch.int64)


def example_inputs(config: ModelConfig, batch_size: int) -> torch.Tensor:
    """ONNX の入力例。stm-tokens-v2 は engine と同じ u8 の行。"""
    tokens = _example_tokens(batch_size)
    if not (config.attack_features or config.position_features):
        return tokens
    context = None
    if config.position_features:
        context = token_features.context_columns(tokens, torch.ones(batch_size, dtype=torch.int64))
    return token_features.encode_rows(tokens, context, attacks=config.attack_features)


def _declared_shape(value_info: onnx.ValueInfoProto) -> list[int | str]:
    shape: list[int | str] = []
    for dim in value_info.type.tensor_type.shape.dim:
        if dim.HasField("dim_value"):
            shape.append(dim.dim_value)
        elif dim.dim_param:
            shape.append(dim.dim_param)
        else:
            raise ExportError(f"{value_info.name}: dimension without value or name")
    return shape


def _check_tensor(
    value_info: onnx.ValueInfoProto, name: str, elem_type: int, trailing: int
) -> None:
    if value_info.name != name:
        raise ExportError(f"expected tensor {name!r}, got {value_info.name!r}")
    if value_info.type.tensor_type.elem_type != elem_type:
        raise ExportError(f"{name}: unexpected element type")
    shape = _declared_shape(value_info)
    if len(shape) != 2 or not isinstance(shape[0], str) or shape[1] != trailing:
        raise ExportError(f"{name}: expected shape [dynamic batch, {trailing}], got {shape}")


def verify_onnx_bytes(
    data: bytes, config: ModelConfig, *, ort_fusion: bool = False, value_only: bool = False
) -> None:
    """ONNX の graph・metadata・動的 batch を検査する。合わなければ :class:`ExportError`。"""
    model = onnx.load_from_string(data)
    if value_only and model.graph.sparse_initializer:
        raise ExportError("sparse initializer is not supported in the value graph")
    onnx.checker.check_model(model)

    opsets = {entry.domain: entry.version for entry in model.opset_import}
    if opsets.get("", opsets.get("ai.onnx")) != ONNX_OPSET:
        raise ExportError(f"expected opset {ONNX_OPSET}, got {opsets}")

    graph = model.graph
    initializers = {initializer.name for initializer in graph.initializer}
    inputs = [value for value in graph.input if value.name not in initializers]
    if value_only:
        if len(inputs) != 1 or len(graph.output) != 1:
            raise ExportError("expected exactly one input and one value output")
    elif len(inputs) != 1 or len(graph.output) != 2:
        raise ExportError("expected exactly one input and two outputs")
    if config.attack_features or config.position_features:
        _check_tensor(inputs[0], ONNX_INPUT_NAME, onnx.TensorProto.UINT8, config.row_width)
    else:
        _check_tensor(inputs[0], ONNX_INPUT_NAME, onnx.TensorProto.INT64, TOKEN_COUNT)
    if not value_only:
        _check_tensor(graph.output[0], ONNX_POLICY_NAME, onnx.TensorProto.FLOAT, POLICY_SIZE)
    _check_tensor(graph.output[-1], ONNX_VALUE_NAME, onnx.TensorProto.FLOAT, 1)

    if value_only:
        needed = {ONNX_VALUE_NAME}
        for node in reversed(graph.node):
            if needed.isdisjoint(node.output):
                raise ExportError(f"operator outside the value graph: {node.name}")
            needed.update(node.input)
        output_node = next((node for node in reversed(graph.node) if ONNX_VALUE_NAME in node.output), None)
        if output_node is None or output_node.op_type != "Sigmoid":
            raise ExportError(f"{ONNX_VALUE_NAME} must be produced by Sigmoid")
        unused = initializers - needed
        if unused:
            raise ExportError(f"unused initializer: {min(unused)}")

    if model.functions:
        raise ExportError("model-local functions are not expected")
    op_counts: dict[str, int] = {}
    for node in graph.node:
        if node.domain == "com.microsoft" and ort_fusion:
            if opsets.get(node.domain) != 1 or node.op_type not in {
                "BiasGelu",
                "Gelu",
                "SkipLayerNormalization",
            }:
                raise ExportError(f"unsupported ORT fusion: {node.op_type}")
        elif node.domain not in ("", "ai.onnx"):
            raise ExportError(f"non-standard operator domain: {node.domain}")
        op_counts[node.op_type] = op_counts.get(node.op_type, 0) + 1
    convolutions = {op: count for op, count in op_counts.items() if "Conv" in op}
    depth = 4 + config.loop_steps * 4 if config.loop_steps else config.layers
    depth *= config.nested_blocks or 1
    attention_count = depth - len(config.ffn_only_layers)
    softmax_count = attention_count + int(config.hl_gauss)
    convolution_count = (depth if config.ffn_depthwise_conv_kernel else 0) + int(bool(config.input_conv_kernel))
    if config.residual_conv_blocks:
        convolution_count += 2 * config.residual_conv_blocks + 1
        if op_counts.get("BatchNormalization"):
            raise ExportError("BatchNormalization must be folded before export")
    expected_convolutions = {"Conv": convolution_count} if convolution_count else {}
    if convolutions != expected_convolutions:
        raise ExportError(f"expected convolution operators {expected_convolutions}, got {convolutions}")
    # attention が融合 op や定数に畳まれず、層ごとの Softmax と QK^T・重み×V の MatMul として
    # graph に残っていることを確かめる。
    if op_counts.get("Softmax", 0) != softmax_count:
        raise ExportError(f"expected {softmax_count} Softmax nodes, got {op_counts.get('Softmax', 0)}")
    if op_counts.get("MatMul", 0) < 2 * attention_count:
        raise ExportError("attention MatMul nodes are missing")

    metadata = {entry.key: entry.value for entry in model.metadata_props}
    if metadata != expected_metadata(config, value_only=value_only):
        raise ExportError(f"unexpected metadata: {metadata}")

    options = onnxruntime.SessionOptions()
    options.intra_op_num_threads = 1
    session = onnxruntime.InferenceSession(data, options, providers=["CPUExecutionProvider"])
    # export 時の例は batch 2。別の batch で実行して batch 軸が固定されていないことを確かめる。
    for batch_size in (1, 3):
        tokens = example_inputs(config, batch_size).numpy()
        outputs = session.run(None, {ONNX_INPUT_NAME: tokens})
        value = outputs[-1]
        if not value_only:
            policy = outputs[0]
            if policy.shape != (batch_size, POLICY_SIZE) or policy.dtype != np.float32:
                raise ExportError(f"unexpected policy output: {policy.shape} {policy.dtype}")
        if value.shape != (batch_size, 1) or value.dtype != np.float32:
            raise ExportError(f"unexpected value output: {value.shape} {value.dtype}")
        if not all(np.isfinite(output).all() for output in outputs):
            raise ExportError("non-finite output")
        if (value < 0.0).any() or (value > 1.0).any():
            raise ExportError("value output is outside [0, 1]")


def _fuse_for_ort(model: onnx.ModelProto, config: ModelConfig, *, value_only: bool) -> onnx.ModelProto:
    from onnxruntime.transformers.optimizer import optimize_model

    options = None
    if value_only and config.qk_norm:
        from onnxruntime.transformers.fusion_options import FusionOptions

        # Q・K の二乗を Mul で表した graph は簡易 LayerNorm の融合で誤認される。
        options = FusionOptions("vit")
        options.enable_layer_norm = False
    fused = optimize_model(
        model, model_type="vit", num_heads=config.heads, hidden_size=config.width, opt_level=0,
        optimization_options=options,
    ).model
    if any(node.domain == "com.microsoft" for node in fused.graph.node) and not any(
        entry.domain == "com.microsoft" for entry in fused.opset_import
    ):
        fused.opset_import.append(onnx.helper.make_opsetid("com.microsoft", 1))
    return fused


def onnx_bytes(model: SquareTransformer, *, ort_fusion: bool = False, value_only: bool = False) -> bytes:
    """model を metadata 付きの ONNX に変換し、検査済みの bytes を返す。"""
    if ort_fusion and model.config.norm == "rmsnorm":
        raise ExportError("--ort-fusion does not support rmsnorm")
    if model.config.residual_conv_blocks:
        model = fold_batch_norm(model)
    wrapper = (ValueExport(model) if value_only else ExportModule(model)).eval()
    outputs = [ONNX_VALUE_NAME] if value_only else [ONNX_POLICY_NAME, ONNX_VALUE_NAME]
    buffer = io.BytesIO()
    with torch.no_grad():
        torch.onnx.export(
            wrapper,
            (example_inputs(model.config, 2),),
            buffer,
            dynamo=False,
            opset_version=ONNX_OPSET,
            input_names=[ONNX_INPUT_NAME],
            output_names=outputs,
            dynamic_axes={name: {0: "batch"} for name in (ONNX_INPUT_NAME, *outputs)},
        )
    exported = onnx.shape_inference.infer_shapes(onnx.load_from_string(buffer.getvalue()))
    onnx.helper.set_model_props(exported, expected_metadata(model.config, value_only=value_only))
    if ort_fusion:
        exported = _fuse_for_ort(exported, model.config, value_only=value_only)
    data = exported.SerializeToString()
    verify_onnx_bytes(data, model.config, ort_fusion=ort_fusion, value_only=value_only)
    return data


def export_onnx(
    model: SquareTransformer, output_path: str | Path, *, ort_fusion: bool = False, value_only: bool = False
) -> Path:
    """検査を通った ONNX だけを新規 file に書く。既存 file は上書きしない。"""
    resolved = resolve_new_artifact(output_path)
    if resolved.suffix != ".onnx":
        raise ArtifactPathError("output file name must end with .onnx")
    data = onnx_bytes(model, ort_fusion=ort_fusion, value_only=value_only)
    resolved.parent.mkdir(parents=True, exist_ok=True)
    with open(resolved, "xb") as stream:
        stream.write(data)
    return resolved


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m rshogi_dl.export",
        description="checkpoint を ONNX (opset 18, 動的 batch) に書き出す。",
    )
    parser.add_argument("--value-only", action="store_true", help="リスコア用に output_value だけを書き出す")
    parser.add_argument("--loop-steps", type=int, help="学習した反復回数以下で出口を選ぶ")
    parser.add_argument("--checkpoint", required=True, help="smoke が保存した checkpoint")
    parser.add_argument(
        "--ort-fusion", action="store_true", help="ONNX Runtime 向けの演算融合を適用する"
    )
    parser.add_argument(
        "--output",
        required=True,
        help="新規に作る .onnx の絶対 path。$SHOGI_DATA/dl/transformer-v1-validation/ か "
        "$SHOGI_DATA/runs/rshogi-dl/ の下",
    )
    args = parser.parse_args(argv)
    try:
        # checkpoint の読み込みより先に出力先を確かめる。
        resolve_new_artifact(args.output)
        checkpoint = load_checkpoint(args.checkpoint)
        if args.loop_steps is not None:
            config = checkpoint.model.config
            if not 1 <= args.loop_steps <= config.loop_steps:
                raise ExportError("loop steps must be between 1 and the trained step count")
            checkpoint.model.config = replace(config, loop_steps=args.loop_steps)
        output = export_onnx(checkpoint.model, args.output, ort_fusion=args.ort_fusion, value_only=args.value_only)
    except (ArtifactPathError, CheckpointError, ExportError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    print(output)
    return 0


if __name__ == "__main__":
    sys.exit(main())
