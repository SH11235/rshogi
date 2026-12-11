import io
import os
from pathlib import Path
import signal
import struct
import subprocess
import unittest
from unittest import mock

from rshogi_dl.hcpe3_rows import (
    GameFrame, Hcpe3RowsError, PackedPolicyFrame, PolicyFrame, assemble_shards, iter_frames, iter_packed_frames,
)
from rshogi_dl.sharded import (
    DatasetError, compress_dataset, convert_hcpe3, convert_records, iter_batches, verify_dataset,
)

from .support import artifact_tempdir, empty_board_tokens


def source_stream(*, played=13, visits=(46, 19)) -> bytes:
    return (
        b"RSDLHC01" + struct.pack("<32sHH", b"a" * 32, 0, 0)
        + struct.pack("<32sHH", b"b" * 32, 2, 1)
        + struct.pack("<H", 1) + bytes(empty_board_tokens())
        + struct.pack("<HHHB", played, 2, len(visits) // 2, 2)
        + struct.pack(f"<{2 + len(visits)}H", 13, 46, *visits)
    )


def auxiliary_stream(*, mixed=False, rows=((1, 77, 2, 8), (2, 0xFFFF, 1, 8))) -> bytes:
    """終局まで 3 手の対局の、補助列つきの行。``rows`` は (手数番号, 相手の次の手, 終局までの手数, 理由)。"""
    value = struct.pack("<f", 0.25) if mixed else bytes([2])
    frames = [b"RSDLHC04" if mixed else b"RSDLHC03", struct.pack("<32sHH", b"c" * 32, 3, len(rows))]
    for ply, opponent, moves_left, flags in rows:
        frames += [
            struct.pack("<H", ply), bytes(empty_board_tokens()), struct.pack("<HHH", 13, 2, 1), value,
            struct.pack("<HHB", opponent, moves_left, flags), struct.pack("<4H", 13, 46, 13, 3),
        ]
    return b"".join(frames)


def policy_frame(tokens, legal, visits):
    payload = struct.pack(f"<{len(legal) + len(visits)}H", *legal, *visits)
    return PackedPolicyFrame(0, 1, tokens, 0.5, len(legal), payload)


class ShortReader(io.BytesIO):
    def read(self, size=-1):
        return super().read(min(3, size) if size >= 0 else size)


class Hcpe3RowsTest(unittest.TestCase):
    def test_shard_offsets_cross_assembly_blocks(self):
        row = policy_frame(bytes(empty_board_tokens()), (3, 1, 5), (5, 2, 3, 1))
        (columns, count), = assemble_shards(iter([row] * 4097), 5000)
        self.assertEqual(count, 4097)
        self.assertEqual(columns["legal_offsets"][-3:].tolist(), [12285, 12288, 12291])
        self.assertEqual(columns["legal_indices"][-3:].tolist(), [3, 1, 5])
        for got, want in zip(columns["policy_targets"][-3:], (1 / 3, 0.0, 2 / 3), strict=True):
            self.assertAlmostEqual(float(got), want)

    def test_visit_temperature_preserves_tie_order_and_normalizes(self):
        row = policy_frame(bytes(empty_board_tokens()), (3, 1, 5), (5, 6, 3, 6, 1, 3))
        for temperature, expected in ((0.0, [0, 0, 1]), (1.0, [0.4, 0.2, 0.4]), (0.5, [4/9, 1/9, 4/9])):
            with self.subTest(temperature=temperature):
                (columns, _), = assemble_shards(iter([row]), 8, policy_temperature=temperature)
                for got, want in zip(columns["policy_targets"], expected, strict=True):
                    self.assertAlmostEqual(float(got), want)

    def test_mixed_value_stream_receipt(self):
        old = source_stream()
        value_offset = len(old) - 9
        mixed = b"RSDLHC02" + old[8:value_offset] + struct.pack("<f", 0.73) + old[value_offset + 1:]
        row = list(iter_packed_frames(io.BytesIO(mixed), mixed_values=True))[-1]
        self.assertAlmostEqual(row.value, 0.73)
        with self.assertRaisesRegex(Hcpe3RowsError, "requested target"):
            list(iter_packed_frames(io.BytesIO(old), mixed_values=True))
        invalid = mixed[:value_offset] + struct.pack("<f", float("nan")) + mixed[value_offset + 4:]
        with self.assertRaisesRegex(Hcpe3RowsError, "invalid HCPE3 policy row"):
            list(iter_packed_frames(io.BytesIO(invalid), mixed_values=True))

    def test_auxiliary_stream_keeps_next_move_remaining_plies_and_end_flags(self):
        for mixed in (False, True):
            with self.subTest(mixed=mixed):
                rows = [frame for frame in iter_packed_frames(io.BytesIO(auxiliary_stream(mixed=mixed)), auxiliary=True)
                        if isinstance(frame, PackedPolicyFrame)]
                self.assertEqual([row.auxiliary for row in rows], [(77, 2, 8), (-1, 1, 8)])
                self.assertEqual(rows[0].value, 0.25 if mixed else 1.0)
                (columns, count), = assemble_shards(iter(rows), 4)
                self.assertEqual(count, 2)
                self.assertEqual(columns["opponent_labels"].tolist(), [77, -1])
                self.assertEqual(columns["moves_left"].tolist(), [2, 1])
                self.assertEqual(columns["end_flags"].tolist(), [8, 8])
        plain = [frame for frame in iter_packed_frames(io.BytesIO(source_stream()), auxiliary=False)]
        self.assertIsNone(plain[-1].auxiliary)
        (columns, _), = assemble_shards(iter(plain[-1:]), 4)
        self.assertNotIn("opponent_labels", columns)
        with self.assertRaisesRegex(Hcpe3RowsError, "auxiliary targets do not match"):
            list(iter_packed_frames(io.BytesIO(source_stream()), auxiliary=True))
        with self.assertRaisesRegex(Hcpe3RowsError, "mix auxiliary"):
            list(assemble_shards(iter([rows[0], plain[-1]]), 4))
        for invalid in (
            ((1, 77, 1, 8), (2, 0xFFFF, 1, 8)),
            ((1, 77, 2, 1), (2, 0xFFFF, 1, 8)),
            ((1, 0xFFFF, 2, 8), (2, 0xFFFF, 1, 8)),
            ((1, 77, 2, 8), (2, 77, 1, 8)),
            ((1, 2187, 2, 8), (2, 0xFFFF, 1, 8)),
        ):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(Hcpe3RowsError, "auxiliary targets"):
                list(iter_packed_frames(io.BytesIO(auxiliary_stream(rows=invalid))))

    def test_auxiliary_conversion_stores_columns_and_survives_compression(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            source = root / "game.hcpe3"
            source.write_bytes(b"immutable")
            with mock.patch("rshogi_dl.sharded.subprocess.Popen") as popen:
                child = popen.return_value.__enter__.return_value
                child.stdout = io.BytesIO(auxiliary_stream())
                child.wait.return_value = child.poll.return_value = 0
                manifest = convert_hcpe3([source], root / "auxiliary", encoder="tool", auxiliary_targets=True)
            self.assertEqual(popen.call_args.args[0], ["tool", "--auxiliary-targets", source])
            compress_dataset(root / "auxiliary", root / "compressed")
            self.assertEqual(verify_dataset(root / "auxiliary"), manifest)
            for dataset in ("auxiliary", "compressed"):
                with self.subTest(dataset=dataset):
                    batch, = iter_batches(root / dataset, 4)
                    self.assertEqual(batch.opponent_label.tolist(), [77, -1])
                    self.assertEqual(batch.moves_left.tolist(), [2.0, 1.0])
                    self.assertEqual(batch.end_flags.tolist(), [8, 8])

    def test_shard_assembly_rejects_invalid_tokens_and_labels(self):
        tokens = bytes(empty_board_tokens())
        for row, message in (
            (policy_frame(b"\xff" + tokens[1:], (1, 2), (1, 1)), "tokens"),
            (policy_frame(tokens, (1, 2), (3, 1)), "not legal"),
            (policy_frame(tokens, (1, 1), (1, 1)), "duplicates"),
            (policy_frame(tokens, (1, 2), (1, 1, 1, 2)), "duplicates"),
        ):
            with self.subTest(message=message), self.assertRaisesRegex(Hcpe3RowsError, message):
                list(assemble_shards(iter([row]), 4))

    def test_empty_game_and_positive_visit_row_survive_short_reads(self):
        first, second, row = list(iter_frames(ShortReader(source_stream())))
        self.assertEqual(first, GameFrame(b"a" * 32, 0, 0))
        self.assertEqual(second, GameFrame(b"b" * 32, 2, 1))
        self.assertIsInstance(row, PolicyFrame)
        self.assertEqual((row.ply, row.played), (1, 13))
        self.assertEqual(row, PolicyFrame(1, 13, bytes(empty_board_tokens()), 1.0, (13, 46), (46, 19)))
        self.assertEqual(row.to_record(), {
            "tokens": list(empty_board_tokens()), "legal_labels": [13, 46], "policy": [[46, 19]], "value": 1.0,
        })

    def test_rejects_truncated_last_record(self):
        with self.assertRaisesRegex(Hcpe3RowsError, "truncated"):
            list(iter_frames(io.BytesIO(source_stream()[:-1])))

    def test_many_source_names_fit_the_manifest(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            sources = [root / f"games-{index:04}.hcpe3" for index in range(20)]
            for source in sources:
                source.write_bytes(b"game")
            with mock.patch("rshogi_dl.sharded.subprocess.Popen") as popen:
                child = popen.return_value.__enter__.return_value
                child.stdout = io.BytesIO(source_stream())
                child.wait.return_value = child.poll.return_value = 0
                result = convert_hcpe3(sources, root / "dataset", encoder="tool")
                popen.assert_called_once_with(["tool", *sources], stdout=subprocess.PIPE)
            self.assertEqual(result["source_name"], "HCPE3 (20 files)")
            self.assertEqual(result["source_size"], 80)
            if os.name == "posix":
                unnamed = root / " "
                unnamed.write_bytes(b"game")
                with mock.patch("rshogi_dl.sharded.subprocess.Popen") as popen:
                    child = popen.return_value.__enter__.return_value
                    child.stdout = io.BytesIO(source_stream())
                    child.wait.return_value = child.poll.return_value = 0
                    result = convert_hcpe3([unnamed], root / "unnamed", encoder="tool")
                self.assertEqual(verify_dataset(root / "unnamed"), result)

    def test_rejects_illegal_played_labels_and_zero_visits(self):
        for arguments, message in (
            ({"played": 22}, "played label is not legal"),
            ({"visits": (13, 0, 46, 19)}, "visit counts must be positive"),
        ):
            with self.subTest(arguments=arguments), self.assertRaisesRegex(Hcpe3RowsError, message):
                list(iter_frames(io.BytesIO(source_stream(**arguments))))
            rows = (frame for frame in iter_packed_frames(ShortReader(source_stream(**arguments)))
                    if isinstance(frame, PackedPolicyFrame))
            with self.subTest(arguments=arguments), self.assertRaisesRegex(Hcpe3RowsError, message):
                list(assemble_shards(rows, 4))

    def test_conversion_checks_encoder_and_sources_before_manifest_publication(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            source = root / "game.hcpe3"
            source.write_bytes(b"immutable")
            row = list(iter_frames(io.BytesIO(source_stream())))[-1]
            reference = convert_records(
                iter([row.to_record()]), root / "reference", source_name=source.name,
                source_size=source.stat().st_size, shard_records=1,
            )
            for purpose in ("valid", "encoder-error", "source-change"):
                with self.subTest(purpose=purpose), mock.patch("rshogi_dl.sharded.subprocess.Popen") as popen:
                    child = popen.return_value.__enter__.return_value
                    child.stdout = io.BytesIO(source_stream())

                    def finish(*, timeout):
                        if purpose == "source-change":
                            source.write_bytes(b"updated")
                        return int(purpose == "encoder-error")

                    child.wait.side_effect = finish
                    child.poll.return_value = int(purpose == "encoder-error")
                    output = root / purpose
                    if purpose == "valid":
                        self.assertEqual(convert_hcpe3([source], output, encoder="tool", shard_records=1), reference)
                        self.assertEqual(verify_dataset(output), reference)
                    else:
                        with self.assertRaisesRegex(DatasetError, "encoder exited|source changed"):
                            convert_hcpe3([source], output, encoder="tool", shard_records=1)
                        self.assertFalse((output / "manifest.json").exists())

    def test_pipelined_conversion_preserves_shard_order_and_writer_failure(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            source = root / "game.hcpe3"
            source.write_bytes(b"immutable")
            raw = source_stream() + source_stream(visits=(13, 1, 46, 2))[8:]

            def convert(output, pipeline):
                with mock.patch("rshogi_dl.sharded.subprocess.Popen") as popen:
                    child = popen.return_value.__enter__.return_value
                    child.stdout = io.BytesIO(raw)
                    child.wait.return_value = child.poll.return_value = 0
                    return convert_hcpe3([source], root / output, encoder="tool", shard_records=1,
                                         compression_level=3, pipeline_writer=pipeline)

            expected = convert("serial", False)
            self.assertEqual(expected["shard_count"], 2)
            self.assertEqual(convert("pipeline", True), expected)
            self.assertEqual(verify_dataset(root / "pipeline"), expected)
            with mock.patch("rshogi_dl.sharded._write_shard", side_effect=OSError("write failure")):
                with self.assertRaisesRegex(OSError, "write failure"):
                    convert("failed", True)
            self.assertFalse((root / "failed" / "manifest.json").exists())

    @unittest.skipUnless(os.name == "posix", "requires POSIX process signals")
    def test_failed_conversion_reaps_an_encoder_that_ignores_termination(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            source = root / "game.hcpe3"
            source.write_bytes(b"immutable")
            encoder = root / "encoder"
            encoder.write_text(
                "#!/usr/bin/env python3\nimport signal, sys, time\n"
                "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                "sys.stdout.buffer.write(b'INVALID!')\nsys.stdout.buffer.flush()\n"
                "time.sleep(2)\n",
            )
            encoder.chmod(0o700)
            original_popen = subprocess.Popen
            launched = []

            def launch(*args, **kwargs):
                child = original_popen(*args, **kwargs)
                launched.append(child)
                return child

            output = root / "dataset"
            with (
                mock.patch("rshogi_dl.sharded._ENCODER_EXIT_GRACE_SECONDS", 0.05),
                mock.patch("rshogi_dl.sharded.subprocess.Popen", side_effect=launch),
                self.assertRaisesRegex(DatasetError, "unsupported HCPE3"),
            ):
                convert_hcpe3([source], output, encoder=encoder, shard_records=1)
            self.assertEqual(len(launched), 1)
            self.assertEqual(launched[0].returncode, -signal.SIGKILL)
            self.assertFalse((output / "manifest.json").exists())
