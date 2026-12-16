"""変換済みの HCPE3 学習行 (RSDLHC01/02) を JSONL として書き出す。

行の value は復号済みの学習目標で、元の cp ではない。
元の終局理由は通常形式にはなく、補助列付きの形式は受け付けない。

入力は変換元の処理が正常終了した後の、変更しないファイルに限る。
末尾マーカーがないため、処理開始前から対局境界で途切れた入力は検出できない。
変換中は開いたファイルのメタデータの変化を調べるが、パスの差し替えや
メタデータを元に戻した変更まで検出するものではない。
"""

import argparse
import errno
import json
import os
from pathlib import Path
import stat
import tempfile
from typing import BinaryIO

from .data import RecordError, validate_record
from .hcpe3_rows import Hcpe3RowsError, PolicyFrame, iter_frames


def convert(source: BinaryIO, output: BinaryIO, *, value_only: bool = False) -> None:
    """通常の HCPE3 学習行を検証し、元の順序で 1 行ずつ書く。"""
    start = source.tell()
    if source.read(8) not in (b"RSDLHC01", b"RSDLHC02"):
        raise Hcpe3RowsError("expected RSDLHC01 or RSDLHC02 without auxiliary targets")
    source.seek(start)
    for frame in iter_frames(source):
        if not isinstance(frame, PolicyFrame):
            continue
        row = frame.to_record()
        validate_record(row)
        if value_only:
            row["policy"] = None
        output.write((json.dumps(row, allow_nan=False) + "\n").encode("ascii"))


def _source_signature(info: os.stat_result) -> tuple[int, int, int, int, int]:
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def convert_file(source: Path, destination: Path, *, value_only: bool = False) -> None:
    """入力を読み取り専用で開き、正常完了した出力だけを新しい名前で公開する。"""
    if os.path.lexists(destination):
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), destination)

    temporary = None
    try:
        with source.open("rb") as encoded:
            before = os.fstat(encoded.fileno())
            if not stat.S_ISREG(before.st_mode):
                raise OSError(errno.EINVAL, "expected a regular RSDLHC01/02 input file", source)
            with tempfile.NamedTemporaryFile(
                mode="wb", dir=destination.parent, prefix=".hcpe3-jsonl-", suffix=".tmp", delete=False,
            ) as output:
                temporary = Path(output.name)
                convert(encoded, output, value_only=value_only)
                output.flush()
                os.fsync(output.fileno())
            if _source_signature(os.fstat(encoded.fileno())) != _source_signature(before):
                raise OSError(errno.EIO, "input changed during conversion", source)
        # 上書き可能な rename には置き換えない。同じディレクトリ内で、名前が空いている時だけ公開する。
        os.link(temporary, destination)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="hcpe3_to_dl_rows の出力を学習用 JSONL に変換する。",
        epilog="入力をすべて検証してから、ハードリンクを使って新しい出力名に公開します。",
    )
    parser.add_argument("source", type=Path, help="変換元が正常終了した、変更しない RSDLHC01/02 ファイル（補助ターゲットなし）")
    parser.add_argument("--output", required=True, type=Path, help="まだ存在しない出力ファイル")
    parser.add_argument("--value-only", action="store_true", help="方策を教師に使わない (policy=null)")
    args = parser.parse_args(argv)
    try:
        convert_file(args.source, args.output, value_only=args.value_only)
    except (Hcpe3RowsError, RecordError, OSError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
