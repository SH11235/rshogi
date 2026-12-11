"""HCPE3 の対局境界付き学習行を逐次読む。"""

from collections.abc import Iterator
from dataclasses import dataclass
from itertools import islice
from struct import Struct, unpack_from
from typing import BinaryIO

import numpy as np

from .contract import MAX_LEGAL_LABELS, POLICY_SIZE, TOKEN_COUNT, TOKEN_ID_RANGES


_MAGIC = b"RSDLHC01"
_MIXED_VALUE_MAGIC = b"RSDLHC02"
_AUXILIARY_MAGIC = b"RSDLHC03"
_AUXILIARY_MIXED_VALUE_MAGIC = b"RSDLHC04"
_GAME = Struct("<32sHH")
_POSITION = Struct(f"<H{TOKEN_COUNT}sHHHB")
_MIXED_POSITION = Struct(f"<H{TOKEN_COUNT}sHHHf")
_AUXILIARY_POSITION = Struct(f"<H{TOKEN_COUNT}sHHHBHHB")
_AUXILIARY_MIXED_POSITION = Struct(f"<H{TOKEN_COUNT}sHHHfHHB")
_LAYOUTS = {
    _MAGIC: (False, _POSITION),
    _MIXED_VALUE_MAGIC: (True, _MIXED_POSITION),
    _AUXILIARY_MAGIC: (False, _AUXILIARY_POSITION),
    _AUXILIARY_MIXED_VALUE_MAGIC: (True, _AUXILIARY_MIXED_POSITION),
}
_NO_NEXT_MOVE = 0xFFFF
# 終局理由フラグとして受け付ける bit: 千日手 0x4、入玉宣言 0x8、最大手数 0x10。
_END_FLAGS = 0x1C
_TOKEN_MINIMUM, _TOKEN_MAXIMUM = np.asarray(TOKEN_ID_RANGES, dtype=np.uint8).T
_ASSEMBLY_ROWS = 512


class Hcpe3RowsError(ValueError):
    """対局または学習行の構造が不正。"""


@dataclass(frozen=True, slots=True)
class GameFrame:
    """対局の識別子、着手数、直後に続く学習行数。"""

    key: bytes
    move_count: int
    row_count: int


@dataclass(frozen=True, slots=True)
class PolicyFrame:
    """実着手と訪問数を保持する、手番基準の学習行。"""

    ply: int
    played: int
    tokens: bytes
    value: float
    legal_labels: tuple[int, ...]
    candidate_visits: tuple[int, ...]

    def to_record(self) -> dict:
        """教師 shard が受け付ける行へ変換する。"""
        visits = self.candidate_visits
        policy = [[visits[index], visits[index + 1]] for index in range(0, len(visits), 2)]
        return {
            "tokens": list(self.tokens), "legal_labels": list(self.legal_labels), "policy": policy, "value": self.value,
            "ply": self.ply + 1,
        }


@dataclass(frozen=True, slots=True)
class PackedPolicyFrame:
    """``auxiliary`` は ``(相手の次の手のラベル または -1, 終局までの手数, 終局理由フラグ)``。"""

    ply: int
    played: int
    tokens: bytes
    value: float
    legal_count: int
    payload: bytes
    auxiliary: tuple[int, int, int] | None = None


def _complete(stream: BinaryIO, data: bytes, length: int) -> bytes:
    if len(data) == length:
        return data
    result = bytearray(data)
    while len(result) < length:
        chunk = stream.read(length - len(result))
        if not chunk:
            raise Hcpe3RowsError("truncated HCPE3 policy stream")
        result.extend(chunk)
    return bytes(result)


def _read(stream: BinaryIO, length: int) -> bytes:
    return _complete(stream, stream.read(length), length)


def _skip_games(stream: BinaryIO, position: Struct, count: int) -> None:
    # 読み済みの範囲なので行は検査せず、長さの欄だけを読んで飛ばす。
    lengths = Struct("<HH")
    offset = 4 + TOKEN_COUNT
    for _ in range(count):
        raw = stream.read(_GAME.size)
        if not raw:
            raise Hcpe3RowsError("HCPE3 policy stream ended before the skipped games")
        _, _, row_count = _GAME.unpack(_complete(stream, raw, _GAME.size))
        for _ in range(row_count):
            legal_count, visit_count = lengths.unpack_from(_read(stream, position.size), offset)
            _read(stream, 2 * legal_count + 4 * visit_count)


def iter_packed_frames(
    stream: BinaryIO, *, mixed_values: bool | None = None, auxiliary: bool | None = None, skip_games: int = 0,
) -> Iterator[GameFrame | PackedPolicyFrame]:
    """``skip_games`` を渡すと、先頭のその数の対局を返さずに読み飛ばす。"""
    magic = _read(stream, len(_MAGIC))
    if magic not in _LAYOUTS:
        raise Hcpe3RowsError("unsupported HCPE3 policy stream")
    mixed, position = _LAYOUTS[magic]
    has_auxiliary = magic in (_AUXILIARY_MAGIC, _AUXILIARY_MIXED_VALUE_MAGIC)
    if mixed_values is not None and mixed_values != mixed:
        raise Hcpe3RowsError("HCPE3 value stream does not match the requested target")
    if auxiliary is not None and auxiliary != has_auxiliary:
        raise Hcpe3RowsError("HCPE3 auxiliary targets do not match the requested stream")
    _skip_games(stream, position, skip_games)
    while raw := stream.read(_GAME.size):
        key, move_count, row_count = _GAME.unpack(_complete(stream, raw, _GAME.size))
        if row_count > move_count:
            raise Hcpe3RowsError("more policy rows than HCPE3 moves")
        yield GameFrame(key, move_count, row_count)
        previous_ply = -1
        for _ in range(row_count):
            fields = position.unpack(_read(stream, position.size))
            ply, tokens, played, legal_count, visit_count, result = fields[:6]
            value = result if mixed else result / 2
            if (
                not previous_ply < ply < move_count or played >= POLICY_SIZE or not 0 <= value <= 1
                or not 0 < visit_count <= legal_count <= MAX_LEGAL_LABELS
            ):
                raise Hcpe3RowsError("invalid HCPE3 policy row")
            previous_ply = ply
            auxiliary_targets = None
            if has_auxiliary:
                next_move, moves_left, end_flags = fields[6:]
                last = moves_left == 1
                if (
                    ply + moves_left != move_count or end_flags & ~_END_FLAGS
                    or last != (next_move == _NO_NEXT_MOVE) or not (last or next_move < POLICY_SIZE)
                ):
                    raise Hcpe3RowsError("invalid HCPE3 auxiliary targets")
                auxiliary_targets = (-1 if last else next_move, moves_left, end_flags)
            payload = _read(stream, 2 * legal_count + 4 * visit_count)
            yield PackedPolicyFrame(ply, played, tokens, value, legal_count, payload, auxiliary_targets)


def _row_layout(mixed_values: bool, auxiliary: bool) -> Struct:
    magic = {
        (False, False): _MAGIC, (True, False): _MIXED_VALUE_MAGIC,
        (False, True): _AUXILIARY_MAGIC, (True, True): _AUXILIARY_MIXED_VALUE_MAGIC,
    }[mixed_values, auxiliary]
    return _LAYOUTS[magic][1]


def write_packed_frames(
    stream: BinaryIO, frames: list[PackedPolicyFrame], *, mixed_values: bool, auxiliary: bool,
) -> None:
    """学習行を復号器の出力と同じ行の形で書く。対局ヘッダーは書かない。"""
    position = _row_layout(mixed_values, auxiliary)
    chunk = bytearray()
    for frame in frames:
        visit_count = (len(frame.payload) - 2 * frame.legal_count) // 4
        result = frame.value if mixed_values else round(frame.value * 2)
        fields = (frame.ply, frame.tokens, frame.played, frame.legal_count, visit_count, result)
        if auxiliary:
            next_move, moves_left, end_flags = frame.auxiliary
            fields += (_NO_NEXT_MOVE if next_move < 0 else next_move, moves_left, end_flags)
        chunk += position.pack(*fields)
        chunk += frame.payload
        if len(chunk) >= 1 << 20:
            stream.write(chunk)
            chunk.clear()
    stream.write(chunk)


def read_packed_frames(
    stream: BinaryIO, count: int, *, mixed_values: bool, auxiliary: bool,
) -> list[PackedPolicyFrame]:
    """``write_packed_frames`` が書いた ``count`` 行を読む。``stream`` は seek できること。"""
    position = _row_layout(mixed_values, auxiliary)
    unpack, size = position.unpack_from, position.size
    lengths = Struct("<HH").unpack_from
    frames, data, offset = [], b"", 0
    while len(frames) < count:
        available = len(data) - offset
        needed = size
        if available >= size:
            legal_count, visit_count = lengths(data, offset + 4 + TOKEN_COUNT)
            needed += 2 * legal_count + 4 * visit_count
        if available < needed:
            # 行ごとに stream を読むより、塊で読んで切り出すほうが速い。
            more = stream.read(max(1 << 22, needed - available))
            if not more:
                raise Hcpe3RowsError("truncated HCPE3 rows")
            data, offset = data[offset:] + more, 0
            continue
        fields = unpack(data, offset)
        ply, tokens, played, legal_count = fields[:4]
        targets = None
        if auxiliary:
            next_move, moves_left, end_flags = fields[6:]
            targets = (-1 if next_move == _NO_NEXT_MOVE else next_move, moves_left, end_flags)
        value = fields[5] if mixed_values else fields[5] / 2
        frames.append(PackedPolicyFrame(
            ply, played, tokens, value, legal_count, data[offset + size:offset + needed], targets,
        ))
        offset += needed
    if offset < len(data):
        stream.seek(offset - len(data), 1)
    return frames


def iter_frames(stream: BinaryIO) -> Iterator[GameFrame | PolicyFrame]:
    """対局ヘッダーに続いて、その対局の学習行を順番に返す。"""
    for frame in iter_packed_frames(stream):
        if isinstance(frame, GameFrame):
            yield frame
            continue
        legal = unpack_from(f"<{frame.legal_count}H", frame.payload)
        count = len(frame.payload) // 2 - frame.legal_count
        visits = unpack_from(f"<{count}H", frame.payload, 2 * frame.legal_count)
        if frame.played not in legal:
            raise Hcpe3RowsError("HCPE3 played label is not legal")
        if 0 in visits[1::2]:
            raise Hcpe3RowsError("HCPE3 policy visit counts must be positive")
        yield PolicyFrame(frame.ply, frame.played, frame.tokens, frame.value, legal, visits)


def _offsets(lengths):
    return np.concatenate((np.zeros(1, dtype="<u8"), np.cumsum(lengths, dtype="<u8")))


def _policy_weights(visits, lengths, temperature):
    weights = visits.astype(np.float64)
    if temperature == 1.0:
        return weights
    starts = _offsets(lengths)[:-1].astype(np.intp)
    largest = np.repeat(np.maximum.reduceat(weights, starts), lengths)
    if temperature == 0.0:
        indices = np.arange(weights.size)
        first = np.minimum.reduceat(np.where(weights == largest, indices, weights.size), starts)
        return (indices == np.repeat(first, lengths)).astype(np.float64)
    return np.power(weights / largest, 1.0 / temperature)


def _assemble(rows, policy_temperature):
    tokens = np.frombuffer(b"".join(row.tokens for row in rows), dtype=np.uint8).reshape(-1, TOKEN_COUNT)
    if np.any(tokens < _TOKEN_MINIMUM) or np.any(tokens > _TOKEN_MAXIMUM):
        raise Hcpe3RowsError("HCPE3 tokens are outside the allowed ranges")
    legal_lengths = [row.legal_count for row in rows]
    visit_lengths = [(len(row.payload) - 2 * row.legal_count) // 4 for row in rows]
    legal = np.frombuffer(b"".join(row.payload[:2 * row.legal_count] for row in rows), dtype="<u2")
    visits = np.frombuffer(b"".join(row.payload[2 * row.legal_count:] for row in rows), dtype="<u2").reshape(-1, 2)
    if np.any(legal >= POLICY_SIZE) or np.any(visits[:, 0] >= POLICY_SIZE):
        raise Hcpe3RowsError("HCPE3 label is out of range")
    row_keys = np.arange(len(rows), dtype=np.int32) * POLICY_SIZE
    legal_keys = np.repeat(row_keys, legal_lengths) + legal
    visit_keys = np.repeat(row_keys, visit_lengths) + visits[:, 0]
    legal_offsets = _offsets(legal_lengths)
    row_starts = legal_offsets[:-1].astype(np.int32)
    ranks = np.arange(1, legal.size + 1, dtype=np.int32) - np.repeat(row_starts, legal_lengths)
    legal_by_row_label = np.zeros(len(rows) * POLICY_SIZE, dtype=np.uint16)
    legal_by_row_label[legal_keys] = ranks
    played = np.fromiter((row.played for row in rows), dtype="<u2", count=len(rows))
    if np.any(played >= POLICY_SIZE) or np.any(legal_by_row_label[row_keys + played] == 0):
        raise Hcpe3RowsError("HCPE3 played label is not legal")
    positions = legal_by_row_label[visit_keys]
    if np.any(positions == 0):
        raise Hcpe3RowsError("HCPE3 candidate is not legal")
    if np.any(legal_by_row_label[legal_keys] != ranks) or np.unique(visit_keys).size != visit_keys.size:
        raise Hcpe3RowsError("HCPE3 labels contain duplicates")
    weights = visits[:, 1]
    if np.any(weights == 0):
        raise Hcpe3RowsError("HCPE3 policy visit counts must be positive")
    weights = _policy_weights(weights, visit_lengths, policy_temperature)
    totals = np.add.reduceat(weights, _offsets(visit_lengths)[:-1].astype(np.intp))
    target = np.zeros(legal.size, dtype="<f4")
    indices = np.repeat(row_starts, visit_lengths) + positions - 1
    target[indices] = weights / np.repeat(totals, visit_lengths)
    columns = {
        "tokens": tokens,
        "values": np.fromiter((row.value for row in rows), dtype="<f4", count=len(rows)),
        "policy_present": np.ones(len(rows), dtype=np.bool_),
        "legal_offsets": legal_offsets,
        "legal_indices": legal,
        "policy_targets": target,
        # 学習行の ply は対局の開始局面から数えた手の番号なので、局面の手数はその次。
        "plies": np.fromiter((min(row.ply + 1, 0xFFFF) for row in rows), dtype="<u2", count=len(rows)),
    }
    if rows[0].auxiliary is not None:
        columns.update(_auxiliary_columns(rows))
    elif any(row.auxiliary is not None for row in rows):
        raise Hcpe3RowsError("HCPE3 rows mix auxiliary and plain layouts")
    return columns


def _auxiliary_columns(rows):
    if any(row.auxiliary is None for row in rows):
        raise Hcpe3RowsError("HCPE3 rows mix auxiliary and plain layouts")
    opponent, moves_left, end_flags = zip(*(row.auxiliary for row in rows))
    return {
        "opponent_labels": np.asarray(opponent, dtype="<i2"),
        "moves_left": np.asarray(moves_left, dtype="<u2"),
        "end_flags": np.asarray(end_flags, dtype=np.uint8),
    }


def assemble_shards(frames: Iterator[PackedPolicyFrame], shard_records: int, *, policy_temperature: float = 1.0):
    """学習行を検証し、shardごとの配列にまとめる。"""
    while True:
        blocks, offset, size = [], 0, 0
        while size < shard_records:
            rows = list(islice(frames, min(_ASSEMBLY_ROWS, shard_records - size)))
            if not rows:
                break
            block = _assemble(rows, policy_temperature)
            block["legal_offsets"] += offset
            if blocks:
                block["legal_offsets"] = block["legal_offsets"][1:]
            size += len(rows)
            offset += block["legal_indices"].size
            blocks.append(block)
        if not blocks:
            return
        columns = blocks[0] if len(blocks) == 1 else {
            key: np.concatenate([block[key] for block in blocks]) for key in blocks[0]
        }
        yield columns, size
        if size < shard_records:
            return
