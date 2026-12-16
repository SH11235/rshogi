import io
import json
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest import mock

from rshogi_dl.contract import TOKEN_ID_RANGES
from rshogi_dl.data import RecordError, parse_record
from rshogi_dl.hcpe3_jsonl import convert, convert_file, main
from rshogi_dl.hcpe3_rows import Hcpe3RowsError, PolicyFrame, iter_frames
from rshogi_dl.sharded import convert_jsonl, iter_batches


TOKENS = bytes(low for low, _ in TOKEN_ID_RANGES)


def source_stream(*, mixed=False, visit_label=46, visit_count=19, ply=1):
    magic = b"RSDLHC02" if mixed else b"RSDLHC01"
    value = struct.pack("<f", 0.25) if mixed else b"\x02"
    return (
        magic + struct.pack("<32sHH", b"a" * 32, 0, 0)
        + struct.pack("<32sHH", b"b" * 32, 2, 1)
        + struct.pack("<H", ply) + TOKENS + struct.pack("<HHH", 13, 2, 1)
        + value + struct.pack("<4H", 13, 46, visit_label, visit_count)
    )


def output_for(raw, **options):
    output = io.BytesIO()
    convert(io.BytesIO(raw), output, **options)
    return output.getvalue()


class Hcpe3JsonlTest(unittest.TestCase):
    def test_default_bytes_and_value_only_mask_for_both_formats(self):
        for mixed in (False, True):
            with self.subTest(mixed=mixed):
                raw = source_stream(mixed=mixed)
                prior = next(
                    frame.to_record() for frame in iter_frames(io.BytesIO(raw)) if isinstance(frame, PolicyFrame)
                )
                expected = (json.dumps(prior) + "\n").encode("ascii")
                self.assertEqual(output_for(raw), expected)
                self.assertEqual(output_for(raw, value_only=False), expected)
                normal = parse_record(output_for(raw).decode("ascii"))
                value_only = parse_record(output_for(raw, value_only=True).decode("ascii"))
                self.assertEqual(normal.policy, ((46, 19.0),))
                self.assertIsNone(value_only.policy)
                self.assertEqual(value_only.tokens, tuple(TOKENS))
                self.assertEqual(value_only.legal_labels, (13, 46))
                self.assertEqual(value_only.ply, 2)
                self.assertEqual(value_only.value, 0.25 if mixed else 1.0)

    def test_value_only_does_not_hide_invalid_policy_or_boundary_errors(self):
        for option in (False, True):
            for raw, error_type, message in (
                (source_stream(visit_label=33), RecordError, "not a legal label"),
                (source_stream(visit_count=0), Hcpe3RowsError, "must be positive"),
                (source_stream(ply=2), Hcpe3RowsError, "invalid HCPE3 policy row"),
                (source_stream()[:-1], Hcpe3RowsError, "truncated HCPE3"),
                (b"RSDLHC03" + source_stream()[8:], Hcpe3RowsError, "without auxiliary targets"),
                (b"RSDLHC04" + source_stream(mixed=True)[8:], Hcpe3RowsError, "without auxiliary targets"),
            ):
                with self.subTest(value_only=option, message=message):
                    out = io.BytesIO()
                    with self.assertRaisesRegex(error_type, message):
                        convert(io.BytesIO(raw), out, value_only=option)
                    self.assertEqual(out.getvalue(), b"")

    def test_cli_requires_distinct_new_output_file(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "fixture.rows"
            raw = source_stream(mixed=True)
            source.write_bytes(raw)
            output = root / "out.jsonl"
            self.assertEqual(main([str(source), "--output", str(output), "--value-only"]), 0)
            self.assertEqual(output.read_bytes(), output_for(raw, value_only=True))
            for existing in (source, output):
                before = existing.read_bytes()
                with self.assertRaises(FileExistsError):
                    convert_file(source, existing)
                self.assertEqual(existing.read_bytes(), before)
            alias = root / "alias"
            os.link(source, alias)
            with self.assertRaises(FileExistsError):
                convert_file(source, alias)
            self.assertTrue(os.path.samefile(source, alias))
            self.assertEqual(source.read_bytes(), raw)
            self.assertEqual(list(root.glob(".hcpe3-jsonl-*")), [])

    def test_valid_prefix_aborted_by_corrupt_tail_or_interruption_is_not_published(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "fixture.rows"
            output = root / "out.jsonl"
            raw = source_stream()
            source.write_bytes(raw + raw[8:-1])
            # 読み込み末尾の異常で失敗するまでに、最初の正常行は書き出されている。
            prefix = io.BytesIO()
            with self.assertRaisesRegex(Hcpe3RowsError, "truncated HCPE3"):
                convert(io.BytesIO(source.read_bytes()), prefix, value_only=True)
            self.assertEqual(prefix.getvalue(), output_for(raw, value_only=True))
            with self.assertRaisesRegex(Hcpe3RowsError, "truncated HCPE3"):
                convert_file(source, output, value_only=True)
            self.assertFalse(output.exists())

            source.write_bytes(raw)

            def interrupt(encoded, staged, *, value_only):
                convert(encoded, staged, value_only=value_only)
                raise KeyboardInterrupt

            with mock.patch("rshogi_dl.hcpe3_jsonl.convert", side_effect=interrupt):
                with self.assertRaises(KeyboardInterrupt):
                    convert_file(source, output)
            self.assertFalse(output.exists())
            self.assertEqual(list(root.glob(".hcpe3-jsonl-*")), [])
            self.assertEqual(source.read_bytes(), raw)

    def test_source_shrunk_at_complete_game_boundary_is_not_published(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "fixture.rows"
            output = root / "out.jsonl"
            raw = source_stream()
            source.write_bytes(raw + raw[8:])

            def shrink(encoded, staged, *, value_only):
                with source.open("r+b") as writer:
                    writer.truncate(len(raw))
                convert(encoded, staged, value_only=value_only)
                self.assertEqual(staged.tell(), len(output_for(raw, value_only=value_only)))

            with mock.patch("rshogi_dl.hcpe3_jsonl.convert", side_effect=shrink):
                with self.assertRaisesRegex(OSError, "input changed during conversion"):
                    convert_file(source, output, value_only=True)
            self.assertEqual(source.read_bytes(), raw)
            self.assertFalse(output.exists())
            self.assertEqual(list(root.glob(".hcpe3-jsonl-*")), [])

    def test_new_output_claimed_during_conversion_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "fixture.rows"
            output = root / "out.jsonl"
            raw = source_stream()
            source.write_bytes(raw)

            def create_target(encoded, staged, *, value_only):
                convert(encoded, staged, value_only=value_only)
                with output.open("xb") as other_writer:
                    other_writer.write(b"keep")

            with mock.patch("rshogi_dl.hcpe3_jsonl.convert", side_effect=create_target):
                with self.assertRaises(FileExistsError):
                    convert_file(source, output)
            self.assertEqual(output.read_bytes(), b"keep")
            self.assertEqual(source.read_bytes(), raw)
            self.assertEqual(list(root.glob(".hcpe3-jsonl-*")), [])

    def test_existing_shard_reader_preserves_value_only_mask(self):
        with tempfile.TemporaryDirectory() as temp, mock.patch.dict(os.environ, {"SHOGI_DATA": temp}):
            root = Path(temp)
            destination_parent = root / "teachers" / "dl"
            destination_parent.mkdir(parents=True)
            source = root / "fixture.jsonl"
            full = output_for(source_stream(mixed=True))
            masked = output_for(source_stream(mixed=True), value_only=True)
            source.write_bytes(full + masked)
            destination = destination_parent / "fixture"
            convert_jsonl(source, destination)
            batch, = iter_batches(destination, batch_size=2, drop_last=False)
            self.assertEqual(batch.policy_present.tolist(), [True, False])
            self.assertEqual(batch.value.tolist(), [0.25, 0.25])
            self.assertEqual(batch.legal_mask[0].tolist(), batch.legal_mask[1].tolist())
            self.assertEqual(batch.legal_index[0, :2].tolist(), [13, 46])
            self.assertEqual(batch.legal_index[1, :2].tolist(), [13, 46])
            self.assertEqual(batch.policy_target[0, :2].tolist(), [0.0, 1.0])
            self.assertEqual(batch.policy_target[1].count_nonzero().item(), 0)


if __name__ == "__main__":
    unittest.main()
