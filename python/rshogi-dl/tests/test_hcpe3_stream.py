from contextlib import closing, contextmanager, redirect_stdout
from hashlib import sha256
import io
import json
import lzma
import os
from pathlib import Path
import random
import shutil
import struct
import subprocess
import unittest
from unittest import mock

import torch

from rshogi_dl import hcpe3_stream
from rshogi_dl.contract import TOKEN_COUNT
from rshogi_dl.hcpe3_stream import FORMAT, hcpe3_dataset_info, iter_hcpe3_batches
from rshogi_dl.sharded import DatasetError

from .support import artifact_tempdir, empty_board_tokens


def _archive(policy_label, game_keys, *, protected_key=None):
    frames = [b"RSDLHC01"]
    tokens = bytes(empty_board_tokens())
    for index, key in enumerate(game_keys):
        label = policy_label + index
        frames.extend((
            struct.pack("<32sHHH", bytes([key]) * 32, 1, 1, 0),
            bytes([tokens[0] + 1]) + tokens[1:] if key == protected_key else tokens,
            struct.pack("<HHHBHHH", label, 1, 1, 2, label, label, 5),
        ))
    return b"".join(frames)


def _auxiliary_archive(game_keys):
    frames = [b"RSDLHC03"]
    tokens = bytes(empty_board_tokens())
    for index, key in enumerate(game_keys):
        frames.extend((
            struct.pack("<32sHHH", bytes([key]) * 32, 2, 1, 0), tokens,
            struct.pack("<HHHBHHBHHH", 7, 1, 1, 2, 40 + index, 2, 4, 7, 7, 5),
        ))
    return b"".join(frames)


def _identity(path):
    return {"path": str(path), "sha256": sha256(path.read_bytes()).hexdigest()}


def _encoder(root, script=None):
    encoder = root / "encoder"
    encoder.write_text(
        "#!/usr/bin/env python3\n"
        "from pathlib import Path\n"
        "import sys\n"
        + (script if script is not None else (
            "content = sys.stdin.buffer.read() if sys.argv[-1] == '-' else Path(sys.argv[-1]).read_bytes()\n"
            "sys.stdout.buffer.write(content)\n"
        ))
    )
    encoder.chmod(0o755)
    return encoder


@contextmanager
def _record_children():
    children = []
    spawn = subprocess.Popen

    def record(*args, **kwargs):
        child = spawn(*args, **kwargs)
        children.append(child)
        return child

    with mock.patch.object(subprocess, "Popen", side_effect=record):
        yield children


@unittest.skipUnless(os.name == "posix" and shutil.which("xz"), "requires an executable fixture and xz")
class Hcpe3StreamTest(unittest.TestCase):
    def test_interleave_protection_and_group_resume(self):
        with artifact_tempdir() as temporary, mock.patch("rshogi_dl.hcpe3_stream._SHUFFLE_ROWS", 4):
            root = Path(temporary)
            encoder = _encoder(root)
            first, second, third = (root / name for name in ("first.hcpe3", "second.hcpe3.xz", "third.hcpe3"))
            first.write_bytes(_archive(13, range(1, 7)))
            second.write_bytes(lzma.compress(_archive(46, (1, 10, 11, 12))))
            third.write_bytes(_archive(57, (20, 21, 22)))
            protected = root / "protected.bin"
            protected.write_bytes(bytes([1]) * 32)
            manifest = root / "input.json"
            config = {
                "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
                "archives": [dict(_identity(path), size=path.stat().st_size) for path in (first, second, third)],
                "protected_tokens": None, "protected_games": _identity(protected), "heldout_modulus": 0,
                "seed": 42, "interleave_archives": 2,
            }
            manifest.write_text(json.dumps(config))
            fingerprint = hcpe3_dataset_info(manifest)["fingerprint"]

            def labels(start):
                batches = iter_hcpe3_batches(manifest, 4, start_row=start, expected_fingerprint=fingerprint)
                return torch.cat([batch.legal_index[:, 0] for batch in batches]).tolist()

            partial = labels(4)
            full = labels(0)
            self.assertEqual(partial, full[4:])
            self.assertCountEqual(full[:4], [14, 15, 47, 48])
            self.assertCountEqual(full[:8], [14, 15, 16, 17, 18, 47, 48, 49])
            self.assertCountEqual(full[8:], [57, 58, 59])
            self.assertEqual(labels(4), full[4:])
            self.assertEqual(labels(8), full[8:])

    def _mix(self, *, keep_children_alive=False):
        temporary = artifact_tempdir()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        first, second, third = (root / f"{name}.hcpe3.xz" for name in ("first", "second", "third"))
        first_rows = _archive(13, range(1, 7), protected_key=3)
        second_rows = _archive(46, (1, 7, 9, 11, 13, 15))
        third_rows = _archive(57, (2, 4, 6, 8, 10, 12))
        script = None
        padding = b""
        if keep_children_alive:
            padding = bytes(1 << 20)
            script = (
                "import time\n"
                f"sys.stdout.buffer.write(sys.stdin.buffer.read({len(first_rows)}))\n"
                "sys.stdout.buffer.flush()\n"
                "time.sleep(15)\n"
            )
        for path, frames in zip((first, second, third), (first_rows, second_rows, third_rows)):
            path.write_bytes(lzma.compress(frames + padding))
        encoder = _encoder(root, script)
        games = root / "games.bin"
        games.write_bytes(bytes([1]) * 32)
        tokens = root / "tokens.bin"
        board = empty_board_tokens()
        board[0] += 1
        tokens.write_bytes(bytes(board))
        return root / "mix.json", {
            "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
            "archives": [dict(_identity(path), size=path.stat().st_size) for path in (first, second, third)],
            "protected_tokens": _identity(tokens), "protected_games": _identity(games), "heldout_modulus": 2,
            "seed": 42, "archive_rows": [1, 5, 0], "shuffle_buffer_rows": 3,
        }

    def test_auxiliary_targets_reach_the_encoder_and_batches(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            archive = root / "games.hcpe3"
            archive.write_bytes(_auxiliary_archive(range(1, 4)))
            encoder = _encoder(root, (
                "if '--auxiliary-targets' not in sys.argv:\n"
                "    sys.exit(3)\n"
                "sys.stdout.buffer.write(Path(sys.argv[-1]).read_bytes())\n"
            ))
            tokens = root / "tokens.bin"
            tokens.write_bytes(bytes(TOKEN_COUNT))
            manifest = root / "auxiliary.json"
            config = {
                "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
                "archives": [dict(_identity(archive), size=archive.stat().st_size)],
                "protected_tokens": _identity(tokens), "heldout_modulus": 0, "seed": 1, "auxiliary_targets": True,
            }
            manifest.write_text(json.dumps(config))
            batch, = iter_hcpe3_batches(manifest, 8)
            self.assertCountEqual(batch.opponent_label.tolist(), [40, 41, 42])
            self.assertEqual(batch.moves_left.tolist(), [2.0] * 3)
            self.assertEqual(batch.end_flags.tolist(), [4] * 3)
            manifest.write_text(json.dumps(dict(config, auxiliary_targets=1)))
            with self.assertRaisesRegex(DatasetError, "auxiliary_targets must be a boolean"):
                hcpe3_dataset_info(manifest)

    def test_proportional_mix_validation(self):
        manifest, config = self._mix()
        cases = [
            ("archive_rows", None, "must be given together"),
            ("shuffle_buffer_rows", None, "must be given together"),
            ("interleave_archives", 2, "interleave_archives"),
            *(("archive_rows", counts, "archive_rows") for counts in (
                [1, 5], [1, 5, 0, 0], "150", [True, 5, 0], [1, 5.0, 0], [1, 5, -1],
            )),
            *(("shuffle_buffer_rows", size, "shuffle_buffer_rows") for size in (
                True, 3.0, "3", 0, -1, (1 << 28) + 1,
            )),
        ]
        for key, value, message in cases:
            with self.subTest(key=key, value=value):
                invalid = dict(config)
                if value is None:
                    del invalid[key]
                else:
                    invalid[key] = value
                manifest.write_text(json.dumps(invalid))
                with self.assertRaisesRegex(DatasetError, message):
                    hcpe3_dataset_info(manifest)

    def test_proportional_mix_order_and_resume(self):
        manifest, config = self._mix()

        def labels(start=0):
            return [
                label for batch in iter_hcpe3_batches(manifest, 4, start_row=start)
                for label in batch.legal_index[:, 0].tolist()
            ]

        manifest.write_text(json.dumps(config))
        info = hcpe3_dataset_info(manifest)
        self.assertIsNone(info["manifest"]["source_records"])
        full = labels()
        self.assertCountEqual(full, [17, 47, 48, 49, 50, 51])
        for cursor in (0, 1, 3, len(full) - 1, len(full)):
            with self.subTest(cursor=cursor):
                self.assertEqual(labels(cursor), full[cursor:])
        with _record_children() as children:
            self.assertEqual(labels(len(full)), [])
        self.assertEqual(children, [])
        with self.assertRaisesRegex(DatasetError, "resume cursor exceeds"):
            labels(len(full) + 1)
        self.assertFalse(manifest.with_suffix(".json.counts").exists())
        manifest.write_text(json.dumps(dict(config, seed=43)))
        self.assertNotEqual(hcpe3_dataset_info(manifest)["fingerprint"], info["fingerprint"])
        changed = labels()
        self.assertCountEqual(changed, full)
        self.assertNotEqual(changed, full)

    def test_proportional_draws_match_linear_scan(self):
        counts = [3, 0, 7, 1, 0, 0, 12, 5, 2, 0, 9, 4, 1]
        archives = [(Path(f"a{index}"), f"{index:064x}", None) for index in range(len(counts))]

        def rows(encoder, archive, *_):
            index = int(archive[1], 16)
            yield from ((index, row) for row in range(counts[index]))

        with mock.patch("rshogi_dl.hcpe3_stream._archive_rows", rows):
            actual = list(hcpe3_stream._proportional_rows(
                None, {"archive_rows": counts}, archives, None, None, random.Random(7),
            ))
        rng, remaining, consumed, expected = random.Random(7), counts.copy(), [0] * len(counts), []
        while sum(remaining):
            rank = rng.randrange(sum(remaining))
            index = 0
            while rank >= remaining[index]:
                rank -= remaining[index]
                index += 1
            remaining[index] -= 1
            expected.append((index, consumed[index]))
            consumed[index] += 1
        self.assertEqual(actual, expected)

    def test_count_rows_reports_filtered_rows_per_archive(self):
        manifest, config = self._mix()
        manifest.write_text(json.dumps({key: value for key, value in config.items()
                                        if key not in ("archive_rows", "shuffle_buffer_rows")}))
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(hcpe3_stream.main(["count-rows", "--manifest", str(manifest), "--jobs", "2"]), 0)
        self.assertEqual(json.loads(output.getvalue()), {"archive_rows": config["archive_rows"]})

    def test_proportional_mix_count_mismatch_closes_children(self):
        manifest, config = self._mix()
        for counts in ([1, 0, 0], [1, 4, 0], [1, 6, 0], [0, 0, 0]):
            with self.subTest(counts=counts), _record_children() as children:
                manifest.write_text(json.dumps(dict(config, archive_rows=counts)))
                with self.assertRaisesRegex(DatasetError, r"archive_rows: .*(first|second)\.hcpe3\.xz"):
                    list(iter_hcpe3_batches(manifest, 1))
                self.assertGreaterEqual(len(children), 2)
                self.assertTrue(all(child.returncode is not None for child in children))

    def test_proportional_mix_early_close_terminates_children(self):
        manifest, config = self._mix(keep_children_alive=True)
        manifest.write_text(json.dumps(dict(
            config, heldout_modulus=0, archive_rows=[4, 5, 6], shuffle_buffer_rows=1,
        )))
        with _record_children() as children:
            with closing(iter_hcpe3_batches(manifest, 1)) as batches:
                next(batches)
                self.assertEqual(len(children), 2 * len(config["archives"]))
                self.assertTrue(all(child.poll() is None for child in children))
        self.assertTrue(all(child.returncode is not None for child in children))
