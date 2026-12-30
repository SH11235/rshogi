"""PSV の価値・方策教師を直接読み、必要に応じて HCPE3 の教師と混ぜる。"""

from concurrent.futures import Future
from contextlib import ExitStack, closing
from dataclasses import dataclass
from fractions import Fraction
from hashlib import sha256
from io import BufferedReader, RawIOBase
from itertools import islice
import json
import os
from pathlib import Path
import random
import re
import select
import subprocess
from struct import Struct
from sys import float_info, maxsize
from threading import Thread
from time import monotonic, sleep

import numpy as np

from . import hcpe3_stream
from .contract import (
    INPUT_FORMAT, MAX_LEGAL_LABELS, POLICY_FORMAT, TOKEN_COUNT, TOKEN_ID_RANGES, VALUE_FORMAT,
)
from .hcpe3_rows import Hcpe3RowsError, PackedPolicyFrame, _assemble, assemble_shards
from .paths import shogi_data_root
from .sharded import MAX_BATCH_SIZE, DatasetError, _append, _batch, _mark_without_game, _scratch, _signature


FORMAT = "rshogi-dl-psv-stream-v1"
_MAGIC = b"RSDLPS01"
_POLICY_MAGIC = b"RSDLPS02"
# 手数 (u16) を value の後ろに持つ行。古い行の識別子も読む。
_PLY_MAGIC = b"RSDLPS03"
_POLICY_PLY_MAGIC = b"RSDLPS04"
_DUMP_PUBLISHED = b"\x01"
_POLICY_HEADER = Struct(f"<{TOKEN_COUNT}sfHHH")
_POLICY_PLY_HEADER = Struct(f"<{TOKEN_COUNT}sfHHHH")
_PSV_RECORD_SIZE = 40
_ROW = np.dtype([("tokens", "u1", (TOKEN_COUNT,)), ("value", "<f4")])
_PLY_ROW = np.dtype([("tokens", "u1", (TOKEN_COUNT,)), ("value", "<f4"), ("ply", "<u2")])
_TOKEN_MINIMUM, _TOKEN_MAXIMUM = np.asarray(TOKEN_ID_RANGES, dtype=np.uint8).T
_MANIFEST_LIMIT = 1 << 20
_EXIT_TIMEOUT = 10
_DUMP_EXIT_TIMEOUT = 60


@dataclass(frozen=True)
class _Manifest:
    path: Path
    encoder: Path
    encoder_signature: tuple
    arguments: list[str]
    inputs: list[tuple[Path, tuple]]
    psv_records: int
    fraction: Fraction
    seed: int
    hcpe3: tuple | None
    content: str
    fingerprint: str
    policy: bool
    models: dict[Path, tuple]
    dump: Path | None


def _read_manifest(path):
    with Path(path).open("rb") as stream:
        raw = stream.read(_MANIFEST_LIMIT + 1)
    if len(raw) > _MANIFEST_LIMIT:
        raise DatasetError("input manifest is too large")
    return raw, json.loads(raw)


def is_psv_manifest(path):
    """ファイル入力が PSV 用 manifest か確認する。"""
    if not Path(path).is_file():
        return False
    try:
        _, config = _read_manifest(path)
    except (DatasetError, ValueError, OSError):
        if not Path(path).resolve().is_relative_to(shogi_data_root()):
            return False
        raise
    return type(config) is dict and config.get("format") == FORMAT


# 検査が通ったモデル（パスと sha256）。検査の後にファイルが変わっていないと確かめてから登録する。
# 先に登録すると、検査中に差し替わった別の中身の結果を元の sha256 で覚えてしまう。
_SELF_CONTAINED_MODELS = set()


def _check_model_external_data(path):
    import onnx
    from google.protobuf.message import DecodeError

    try:
        model = onnx.load(path, load_external_data=False)
    except (DecodeError, ValueError, OSError) as error:
        raise DatasetError(f"invalid PSV policy ONNX model: {path}") from error

    # 初期化子に加え、ノード属性や入れ子のグラフにも外部テンソルを置ける。
    pending = [model]
    while pending:
        message = pending.pop()
        if isinstance(message, onnx.TensorProto):
            if message.data_location == onnx.TensorProto.EXTERNAL or message.external_data:
                raise DatasetError(f"PSV policy ONNX model must be self-contained; external data is unsupported: {path}")
            continue
        for field, value in message.ListFields():
            if field.message_type is not None:
                if field.is_repeated:
                    pending.extend(value)
                else:
                    pending.append(value)


def _policy_arguments(config, root):
    integer_fields = {
        "top_k": (1, MAX_LEGAL_LABELS),
        "batch_size": (1, maxsize),
        "read_rows": (1, maxsize),
        "gpu_id": (-(1 << 31), (1 << 31) - 1),
        "cuda_arena_mib": (1, maxsize >> 20),
        "tensorrt_workspace_mib": (1, maxsize >> 20),
    }
    flags = ("prefetch_policy", "parallel_legal")
    optional = set(integer_fields) | set(flags) | {"routes", "temperature", "tensorrt", "tensorrt_cache", "dump_hcpe3"}
    if type(config) is not dict or "model" not in config or config.keys() - {"model"} - optional:
        raise DatasetError("invalid PSV policy configuration")

    models = {}
    hashes = {}

    def model_path(value):
        if type(value) is not str or not value:
            raise DatasetError("PSV policy model must be a file path")
        try:
            path = hcpe3_stream._regular_file(value)
        except (OSError, ValueError) as error:
            raise DatasetError(f"invalid PSV policy model: {value}") from error
        if path not in models:
            models[path] = _signature(path)
            hashes[str(path)] = hcpe3_stream._hash(path)
            key = (path, hashes[str(path)])
            if key not in _SELF_CONTAINED_MODELS:
                _check_model_external_data(path)
            if _signature(path) != models[path]:
                raise DatasetError(f"PSV policy model changed while validating: {path}")
            _SELF_CONTAINED_MODELS.add(key)
        return str(path)

    arguments = ["--model", model_path(config["model"])]
    routes = config.get("routes", [])
    if type(routes) is not list:
        raise DatasetError("PSV policy routes must be a list")
    for route in routes:
        if type(route) is not str:
            raise DatasetError("PSV policy route must be CONDITION=MODEL")
        condition, separator, model = route.partition("=")
        padding = re.fullmatch(r"padding:\+?0*([0-9]{1,3})", condition)
        if not separator or not model or not (
            condition in {"entered:none", "entered:one", "entered:both"} or padding and int(padding[1]) <= 255
        ):
            raise DatasetError(f"invalid PSV policy route: {route}")
        arguments.extend(("--route", f"{condition}={model_path(model)}"))

    for field, (minimum, maximum) in integer_fields.items():
        if field in config:
            value = config[field]
            if type(value) is not int or not minimum <= value <= maximum:
                raise DatasetError(f"invalid PSV policy {field}")
            arguments.extend(("--" + field.replace("_", "-"), str(value)))
    if "temperature" in config:
        value = config["temperature"]
        if type(value) not in (int, float) or not 0 < value <= float_info.max:
            raise DatasetError("PSV policy temperature must be positive and finite")
        arguments.extend(("--temperature", str(value)))

    for field in flags:
        enabled = config.get(field, False)
        if type(enabled) is not bool:
            raise DatasetError(f"invalid PSV policy {field}")
        if enabled:
            arguments.append("--" + field.replace("_", "-"))

    gpu_id = config.get("gpu_id", 0)
    tensorrt = config.get("tensorrt", False)
    if type(tensorrt) is not bool or (tensorrt and gpu_id < 0):
        raise DatasetError("PSV policy tensorrt requires a CUDA device")
    if "cuda_arena_mib" in config and gpu_id < 0:
        raise DatasetError("PSV policy cuda_arena_mib requires a CUDA device")
    if tensorrt:
        arguments.append("--tensorrt")
    elif {"tensorrt_cache", "tensorrt_workspace_mib"} & config.keys():
        raise DatasetError("PSV policy TensorRT options require tensorrt")
    if "tensorrt_cache" in config:
        cache = config["tensorrt_cache"]
        if type(cache) is not str or not cache or "\0" in cache:
            raise DatasetError("invalid PSV policy tensorrt_cache")
        cache = Path(cache).resolve()
        if cache.exists() and not cache.is_dir():
            raise DatasetError("PSV policy tensorrt_cache must be a directory")
        arguments.extend(("--tensorrt-cache", str(cache)))

    dump = None
    if "dump_hcpe3" in config:
        value = config["dump_hcpe3"]
        if type(value) is not str or not value or "\0" in value:
            raise DatasetError("invalid PSV policy dump_hcpe3")
        path = Path(value)
        dump = path.parent.resolve() / path.name
        if dump.suffix != ".hcpe3" or not dump.is_relative_to(root) or not dump.parent.is_dir():
            raise DatasetError("PSV policy dump_hcpe3 must target an existing directory below SHOGI_DATA")
    return arguments, models, hashes, dump


def _manifest(path, *, check_dump=True):
    root = shogi_data_root()
    path = hcpe3_stream._regular_file(path)
    if not path.is_relative_to(root):
        raise DatasetError("PSV input manifest must be below SHOGI_DATA")
    signature = _signature(path)
    raw, config = _read_manifest(path)
    required = {"format", "encoder", "encoder_sha256", "inputs", "score_label"}
    mixed = {"hcpe3_manifest", "psv_fraction", "seed"}
    optional = mixed | {"value_eval_weight", "value_eval_scale", "policy"}
    if (
        type(config) is not dict or not required <= config.keys() <= required | optional
        or config["format"] != FORMAT or config["score_label"] not in ("single", "dual-base", "dual-dl", "dual-gated")
        or (mixed & config.keys() and not mixed <= config.keys())
    ):
        raise DatasetError("invalid PSV input manifest")
    weight = config.get("value_eval_weight", 1.0)
    scale = config.get("value_eval_scale", 1.0 / 600.0)
    if type(weight) not in (int, float) or not 0 <= weight <= 1:
        raise DatasetError("value_eval_weight must be in 0..1")
    if type(scale) not in (int, float) or not 0 < scale <= float_info.max:
        raise DatasetError("value_eval_scale must be positive and finite")
    encoder = hcpe3_stream._regular_file(config["encoder"])
    encoder_signature = _signature(encoder)
    if (
        not os.access(encoder, os.X_OK) or hcpe3_stream._hash(encoder) != config["encoder_sha256"]
        or _signature(encoder) != encoder_signature
    ):
        raise DatasetError("PSV encoder does not match the manifest")

    if type(config["inputs"]) is not list or not config["inputs"]:
        raise DatasetError("PSV input manifest requires inputs")
    inputs, identities = [], set()
    for entry in config["inputs"]:
        if type(entry) is not dict or set(entry) != {"path", "size"}:
            raise DatasetError("invalid PSV input entry")
        source = hcpe3_stream._regular_file(entry["path"])
        source_signature = _signature(source)
        size = source_signature[2]
        identity = source_signature[:2]
        if (
            not source.is_relative_to(root) or type(entry["size"]) is not int or entry["size"] != size
            or size % _PSV_RECORD_SIZE or identity in identities
        ):
            raise DatasetError(f"invalid PSV input identity: {source}")
        inputs.append((source, source_signature))
        identities.add(identity)
    count = sum(signature[2] // _PSV_RECORD_SIZE for _, signature in inputs)
    if not count:
        raise DatasetError("PSV inputs have no records")

    hcpe3, fraction, seed = None, Fraction(1), 0
    if "hcpe3_manifest" in config:
        ratio, seed = config["psv_fraction"], config["seed"]
        if type(ratio) not in (int, float) or not 0 < ratio < 1 or type(seed) is not int:
            raise DatasetError("mixed input requires 0 < psv_fraction < 1 and an integer seed")
        fraction = Fraction(str(ratio))
        hcpe3 = hcpe3_stream._manifest(config["hcpe3_manifest"])

    policy, models, dump = "policy" in config, {}, None
    arguments = [
        "--score-label", config["score_label"], "--value-eval-weight", str(weight), "--value-eval-scale", str(scale),
        "--with-ply",
    ]
    extras = []
    if policy:
        model_args, models, hashes, dump = _policy_arguments(config["policy"], root)
        if dump is not None:
            if len(inputs) != 1:
                raise DatasetError("PSV policy dump_hcpe3 requires exactly one PSV input")
            if check_dump:
                for output in (dump, dump.with_suffix(".hcpe3.json")):
                    try:
                        output.lstat()
                    except FileNotFoundError:
                        continue
                    raise DatasetError(f"PSV policy dump output already exists: {output}")
        arguments.extend(model_args)
        extras.append(hashes)

    if _signature(path) != signature:
        raise DatasetError("PSV input manifest changed while reading")
    content = sha256(raw).hexdigest()
    fingerprint = sha256(json.dumps([
        content, [(str(source), sig) for source, sig in inputs], hcpe3[-1] if hcpe3 else None, *extras,
    ]).encode()).hexdigest()
    return _Manifest(
        path, encoder, encoder_signature, arguments, inputs, count, fraction, seed, hcpe3, content, fingerprint,
        policy, models, dump,
    )


def has_auxiliary_targets(path):
    """PSV の行は補助の教師を持たないので、参照する HCPE3 manifest の設定で決まる。"""
    manifest = _manifest(path, check_dump=False)
    return bool(manifest.hcpe3) and manifest.hcpe3[2].get("auxiliary_targets", False)


def psv_dataset_info(path, *, check_dump=True):
    """学習に保存する manifest と入力の識別情報を返す。"""
    manifest = _manifest(path, check_dump=check_dump)
    fraction = manifest.fraction
    return {"path": str(manifest.path), "fingerprint": manifest.fingerprint, "manifest": {
        "format": FORMAT, "input_format": INPUT_FORMAT, "policy_format": POLICY_FORMAT,
        "value_format": VALUE_FORMAT, "source_records": None, "dataset_content_sha256": manifest.content,
        "teacher_kind": "train-visits" if manifest.hcpe3 or manifest.policy else "psv-value",
        "split": "train", "training_status": "unknown",
        "psv_records": manifest.psv_records, "psv_fraction": [fraction.numerator, fraction.denominator],
    }}


def psv_cursor(fraction, rows):
    """累積 rows 行で終わるバッチまでに割り当てる PSV の行数。"""
    numerator, denominator = fraction
    return rows * numerator // denominator


def _read_chunk(stream, size):
    buffer = memoryview(bytearray(size))
    offset = 0
    while offset < size:
        read = stream.readinto(buffer[offset:])
        if not read:
            break
        offset += read
    return buffer[:offset]


def _check_end(child, path, *, buffered=None, timeout=None):
    deadline = monotonic() + (_EXIT_TIMEOUT if timeout is None else timeout)
    eof = Future()
    # 方策ストリームでは BufferedReader が先に取り込んだ余分な行も検出する。
    # 読み取り端を複製し、別プロセスが書き込み端を継承していても親の stdout を閉じられるようにする。
    stream = buffered if buffered is not None else os.fdopen(os.dup(child.stdout.fileno()), "rb", buffering=0)

    def read_end():
        try:
            extra = stream.read(1)
        except OSError as error:
            eof.set_exception(error)
        else:
            eof.set_result(extra)
        finally:
            if buffered is None:
                stream.close()

    Thread(target=read_end, daemon=True).start()
    try:
        if eof.result(timeout=max(0, deadline - monotonic())):
            raise DatasetError(f"extra PSV value rows: {path}")
        if child.wait(timeout=max(0, deadline - monotonic())):
            raise DatasetError(f"PSV encoder failed: {path}")
    except (TimeoutError, subprocess.TimeoutExpired) as error:
        child.kill()
        raise DatasetError(f"timed out closing PSV stream: {path}") from error


def _policy_chunk(stream, count, path, start, with_ply=False):
    rows = []
    plies = np.zeros(count, dtype="<u2")
    header = _POLICY_PLY_HEADER if with_ply else _POLICY_HEADER
    for index in range(start, start + count):
        raw = _read_chunk(stream, header.size)
        if len(raw) != header.size:
            raise DatasetError(f"incomplete PSV policy stream: {path}, row {index}")
        if with_ply:
            tokens, value, plies[index - start], played, legal, visits = header.unpack(raw)
        else:
            tokens, value, played, legal, visits = header.unpack(raw)
        if not 0 <= value <= 1 or not (0 < visits <= legal <= MAX_LEGAL_LABELS or played == legal == visits == 0):
            raise DatasetError(f"invalid PSV policy row: {path}, row {index}")
        payload = bytes(_read_chunk(stream, 2 * legal + 4 * visits))
        if len(payload) != 2 * legal + 4 * visits:
            raise DatasetError(f"incomplete PSV policy stream: {path}, row {index}")
        rows.append(PackedPolicyFrame(0, played, tokens, value, legal, payload))

    present = np.fromiter((row.legal_count != 0 for row in rows), dtype=np.bool_, count=count)
    try:
        columns = _assemble([row for row in rows if row.legal_count], 1.0) if present.any() else {
            "legal_indices": np.empty(0, dtype="<u2"), "policy_targets": np.empty(0, dtype="<f4"),
        }
    except Hcpe3RowsError as error:
        raise DatasetError(f"invalid PSV policy stream: {path}, row {start}: {error}") from error
    # 手数を持たない古い行は 0 (手数の分からない行) になる。
    columns["plies"] = plies
    if present.all():
        return columns
    tokens = np.frombuffer(b"".join(row.tokens for row in rows), dtype=np.uint8).reshape(count, TOKEN_COUNT)
    if np.any(tokens < _TOKEN_MINIMUM) or np.any(tokens > _TOKEN_MAXIMUM):
        raise DatasetError(f"invalid PSV tokens: {path}, row {start}")
    columns.update(
        tokens=tokens,
        values=np.fromiter((row.value for row in rows), dtype="<f4", count=count),
        policy_present=present,
        legal_offsets=np.cumsum([0, *(row.legal_count for row in rows)], dtype="<u8"),
    )
    return columns


def _check_models(manifest):
    for model, signature in manifest.models.items():
        if _signature(model) != signature:
            raise DatasetError(f"PSV policy model changed before or during replay: {model}")


class _PublicationPipe(RawIOBase):
    def __init__(self, pipe):
        self.pipe = pipe
        self.polling = False
        self.poller = None if os.name == "nt" else select.poll()
        if self.poller is not None:
            self.poller.register(pipe, select.POLLIN)

    def readable(self):
        return True

    def readinto(self, buffer):
        if self.polling:
            if self.poller is None:
                from _winapi import PeekNamedPipe
                from msvcrt import get_osfhandle

                try:
                    available, _ = PeekNamedPipe(get_osfhandle(self.pipe.fileno()))
                except BrokenPipeError:
                    return 0
                if not available:
                    return None
            elif not self.poller.poll(0):
                return None
        return self.pipe.readinto(buffer)


def _wait_for_publication(child, stream, path):
    # バッファに先読みしたデータも確認しつつ、継承された書き込み端の EOF を待たずに済ませる。
    stream.raw.polling = True
    try:
        while True:
            exited = child.poll() is not None
            confirmation = stream.read(1)
            if confirmation == _DUMP_PUBLISHED:
                return
            if confirmation is not None or exited:
                raise DatasetError(f"PSV dump encoder failed to confirm publication: {path}")
            sleep(0.05)
    finally:
        stream.raw.polling = False


def _file_chunks(manifest, path, signature, start, count, dump):
    encoder = manifest.encoder
    if _signature(encoder) != manifest.encoder_signature:
        raise DatasetError(f"PSV encoder changed before replay: {encoder}")
    _check_models(manifest)
    dump_args = ["--dump-hcpe3", str(dump), "--confirm-dump"] if dump is not None else []
    with subprocess.Popen(
        [encoder, *manifest.arguments, *dump_args, "--start-record", str(start), "--", path],
        stdin=subprocess.PIPE if dump is not None else None, stdout=subprocess.PIPE, bufsize=0,
    ) as child:
        try:
            if _signature(encoder) != manifest.encoder_signature:
                raise DatasetError(f"PSV encoder changed while launching: {encoder}")
            raw = _PublicationPipe(child.stdout) if dump is not None else child.stdout
            buffered = BufferedReader(raw, buffer_size=64 * 1024) if manifest.policy else None
            stream = buffered if buffered is not None else child.stdout
            magics = (_POLICY_MAGIC, _POLICY_PLY_MAGIC) if manifest.policy else (_MAGIC, _PLY_MAGIC)
            magic = _read_chunk(stream, len(magics[0]))
            if magic not in magics:
                kind = "policy" if manifest.policy else "value"
                raise DatasetError(f"unsupported PSV {kind} stream: {path}")
            with_ply = magic == magics[1]
            row_type = _PLY_ROW if with_ply else _ROW
            for position in range(start, count, 512):
                end = min(count, position + 512)
                if manifest.policy:
                    rows = _policy_chunk(stream, end - position, path, position, with_ply)
                else:
                    expected = (end - position) * row_type.itemsize
                    raw = _read_chunk(stream, expected)
                    if len(raw) != expected:
                        row = position + len(raw) // row_type.itemsize
                        raise DatasetError(f"incomplete PSV value stream: {path}, row {row}")
                    rows = np.frombuffer(raw, dtype=row_type)
                if end == count and dump is None:
                    _check_end(child, path, buffered=buffered)
                    _check_models(manifest)
                yield rows
            if dump is not None:
                if _signature(path) != signature:
                    raise DatasetError(f"PSV input changed during replay: {path}")
                _check_models(manifest)
                try:
                    child.stdin.write(b"\x01")
                except BrokenPipeError as error:
                    raise DatasetError(f"PSV dump encoder failed: {path}") from error
                child.stdin.close()
                # HCPE3 の同期時間はファイルサイズとディスクに依存するため、終了待ちの制限に含めない。
                _wait_for_publication(child, stream, path)
                _check_end(child, path, buffered=buffered, timeout=_DUMP_EXIT_TIMEOUT)
        except GeneratorExit:
            if child.poll() not in (None, 0):
                raise DatasetError(f"PSV encoder failed: {path}") from None
            raise
        finally:
            if child.poll() is None and dump is not None:
                # 途中終了では、確認 EOF や BrokenPipe で一時ファイルを削除する時間を与える。
                child.stdin.close()
                child.stdout.close()
                try:
                    child.wait(timeout=_EXIT_TIMEOUT)
                except subprocess.TimeoutExpired:
                    pass
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=_EXIT_TIMEOUT)
                except subprocess.TimeoutExpired:
                    child.kill()


def _psv_chunks(manifest, start):
    dump = manifest.dump if start == 0 else None
    for path, signature in manifest.inputs:
        if _signature(path) != signature:
            raise DatasetError(f"PSV input changed before replay: {path}")
        count = signature[2] // _PSV_RECORD_SIZE
        if start >= count:
            start -= count
            continue
        try:
            yield from _file_chunks(manifest, path, signature, start, count, dump)
        finally:
            if _signature(path) != signature:
                raise DatasetError(f"PSV input changed during replay: {path}")
        start = 0


def _batch_rows(hcpe3, batch_size, start_row, used_psv, fraction, temperature):
    count = batch_size
    want_psv = psv_cursor(fraction, start_row + count) - used_psv
    want_hcpe3 = count - want_psv
    columns, got_hcpe3 = next(assemble_shards(
        islice(hcpe3, want_hcpe3), want_hcpe3, policy_temperature=temperature,
    ), (None, 0))
    while count - want_psv > got_hcpe3:
        count -= 1
        want_psv = psv_cursor(fraction, start_row + count) - used_psv
    return count, want_psv, columns, got_hcpe3


def iter_psv_batches(
    path, batch_size, *, start_row=0, start_psv=0, expected_fingerprint=None, state=None, marks=None,
):
    """保存済みの位置から直接 PSV を読み、CPU 上で学習バッチを組み立てる。

    ``state`` と ``marks`` は混ぜる HCPE3 の比例混合に渡す (``iter_hcpe3_batches`` と同じ意味)。
    """
    if type(batch_size) is not int or not 1 <= batch_size <= MAX_BATCH_SIZE:
        raise DatasetError("invalid PSV batch size")
    manifest = _manifest(path, check_dump=start_psv == 0)
    fraction = (manifest.fraction.numerator, manifest.fraction.denominator)
    if expected_fingerprint is not None and expected_fingerprint != manifest.fingerprint:
        raise DatasetError("PSV training input changed before opening the stream")
    if (
        type(start_row) is not int or start_row < 0 or type(start_psv) is not int
        or not 0 <= start_psv <= manifest.psv_records or start_psv != psv_cursor(fraction, start_row)
    ):
        raise DatasetError("invalid PSV resume cursor")
    with ExitStack() as stack:
        chunks = stack.enter_context(closing(_psv_chunks(manifest, start_psv)))
        rows, offset, remaining = None, 0, 0
        dumping = manifest.dump is not None and start_psv == 0
        if manifest.hcpe3:
            root, encoder, config, archives, protected, games, _, fingerprint = manifest.hcpe3
            hcpe3 = stack.enter_context(closing(hcpe3_stream._ordered_rows(
                root, encoder, config, archives, protected, games, fingerprint, start_row - start_psv, state, marks,
            )))
            state = None
            temperature = config.get("policy_temperature", 1.0)
        while True:
            if manifest.hcpe3:
                count, psv_count, columns, policy_count = _batch_rows(
                    hcpe3, batch_size, start_row, start_psv, fraction, temperature,
                )
            else:
                count = psv_count = min(batch_size, manifest.psv_records - start_psv)
                policy_count = 0
            if not count:
                return

            auxiliary = bool(manifest.hcpe3) and manifest.hcpe3[2].get("auxiliary_targets", False)
            scratch = (
                _scratch(count, auxiliary=auxiliary) if policy_count or manifest.policy
                else _scratch(count, legal_width=1, auxiliary=auxiliary)
            )
            width = _append(scratch, 0, columns, 0, policy_count) if policy_count else 0
            copied = policy_count
            while copied < count:
                if not remaining:
                    rows = next(chunks, None)
                    if rows is None:
                        raise DatasetError("PSV inputs ended before the requested mixing quota")
                    offset = 0
                    remaining = len(rows["tokens"])
                take = min(remaining, count - copied)
                if manifest.policy:
                    width = max(width, _append(scratch, copied, rows, offset, take))
                else:
                    tokens, targets = rows["tokens"][offset:offset + take], rows["value"][offset:offset + take]
                    if (
                        np.any(tokens < _TOKEN_MINIMUM) or np.any(tokens > _TOKEN_MAXIMUM)
                        or not np.all((0 <= targets) & (targets <= 1))
                    ):
                        raise DatasetError("invalid PSV tokens or value targets")
                    scratch["tokens"][copied:copied + take] = tokens
                    scratch["values"][copied:copied + take] = targets
                    if "ply" in rows.dtype.names:
                        scratch["plies"][copied:copied + take] = rows["ply"][offset:offset + take]
                    scratch["policy_present"][copied:copied + take] = False
                    _mark_without_game(scratch, slice(copied, copied + take))
                offset += take
                remaining -= take
                copied += take

            if dumping and start_psv + psv_count == manifest.psv_records:
                # チャンク内の先読み分も全てバッチへ移してから保存を確定する。
                next(chunks, None)
                dumping = False

            order = None
            if psv_count and policy_count:
                # 行位置ごとの乱数で、checkpoint の手前を再生せず配置を再現する。
                psv_slots = random.Random(f"{manifest.seed}:{start_row}").sample(range(count), psv_count)
                mask = np.zeros(count, dtype=np.bool_)
                mask[psv_slots] = True
                order = np.empty(count, dtype=np.intp)
                order[mask] = np.arange(policy_count, count)
                order[~mask] = np.arange(policy_count)
            yield _batch(scratch, count, width, order=order)
            start_row += count
            start_psv += psv_count
            if count < batch_size:
                return
