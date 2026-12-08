"""PSV の価値教師を直接読み、必要に応じて HCPE3 の方策教師と混ぜる。"""

from concurrent.futures import Future
from contextlib import ExitStack, closing
from dataclasses import dataclass
from fractions import Fraction
from hashlib import sha256
from itertools import islice
import json
import os
from pathlib import Path
import random
import subprocess
from sys import float_info
from threading import Thread
from time import monotonic

import numpy as np

from . import hcpe3_stream
from .contract import INPUT_FORMAT, POLICY_FORMAT, TOKEN_COUNT, TOKEN_ID_RANGES, VALUE_FORMAT
from .hcpe3_rows import assemble_shards
from .paths import shogi_data_root
from .sharded import MAX_BATCH_SIZE, DatasetError, _append, _batch, _scratch, _signature


FORMAT = "rshogi-dl-psv-stream-v1"
_MAGIC = b"RSDLPS01"
_PSV_RECORD_SIZE = 40
_ROW = np.dtype([("tokens", "u1", (TOKEN_COUNT,)), ("value", "<f4")])
_TOKEN_MINIMUM, _TOKEN_MAXIMUM = np.asarray(TOKEN_ID_RANGES, dtype=np.uint8).T
_MANIFEST_LIMIT = 1 << 20
_EXIT_TIMEOUT = 10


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


def _manifest(path):
    root = shogi_data_root()
    path = hcpe3_stream._regular_file(path)
    if not path.is_relative_to(root):
        raise DatasetError("PSV input manifest must be below SHOGI_DATA")
    signature = _signature(path)
    raw, config = _read_manifest(path)
    required = {"format", "encoder", "encoder_sha256", "inputs", "score_label"}
    mixed = {"hcpe3_manifest", "psv_fraction", "seed"}
    optional = mixed | {"value_eval_weight", "value_eval_scale"}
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

    if _signature(path) != signature:
        raise DatasetError("PSV input manifest changed while reading")
    content = sha256(raw).hexdigest()
    fingerprint = sha256(json.dumps([
        content, [(str(source), sig) for source, sig in inputs], hcpe3[-1] if hcpe3 else None,
    ]).encode()).hexdigest()
    arguments = [
        "--score-label", config["score_label"], "--value-eval-weight", str(weight), "--value-eval-scale", str(scale),
    ]
    return _Manifest(path, encoder, encoder_signature, arguments, inputs, count, fraction, seed, hcpe3, content, fingerprint)


def psv_dataset_info(path):
    """学習に保存する manifest と入力の識別情報を返す。"""
    manifest = _manifest(path)
    fraction = manifest.fraction
    return {"path": str(manifest.path), "fingerprint": manifest.fingerprint, "manifest": {
        "format": FORMAT, "input_format": INPUT_FORMAT, "policy_format": POLICY_FORMAT,
        "value_format": VALUE_FORMAT, "source_records": None, "dataset_content_sha256": manifest.content,
        "teacher_kind": "train-visits" if manifest.hcpe3 else "psv-value",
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


def _check_end(child, path):
    deadline = monotonic() + _EXIT_TIMEOUT
    eof = Future()
    # 別のプロセスが書き込み端を継承していても、親の stdout の解放を妨げない。
    fd = os.dup(child.stdout.fileno())

    def read_end():
        try:
            with os.fdopen(fd, "rb", buffering=0) as stream:
                extra = stream.read(1)
        except OSError as error:
            eof.set_exception(error)
        else:
            eof.set_result(extra)

    Thread(target=read_end, daemon=True).start()
    try:
        if eof.result(timeout=max(0, deadline - monotonic())):
            raise DatasetError(f"extra PSV value rows: {path}")
        if child.wait(timeout=max(0, deadline - monotonic())):
            raise DatasetError(f"PSV encoder failed: {path}")
    except (TimeoutError, subprocess.TimeoutExpired) as error:
        child.kill()
        raise DatasetError(f"timed out closing PSV stream: {path}") from error


def _file_chunks(manifest, path, start, count):
    encoder = manifest.encoder
    if _signature(encoder) != manifest.encoder_signature:
        raise DatasetError(f"PSV encoder changed before replay: {encoder}")
    with subprocess.Popen(
        [encoder, *manifest.arguments, "--start-record", str(start), "--", path],
        stdout=subprocess.PIPE, bufsize=0,
    ) as child:
        try:
            if _signature(encoder) != manifest.encoder_signature:
                raise DatasetError(f"PSV encoder changed while launching: {encoder}")
            stream = child.stdout
            if _read_chunk(stream, len(_MAGIC)) != _MAGIC:
                raise DatasetError(f"unsupported PSV value stream: {path}")
            for position in range(start, count, 512):
                end = min(count, position + 512)
                expected = (end - position) * _ROW.itemsize
                raw = _read_chunk(stream, expected)
                if len(raw) != expected:
                    raise DatasetError(f"incomplete PSV value stream: {path}, row {position + len(raw) // _ROW.itemsize}")
                if end == count:
                    _check_end(child, path)
                yield np.frombuffer(raw, dtype=_ROW)
        except GeneratorExit:
            if child.poll() not in (None, 0):
                raise DatasetError(f"PSV encoder failed: {path}") from None
            raise
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=_EXIT_TIMEOUT)
                except subprocess.TimeoutExpired:
                    child.kill()


def _psv_chunks(manifest, start):
    for path, signature in manifest.inputs:
        if _signature(path) != signature:
            raise DatasetError(f"PSV input changed before replay: {path}")
        count = signature[2] // _PSV_RECORD_SIZE
        if start >= count:
            start -= count
            continue
        try:
            yield from _file_chunks(manifest, path, start, count)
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


def iter_psv_batches(path, batch_size, *, start_row=0, start_psv=0, expected_fingerprint=None):
    """保存済みの位置から直接 PSV を読み、CPU 上で学習バッチを組み立てる。"""
    if type(batch_size) is not int or not 1 <= batch_size <= MAX_BATCH_SIZE:
        raise DatasetError("invalid PSV batch size")
    manifest = _manifest(path)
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
        rows = np.empty(0, dtype=_ROW)
        if manifest.hcpe3:
            root, encoder, config, archives, protected, games, _, fingerprint = manifest.hcpe3
            hcpe3 = stack.enter_context(closing(hcpe3_stream._ordered_rows(
                root, encoder, config, archives, protected, games, fingerprint, start_row - start_psv,
            )))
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

            scratch = _scratch(count) if policy_count else _scratch(count, legal_width=1)
            width = _append(scratch, 0, columns, 0, policy_count) if policy_count else 0
            copied = policy_count
            while copied < count:
                if not rows.size:
                    rows = next(chunks, None)
                if rows is None:
                    raise DatasetError("PSV inputs ended before the requested mixing quota")
                take = min(rows.size, count - copied)
                tokens, targets = rows["tokens"][:take], rows["value"][:take]
                if (
                    np.any(tokens < _TOKEN_MINIMUM) or np.any(tokens > _TOKEN_MAXIMUM)
                    or not np.all((0 <= targets) & (targets <= 1))
                ):
                    raise DatasetError("invalid PSV tokens or value targets")
                scratch["tokens"][copied:copied + take] = tokens
                scratch["values"][copied:copied + take] = targets
                scratch["policy_present"][copied:copied + take] = False
                rows = rows[take:]
                copied += take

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
