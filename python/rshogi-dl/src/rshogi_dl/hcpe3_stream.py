"""Read ordered HCPE3 archives as training batches without staging positions on disk."""

import argparse
from bisect import bisect_left
from collections import deque
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
from dataclasses import dataclass
from hashlib import file_digest, sha256
from itertools import islice
import json
import os
from pathlib import Path
import random
import re
import stat
import struct
import subprocess
import sys
from sys import float_info, maxsize
import tempfile
import threading

from .contract import INPUT_FORMAT, POLICY_FORMAT, TOKEN_COUNT, VALUE_FORMAT
from .hcpe3_rows import (
    GameFrame, assemble_shards, iter_packed_frames, read_packed_frames, write_packed_frames,
)
from .paths import shogi_data_root
from .sharded import MAX_BATCH_SIZE, DatasetError, _append, _batch, _scratch, _signature


FORMAT = "rshogi-dl-hcpe3-stream-v1"
_SHUFFLE_ROWS = 8192
_MAX_INTERLEAVE_ARCHIVES = 8
_MAX_SHUFFLE_BUFFER_ROWS = 1 << 28
_GAME_KEY_BYTES = 32
_EXIT_TIMEOUT = 10
_STATE_MAGIC = b"RSDLMIX1"
_KEPT_STATE_MARKS = 4


def is_hcpe3_manifest(path):
    return Path(path).is_file()


def _regular_file(path):
    if not isinstance(path, (str, Path)):
        raise DatasetError("expected an HCPE3 input path")
    resolved = Path(path).resolve(strict=True)
    if not stat.S_ISREG(resolved.stat().st_mode):
        raise DatasetError(f"expected a regular file: {resolved}")
    return resolved


@dataclass(frozen=True)
class _Archive:
    path: Path
    key: str
    signature: tuple[int, ...]
    weight: float
    scale: float


def _archive_key(entry):
    digest = entry.get("sha256")
    return digest if digest is not None else sha256(os.fsencode(entry["path"])).hexdigest()


def _value_settings(config, weight=0.0, scale=0.0013226):
    weight = config.get("value_eval_weight", weight)
    scale = config.get("value_eval_scale", scale)
    if type(weight) not in (int, float) or not 0 <= weight <= 1:
        raise DatasetError("value_eval_weight must be in 0..1")
    if type(scale) not in (int, float) or not 0 < scale <= float_info.max:
        raise DatasetError("value_eval_scale must be positive and finite")
    return weight, scale


def _mixed_values(archives):
    # 置き場は原本を区別しない。勝敗の 0, 0.5, 1 も float32 で正確に保存できる。
    return any(archive.weight for archive in archives)


def _manifest(path):
    path = _regular_file(path)
    if not path.is_relative_to(shogi_data_root()):
        raise DatasetError("HCPE3 input manifest must be below SHOGI_DATA")
    signature = _signature(path)
    if signature[2] > 1 << 20:
        raise DatasetError("HCPE3 input manifest is too large")
    raw = path.read_bytes()
    config = json.loads(raw)
    required = {"format", "encoder", "encoder_sha256", "archives", "protected_tokens", "heldout_modulus", "seed"}
    optional = {
        "interleave_archives", "protected_games", "value_eval_weight", "value_eval_scale", "policy_temperature",
        "archive_rows", "shuffle_buffer_rows", "auxiliary_targets",
    }
    if (
        type(config) is not dict
        or not required <= config.keys() <= required | optional
        or config["format"] != FORMAT
        or type(config["seed"]) is not int
        or type(config["heldout_modulus"]) is not int
        or config["heldout_modulus"] < 0 or config["heldout_modulus"] == 1
    ):
        raise DatasetError("invalid HCPE3 input manifest")
    defaults = _value_settings(config)
    temperature = config.get("policy_temperature", 1.0)
    if type(temperature) not in (int, float) or not 0 <= temperature <= float_info.max:
        raise DatasetError("policy_temperature must be finite and nonnegative")
    if type(config.get("auxiliary_targets", False)) is not bool:
        raise DatasetError("auxiliary_targets must be a boolean")
    interleave = config.get("interleave_archives", 1)
    if type(interleave) is not int or not 1 <= interleave <= _MAX_INTERLEAVE_ARCHIVES:
        raise DatasetError(f"interleave_archives must be in 1..{_MAX_INTERLEAVE_ARCHIVES}")
    encoder = _regular_file(config["encoder"])
    if not os.access(encoder, os.X_OK) or _hash(encoder) != config["encoder_sha256"]:
        raise DatasetError("HCPE3 encoder does not match the manifest")
    if type(config["archives"]) is not list or not config["archives"]:
        raise DatasetError("HCPE3 input manifest requires archives")
    if ("archive_rows" in config) != ("shuffle_buffer_rows" in config):
        raise DatasetError("archive_rows and shuffle_buffer_rows must be given together")
    if "archive_rows" in config:
        if interleave > 1:
            raise DatasetError("proportional mixing requires interleave_archives=1")
        counts = config["archive_rows"]
        if (
            type(counts) is not list or len(counts) != len(config["archives"])
            or any(type(count) is not int or count < 0 for count in counts)
        ):
            raise DatasetError("archive_rows must contain one nonnegative integer per archive")
        size = config["shuffle_buffer_rows"]
        if type(size) is not int or not 1 <= size <= _MAX_SHUFFLE_BUFFER_ROWS:
            raise DatasetError(f"shuffle_buffer_rows must be in 1..{_MAX_SHUFFLE_BUFFER_ROWS}")
    archives = []
    required = {"path", "size"}
    allowed = required | {"sha256", "value_eval_weight", "value_eval_scale"}
    for entry in config["archives"]:
        if type(entry) is not dict or not required <= entry.keys() <= allowed:
            raise DatasetError("invalid HCPE3 archive entry")
        source = _regular_file(entry["path"])
        source_signature = _signature(source)
        digest = entry.get("sha256")
        if (
            not source.is_relative_to(shogi_data_root())
            or type(entry["size"]) is not int or entry["size"] != source_signature[2]
            or ("sha256" in entry and (type(digest) is not str or not re.fullmatch(r"[a-f0-9]{64}", digest)))
            or not source.name.endswith((".hcpe3", ".hcpe3.xz"))
        ):
            raise DatasetError(f"invalid HCPE3 archive identity: {source}")
        try:
            settings = _value_settings(entry, *defaults)
        except DatasetError as error:
            raise DatasetError(f"{error}: {source}") from error
        archives.append(_Archive(source, _archive_key(entry), source_signature, *settings))
    if (len({entry.key for entry in archives}) != len(archives)
            or len({entry.signature[:2] for entry in archives}) != len(archives)):
        raise DatasetError("duplicate HCPE3 archives")
    protected = _protection(config["protected_tokens"], TOKEN_COUNT, "protected-token")
    protected_games = _protection(config.get("protected_games"), _GAME_KEY_BYTES, "protected-game")
    if _signature(path) != signature:
        raise DatasetError("HCPE3 input manifest changed while reading")
    content = sha256(raw).hexdigest()
    fingerprint = sha256(json.dumps([content, [list(entry.signature) for entry in archives]]).encode()).hexdigest()
    return path, encoder, config, archives, protected, protected_games, content, fingerprint


def _protection(entry, width, label):
    if entry is None:
        return set()
    if type(entry) is not dict or set(entry) != {"path", "sha256"}:
        raise DatasetError(f"invalid {label} entry")
    path = _regular_file(entry["path"])
    if not path.is_relative_to(shogi_data_root()) or path.stat().st_size > 128 << 20:
        raise DatasetError(f"invalid {label} file")
    data = path.read_bytes()
    if len(data) % width or sha256(data).hexdigest() != entry["sha256"]:
        raise DatasetError(f"{label} file does not match the manifest")
    return {data[i:i + width] for i in range(0, len(data), width)}


def _hash(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def has_auxiliary_targets(path):
    """manifest が補助の教師の列を読む設定か。"""
    return _manifest(path)[2].get("auxiliary_targets", False)


def hcpe3_dataset_info(path):
    root, _, _, _, _, _, content, fingerprint = _manifest(path)
    return {"path": str(root), "fingerprint": fingerprint, "manifest": {
        "format": FORMAT, "input_format": INPUT_FORMAT, "policy_format": POLICY_FORMAT,
        "value_format": VALUE_FORMAT, "source_records": None, "dataset_content_sha256": content,
        "teacher_kind": "train-visits", "split": "train", "training_status": "unknown",
    }}


@contextmanager
def _replay(encoder, path, arguments):
    with ExitStack() as stack:
        processes = []
        try:
            if path.suffix == ".xz":
                decoder = stack.enter_context(subprocess.Popen(
                    ["xz", "--decompress", "--stdout", "--threads=1", "--", path], stdout=subprocess.PIPE,
                ))
                processes.append(decoder)
                input_pipe, source = decoder.stdout, "-"
            else:
                input_pipe, source = None, path
            child = stack.enter_context(subprocess.Popen(
                [encoder, "--skip-invalid-games", *arguments, source], stdin=input_pipe, stdout=subprocess.PIPE,
            ))
            processes.insert(0, child)
            if input_pipe is not None:
                input_pipe.close()
            yield child.stdout
            for process in processes:
                if process.wait(timeout=_EXIT_TIMEOUT):
                    raise DatasetError(f"HCPE3 replay or decompression failed: {path}")
        except GeneratorExit:
            if any(process.poll() not in (None, 0) for process in processes):
                raise DatasetError(f"HCPE3 replay or decompression failed: {path}") from None
            raise
        except subprocess.TimeoutExpired as error:
            raise DatasetError(f"timed out closing HCPE3 replay: {path}") from error
        finally:
            for process in processes:
                if process.poll() is None:
                    process.terminate()
            for process in processes:
                try:
                    process.wait(timeout=_EXIT_TIMEOUT)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


def _archive_rows(
    encoder, archive, config, protected, protected_games, *, start=(0, 0), cursor=None, native_skip=False,
):
    """``start`` は (対局の通し番号, その対局で除外後に残る行の番号) で、そこから読み始める。

    ``cursor`` を渡すと、最後に返した行の同じ形の位置をそこに書く。
    """
    source, signature = archive.path, archive.signature
    if _signature(source) != signature:
        raise DatasetError(f"HCPE3 archive contents changed: {source}")
    modulus = config["heldout_modulus"]
    arguments = []
    if archive.weight:
        arguments = ["--value-eval-weight", str(archive.weight), "--value-eval-scale", str(archive.scale)]
    auxiliary = config.get("auxiliary_targets", False)
    if auxiliary:
        arguments.append("--auxiliary-targets")
    skip_games, skip_rows = start
    if native_skip and skip_games:
        arguments += ["--skip-games", str(skip_games)]
    try:
        with _replay(encoder, source, arguments) as stream:
            retained = True
            game, row = skip_games - 1, 0
            frames = iter_packed_frames(
                stream, mixed_values=bool(archive.weight), auxiliary=auxiliary,
                skip_games=0 if native_skip else skip_games,
            )
            for frame in frames:
                if isinstance(frame, GameFrame):
                    if skip_rows and game >= skip_games:
                        raise DatasetError(f"HCPE3 resume position is outside its game: {source}")
                    retained = frame.key not in protected_games and (
                        not modulus or int.from_bytes(frame.key[:8], "big") % modulus != 0
                    )
                    game, row = game + 1, 0
                elif retained and frame.tokens not in protected:
                    row += 1
                    if skip_rows:
                        skip_rows -= 1
                        continue
                    if cursor is not None:
                        cursor[:] = game, row - 1
                    yield frame
            if skip_rows or (skip_games and game < skip_games):
                raise DatasetError(f"HCPE3 resume position is past the archive end: {source}")
    finally:
        if _signature(source) != signature:
            raise DatasetError(f"HCPE3 archive changed during replay: {source}")


def _count_record(path, count):
    return f"{count} {sha256(f'{path.name}:{count}'.encode()).hexdigest()}\n"


def _remember_count(path, count):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            stream.write(_count_record(path, count))
            stream.close()
            temporary.replace(path)
        finally:
            temporary.unlink(missing_ok=True)


def _cached_count(index, archive):
    source, signature = archive.path, archive.signature
    count_path = index / archive.key
    if not count_path.is_file():
        return None
    record = count_path.read_text()
    count = int(record.split(" ", 1)[0])
    if count < 0 or record != _count_record(count_path, count) or _signature(source) != signature:
        raise DatasetError(f"invalid HCPE3 resume index: {source}")
    return count


def _mixed_blocks(encoder, group, config, protected, protected_games, index):
    seed = config["seed"]
    if len(group) == 1:
        seed ^= int(group[0].key, 16)
    else:
        identity = b"".join(bytes.fromhex(archive.key) for archive in group)
        seed ^= int.from_bytes(sha256(identity).digest(), "big")
    rng = random.Random(seed)
    with ExitStack() as stack:
        active = {}
        counts = {}
        for archive in group:
            rows = _archive_rows(encoder, archive, config, protected, protected_games)
            stack.callback(rows.close)
            active[archive.key] = rows
            counts[archive.key] = 0
        while active:
            block = []
            share = _SHUFFLE_ROWS // len(active)
            for key, rows in list(active.items()):
                start = len(block)
                block.extend(islice(rows, share))
                added = len(block) - start
                counts[key] += added
                if added < share:
                    _remember_count(index / key, counts[key])
                    del active[key]
            if block:
                rng.shuffle(block)
                yield block


def _fenwick(counts):
    size = len(counts)
    tree = [0, *counts]
    for index in range(1, size + 1):
        parent = index + (index & -index)
        if parent <= size:
            tree[parent] += tree[index]
    return tree


def _proportional_draw(rng, tree, total):
    """残り行数に比例して archive を 1 つ選び、その残り行数を 1 減らす。"""
    size = len(tree) - 1
    rank = rng.randrange(total)
    index, bit = 0, 1 << (size.bit_length() - 1)
    # Fenwick 木で、累積残数が rank を初めて超える archive を探す。
    while bit:
        candidate = index + bit
        if candidate <= size and tree[candidate] <= rank:
            rank -= tree[candidate]
            index = candidate
        bit >>= 1
    node = index + 1
    while node <= size:
        tree[node] -= 1
        node += node & -node
    return index


@dataclass(frozen=True)
class MixState:
    """比例混合の読み出しを ``position`` 行目から続けるのに要る状態。

    ``heads`` は各原本で次に取り出す行の位置 (対局の通し番号, 対局内の行の番号) で、取り尽くした原本は None。
    """

    fingerprint: str
    position: int
    rng: tuple
    remaining: tuple[int, ...]
    heads: tuple[tuple[int, int] | None, ...]
    buffer: list
    draining: bool
    mixed_values: bool
    auxiliary: bool


class InputStateMarks:
    """指定した行の位置で読み出しの状態を控え、学習がその位置まで使い終えたときに返す。

    読み出しは学習より数バッチ先を読むので、取り出す時点の状態ではなく控えから選ぶ。
    置き場の写しは数百万行の参照を持つので、控えるのは checkpoint を書く位置だけにする。
    """

    def __init__(self, positions=()):
        self._lock = threading.Lock()
        self._marks = deque(maxlen=_KEPT_STATE_MARKS)
        self._positions = sorted(set(positions))

    def _next(self, position):
        """``position`` 以後で最初に控える位置。無ければ -1。"""
        index = bisect_left(self._positions, position)
        return self._positions[index] if index < len(self._positions) else -1

    def _add(self, state):
        with self._lock:
            self._marks.append(state)

    def capture(self, position):
        """``position`` 行目以前で最も新しい状態。無ければ None。

        返した状態とそれより前の控えは手放す。控えは置き場から外れた行も持ち続けるので、残すとメモリが膨らむ。
        """
        with self._lock:
            usable = [state for state in self._marks if state.position <= position]
            for _ in usable:
                self._marks.popleft()
        return usable[-1] if usable else None


class _HashingWriter:
    def __init__(self, stream):
        self.stream, self.digest = stream, sha256()

    def write(self, data):
        self.digest.update(data)
        self.stream.write(data)


def save_input_state(path, state):
    """比例混合の状態を ``path`` へ原子的に書く。"""
    path = Path(path)
    header = json.dumps({
        "fingerprint": state.fingerprint, "position": state.position, "rng": [
            state.rng[0], list(state.rng[1]), state.rng[2],
        ], "remaining": list(state.remaining), "heads": [None if head is None else list(head) for head in state.heads],
        "rows": len(state.buffer), "draining": state.draining, "mixed_values": state.mixed_values,
        "auxiliary": state.auxiliary,
    }).encode()
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=f".{path.name}.", delete=False) as stream:
        temporary = Path(stream.name)
        try:
            writer = _HashingWriter(stream)
            writer.write(_STATE_MAGIC + len(header).to_bytes(8, "little") + header)
            write_packed_frames(writer, state.buffer, mixed_values=state.mixed_values, auxiliary=state.auxiliary)
            stream.write(writer.digest.digest())
            stream.flush()
            os.fsync(stream.fileno())
            stream.close()
            temporary.replace(path)
        finally:
            temporary.unlink(missing_ok=True)
    return path


def load_input_state(path):
    """``save_input_state`` が書いた状態を読む。壊れていれば DatasetError。"""
    path = _regular_file(path)
    size = path.stat().st_size
    digest = sha256()
    with path.open("rb") as stream:
        left = size - digest.digest_size
        while left > 0 and (chunk := stream.read(min(left, 1 << 24))):
            digest.update(chunk)
            left -= len(chunk)
        if left or stream.read() != digest.digest():
            raise DatasetError(f"HCPE3 input state is corrupt: {path}")
        stream.seek(0)
        if stream.read(len(_STATE_MAGIC)) != _STATE_MAGIC:
            raise DatasetError(f"unsupported HCPE3 input state: {path}")
        try:
            header = json.loads(stream.read(int.from_bytes(stream.read(8), "little")))
            version, internal, gauss = header["rng"]
            rows = header["rows"]

            def natural(value):
                return type(value) is int and value >= 0

            if not (
                natural(rows) and natural(header["position"]) and type(header["fingerprint"]) is str
                and all(type(header[key]) is bool for key in ("draining", "mixed_values", "auxiliary"))
                and all(natural(value) for value in header["remaining"])
                and all(head is None or len(head) == 2 and all(map(natural, head)) for head in header["heads"])
                and version == 3 and gauss is None and len(internal) == 625 and all(map(natural, internal))
            ):
                raise ValueError("invalid header")
            buffer = read_packed_frames(
                stream, rows, mixed_values=header["mixed_values"], auxiliary=header["auxiliary"],
            )
            state = MixState(
                header["fingerprint"], header["position"], (version, tuple(internal), gauss),
                tuple(header["remaining"]), tuple(None if head is None else tuple(head) for head in header["heads"]),
                buffer, header["draining"], header["mixed_values"], header["auxiliary"],
            )
        except (KeyError, TypeError, ValueError, struct.error) as error:
            raise DatasetError(f"invalid HCPE3 input state: {path}") from error
        if stream.tell() != size - digest.digest_size:
            raise DatasetError(f"invalid HCPE3 input state: {path}")
    return state


def _supports_native_skip(encoder):
    try:
        result = subprocess.run(
            [encoder, "--help"], stdin=subprocess.DEVNULL, capture_output=True, timeout=_EXIT_TIMEOUT,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return result.returncode == 0 and b"--skip-games" in result.stdout


def _check_state(state, config, archives, fingerprint, start_row):
    counts = config["archive_rows"]
    if state.fingerprint != fingerprint:
        return "it belongs to another input manifest"
    if state.position > start_row:
        return "it is ahead of the resume cursor"
    if (
        len(state.remaining) != len(counts) or len(state.heads) != len(counts)
        or any(not 0 <= left <= count for left, count in zip(state.remaining, counts))
        or any((head is None) != (left == 0) for head, left in zip(state.heads, state.remaining))
        or state.position + len(state.buffer) + sum(state.remaining) != sum(counts)
        or not state.draining and len(state.buffer) != config["shuffle_buffer_rows"]
        or state.draining and sum(state.remaining)
        or state.mixed_values != _mixed_values(archives)
        or state.auxiliary != config.get("auxiliary_targets", False)
    ):
        return "it does not match the manifest"
    return None


def _open_heads(encoder, config, archives, protected, protected_games, starts, stack):
    """各原本を開き、最初に取り出す行と、その行の位置を書く cursor を返す。

    ``starts`` は保存した状態の各原本の次の行の位置で、None なら先頭から開く。
    """
    count = len(archives)
    sources, heads, cursors = [None] * count, [None] * count, [[0, 0] for _ in range(count)]
    if starts is None:
        for index, archive in enumerate(archives):
            rows = _archive_rows(encoder, archive, config, protected, protected_games, cursor=cursors[index])
            stack.callback(rows.close)
            sources[index] = rows
            heads[index] = next(rows, None)
            if (heads[index] is None) != (config["archive_rows"][index] == 0):
                raise DatasetError(f"HCPE3 archive row count does not match archive_rows: {archive.path}")
        return sources, heads, cursors
    native = _supports_native_skip(encoder)
    opened = [index for index, head in enumerate(starts) if head is not None]
    for index in opened:
        rows = _archive_rows(
            encoder, archives[index], config, protected, protected_games,
            start=starts[index], cursor=cursors[index], native_skip=native,
        )
        stack.callback(rows.close)
        sources[index] = rows
    if opened:
        # 各原本の読み飛ばしを別々の子プロセスで同時に進める。
        with ThreadPoolExecutor(max_workers=min(len(opened), os.cpu_count() or 1)) as executor:
            futures = [executor.submit(next, sources[index], None) for index in opened]
            for index, future in zip(opened, futures):
                heads[index] = future.result()
                if heads[index] is None:
                    raise DatasetError(f"HCPE3 archive row count does not match archive_rows: {archives[index].path}")
    return sources, heads, cursors


def _mixed_rows(encoder, config, archives, protected, protected_games, fingerprint, state=None, marks=None):
    """各原本の残り行数に比例して混ぜ、置き場で混ぜ直した行を返す。``state`` があればその位置から続ける。"""
    size = config["shuffle_buffer_rows"]
    rng = random.Random(config["seed"])
    mixed_values = _mixed_values(archives)
    auxiliary = config.get("auxiliary_targets", False)
    if state is None:
        remaining, buffer, draining, position = config["archive_rows"].copy(), None, False, 0
        starts = None
    else:
        rng.setstate(state.rng)
        remaining, buffer, draining, position = list(state.remaining), list(state.buffer), state.draining, state.position
        starts = state.heads
        # 置き場の行は buffer に移したので、置き場から外れた行が解放されるよう状態の参照を手放す。
        state = None

    wanted = marks._next(position + 1) if marks is not None else -1

    def mark(heads_at, rows, start=0):
        nonlocal wanted
        marks._add(MixState(
            fingerprint, position, rng.getstate(), tuple(remaining), tuple(heads_at), rows[start:], draining,
            mixed_values, auxiliary,
        ))
        wanted = marks._next(position + 1)

    if not draining:
        total = sum(remaining)
        tree = _fenwick(remaining)
        with ExitStack() as stack:
            sources, heads, cursors = _open_heads(encoder, config, archives, protected, protected_games, starts, stack)
            heads_at = [tuple(cursor) if head is not None else None for head, cursor in zip(heads, cursors)]

            def take():
                nonlocal total
                if not total:
                    return None
                index = _proportional_draw(rng, tree, total)
                total -= 1
                remaining[index] -= 1
                row = heads[index]
                head = next(sources[index], None)
                if (head is None) != (remaining[index] == 0):
                    raise DatasetError(f"HCPE3 archive row count does not match archive_rows: {archives[index].path}")
                heads[index] = head
                heads_at[index] = tuple(cursors[index]) if head is not None else None
                return row

            if buffer is None:
                buffer = []
                while len(buffer) < size and (row := take()) is not None:
                    buffer.append(row)
            while True:
                row = take()
                if row is None:
                    break
                slot = rng.randrange(size)
                previous = buffer[slot]
                buffer[slot] = row
                position += 1
                # 返す前に控える。消費側は必要な行数だけ取って止まり、次の行を求めないことがある。
                if position == wanted:
                    mark(heads_at, buffer)
                yield previous
        rng.shuffle(buffer)
        draining = True
    heads_at = [None] * len(archives)
    for index, row in enumerate(buffer):
        position += 1
        if position == wanted:
            mark(heads_at, buffer, index + 1)
        yield row


def _ordered_rows(
    root, encoder, config, archives, protected, protected_games, fingerprint, start_row, state=None, marks=None,
):
    if "archive_rows" in config:
        total = sum(config["archive_rows"])
        if start_row > total:
            raise DatasetError("HCPE3 resume cursor exceeds the dataset")
        if start_row and start_row == total:
            return
        if state is not None and (reason := _check_state(state, config, archives, fingerprint, start_row)):
            print(f"warning: ignoring the saved HCPE3 input state because {reason}", file=sys.stderr)
            state = None
        if state is not None:
            start_row -= state.position
        rows = _mixed_rows(encoder, config, archives, protected, protected_games, fingerprint, state, marks)
        # 読み出しの generator が置き場を移した後に状態が解放されるよう、ここでは持たない。
        state = None
        with closing(rows):
            while start_row:
                skip = min(start_row, maxsize)
                deque(islice(rows, skip), maxlen=0)
                start_row -= skip
            yield from rows
        return

    index = root.with_name(f"{root.name}.counts") / fingerprint
    index.mkdir(parents=True, exist_ok=True)
    interleave = config.get("interleave_archives", 1)
    for offset in range(0, len(archives), interleave):
        group = archives[offset:offset + interleave]
        if start_row:
            counts = [_cached_count(index, archive) for archive in group]
            if None not in counts and start_row >= sum(counts):
                start_row -= sum(counts)
                continue
        blocks = _mixed_blocks(encoder, group, config, protected, protected_games, index)
        try:
            for block in blocks:
                skip = min(start_row, len(block))
                start_row -= skip
                yield from islice(block, skip, None)
        finally:
            blocks.close()
    if start_row:
        raise DatasetError("HCPE3 resume cursor exceeds the dataset")


def iter_hcpe3_batches(path, batch_size, *, start_row=0, expected_fingerprint=None, state=None, marks=None):
    """``state`` は保存した比例混合の状態で、``marks`` は比例混合の状態を控える先。どちらも比例混合の時だけ効く。"""
    if type(batch_size) is not int or not 1 <= batch_size <= MAX_BATCH_SIZE:
        raise DatasetError("invalid HCPE3 batch size")
    if type(start_row) is not int or start_row < 0:
        raise DatasetError("invalid HCPE3 resume cursor")
    root, encoder, config, archives, protected, protected_games, _, fingerprint = _manifest(path)
    if expected_fingerprint is not None and expected_fingerprint != fingerprint:
        raise DatasetError("HCPE3 input changed before opening the training stream")
    rows = _ordered_rows(
        root, encoder, config, archives, protected, protected_games, fingerprint, start_row, state, marks,
    )
    state = None
    try:
        for columns, count in assemble_shards(rows, batch_size, policy_temperature=config.get("policy_temperature", 1.0)):
            scratch = _scratch(count, auxiliary="opponent_labels" in columns)
            width = _append(scratch, 0, columns, 0, count)
            yield _batch(scratch, count, width)
    finally:
        rows.close()


def _count_archive(path, index, fingerprint):
    _, encoder, config, archives, protected, protected_games, _, current = _manifest(path)
    if current != fingerprint:
        raise DatasetError("HCPE3 input manifest changed while counting rows")
    rows = _archive_rows(encoder, archives[index], config, protected, protected_games)
    try:
        return sum(1 for _ in rows)
    finally:
        rows.close()


def count_archive_rows(path, *, jobs=1):
    """manifest の各原本について、manifest の除外設定を適用した後の行数を原本の順に返す。"""
    if type(jobs) is not int or jobs < 1:
        raise DatasetError("jobs must be a positive integer")
    manifest = _manifest(path)
    count, fingerprint = len(manifest[3]), manifest[7]
    with ProcessPoolExecutor(max_workers=min(jobs, count)) as executor:
        rows = list(executor.map(_count_archive, [path] * count, range(count), [fingerprint] * count))
    if _manifest(path)[7] != fingerprint:
        raise DatasetError("HCPE3 input manifest changed while counting rows")
    return rows


def main(argv=None):
    parser = argparse.ArgumentParser(description="HCPE3 stream manifest の補助コマンド。")
    commands = parser.add_subparsers(dest="command", required=True)
    count = commands.add_parser("count-rows", help="archive_rows に書く、除外後の原本ごとの行数を数える")
    count.add_argument("--manifest", required=True)
    count.add_argument("--jobs", type=int, default=1, help="同時に数える原本の数")
    args = parser.parse_args(argv)
    try:
        rows = count_archive_rows(args.manifest, jobs=args.jobs)
    except (ValueError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    print(json.dumps({"archive_rows": rows}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
