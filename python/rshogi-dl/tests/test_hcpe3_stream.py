from contextlib import closing, contextmanager, redirect_stderr, redirect_stdout
import dataclasses
import gc
from hashlib import sha256
import io
from itertools import islice
import json
import lzma
import math
import os
from pathlib import Path
import random
import shutil
import struct
import subprocess
import unittest
from unittest import mock
import weakref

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


def _multi_row_archive(policy_label, game_keys, rows, *, protected=None):
    frames = [b"RSDLHC01"]
    tokens = bytes(empty_board_tokens())
    label = policy_label
    for key in game_keys:
        frames.append(struct.pack("<32sHH", bytes([key]) * 32, rows, rows))
        for ply in range(rows):
            row_tokens = bytes([tokens[0] + 1]) + tokens[1:] if (key, ply) == protected else tokens
            frames.append(struct.pack("<H", ply) + row_tokens + struct.pack("<HHHBHHH", label, 1, 1, 2, label, label, 5))
            label += 1
    return b"".join(frames)


def _reference_mix(encoder, config, archives, protected, protected_games):
    """状態を保存できる読み出しと同じ行順になるべき、単純な比例混合と置き場。"""
    rng = random.Random(config["seed"])

    def proportional():
        remaining = config["archive_rows"].copy()
        sources = [
            hcpe3_stream._archive_rows(encoder, archive, config, protected, protected_games) for archive in archives
        ]
        heads = [next(rows, None) for rows in sources]
        while total := sum(remaining):
            rank = rng.randrange(total)
            index = 0
            while rank >= remaining[index]:
                rank -= remaining[index]
                index += 1
            remaining[index] -= 1
            row, heads[index] = heads[index], next(sources[index], None)
            yield row

    size = config["shuffle_buffer_rows"]
    rows = proportional()
    buffer = list(islice(rows, size))
    for row in rows:
        slot = rng.randrange(size)
        yield buffer[slot]
        buffer[slot] = row
    rng.shuffle(buffer)
    yield from buffer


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


def _archive_value_manifest(manifest):
    root = manifest.parent
    encoder = _encoder(root, (
        "import math, struct\n"
        "if '--help' in sys.argv:\n"
        "    print('--skip-games N')\n"
        "    sys.exit(0)\n"
        "def option(key, default):\n"
        "    return sys.argv[sys.argv.index(key) + 1] if key in sys.argv else default\n"
        "weight = float(option('--value-eval-weight', 0))\n"
        "scale = float(option('--value-eval-scale', 0))\n"
        "start = int(option('--skip-games', 0))\n"
        "out = sys.stdout.buffer\n"
        "out.write(b'RSDLHC02' if weight else b'RSDLHC01')\n"
        "for label in Path(sys.argv[-1]).read_bytes()[start:]:\n"
        "    value = 1 - weight + weight / (1 + math.exp(-scale * label))\n"
        f"    out.write(struct.pack('<32sHHH{TOKEN_COUNT}sHHH', bytes([label])*32, 1, 1, 0, "
        f"{bytes(empty_board_tokens())!r}, label, 1, 1))\n"
        "    out.write(struct.pack('<f', value) if weight else bytes([2]))\n"
        "    out.write(struct.pack('<HHH', label, label, 5))\n"
    ))
    archives = []
    for first in (10, 20):
        path = root / f"{first}.hcpe3"
        path.write_bytes(bytes(range(first, first + 10)))
        archives.append(dict(_identity(path), size=10))
    config = {
        "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
        "archives": archives, "protected_tokens": None, "heldout_modulus": 0, "seed": 42,
        "value_eval_weight": 0, "value_eval_scale": 0.02,
    }
    archives[1]["value_eval_weight"] = 1
    manifest.write_text(json.dumps(config))
    return config


def _expected_archive_values():
    return [
        (i, 1.0 if i < 20 else torch.tensor(1 / (1 + math.exp(-0.02 * i)), dtype=torch.float32).item())
        for i in range(10, 30)
    ]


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

    def test_archive_value_settings_and_resume(self):
        with artifact_tempdir() as temporary:
            root = Path(temporary)
            manifest = root / "input.json"
            config = _archive_value_manifest(manifest)
            archives = config["archives"]

            def rows(**kwargs):
                return [(label, value) for batch in iter_hcpe3_batches(manifest, 4, **kwargs)
                        for label, value in zip(batch.legal_index[:, 0].tolist(), batch.value.tolist())]

            for interleave in (1, 2):
                manifest.write_text(json.dumps(dict(config, interleave_archives=interleave)))
                self.assertCountEqual(rows(), _expected_archive_values())
            manifest.write_text(json.dumps(dict(config, archive_rows=[10, 10], shuffle_buffer_rows=5)))
            marks = hcpe3_stream.InputStateMarks([6])
            full = rows(marks=marks)
            state = marks.capture(6)
            self.assertTrue(state.mixed_values)
            self.assertTrue(any(0 < row.value < 1 for row in state.buffer))
            saved = hcpe3_stream.save_input_state(root / "state", state)
            with _record_children() as children:
                self.assertEqual(rows(start_row=6, state=hcpe3_stream.load_input_state(saved)), full[6:])
            self.assertTrue(any("--skip-games" in child.args for child in children))

            archives[0]["value_eval_weight"] = 0
            del archives[1]["value_eval_weight"]
            archives[1]["value_eval_scale"] = 0.04
            manifest.write_text(json.dumps(dict(config, value_eval_weight=0.5)))
            for label, value in rows():
                expected = 1 if label < 20 else 0.5 + 0.5 / (1 + math.exp(-0.04 * label))
                self.assertAlmostEqual(value, expected)

    def test_value_errors_identify_only_the_invalid_archive(self):
        manifest, config = self._mix()
        entry = config["archives"][1]
        for key, message in (
            ("value_eval_weight", "value_eval_weight must be in 0..1"),
            ("value_eval_scale", "value_eval_scale must be positive and finite"),
        ):
            with self.subTest(key=key):
                manifest.write_text(json.dumps(dict(config, **{key: -1})))
                with self.assertRaises(DatasetError) as error:
                    hcpe3_dataset_info(manifest)
                self.assertEqual(str(error.exception), message)
                config["archives"][1] = dict(entry, **{key: -1})
                manifest.write_text(json.dumps(config))
                with self.assertRaises(DatasetError) as error:
                    hcpe3_dataset_info(manifest)
                self.assertEqual(str(error.exception), f"{message}: {entry['path']}")
                config["archives"][1] = entry

    def test_archive_value_validation(self):
        manifest, config = self._mix()
        entry = config["archives"][0]
        for key, value in (
            ("value_eval_weight", -0.1), ("value_eval_weight", 1.1), ("value_eval_weight", True),
            ("value_eval_scale", 0), ("value_eval_scale", math.inf), ("unknown", 1),
        ):
            with self.subTest(key=key, value=value), self.assertRaises(DatasetError):
                config["archives"][0] = dict(entry, **{key: value})
                manifest.write_text(json.dumps(config))
                hcpe3_dataset_info(manifest)

    def test_optional_archive_hash_preserves_proportional_rows_without_hashing_sources(self):
        manifest, config = self._mix()
        with mock.patch.object(hcpe3_stream, "_hash", wraps=hcpe3_stream._hash) as hashed:
            manifest.write_text(json.dumps(config))
            expected, = iter_hcpe3_batches(manifest, 8)
            for entry in config["archives"]:
                del entry["sha256"]
            manifest.write_text(json.dumps(config))
            actual, = iter_hcpe3_batches(manifest, 8)
            resumed, = iter_hcpe3_batches(manifest, 8, start_row=2)
        self.assertEqual(hashed.call_args_list, [mock.call(Path(config["encoder"]))] * 3)
        for name in ("tokens", "legal_index", "legal_mask", "policy_target", "policy_present", "value"):
            self.assertTrue(torch.equal(getattr(expected, name), getattr(actual, name)), name)
            self.assertTrue(torch.equal(getattr(expected, name)[2:], getattr(resumed, name)), name)

    def test_archive_size_and_optional_hash_format(self):
        manifest, config = self._mix()
        entry = config["archives"][0]
        for invalid in (None, "invalid", 0):
            entry["sha256"] = invalid
            manifest.write_text(json.dumps(config))
            with self.assertRaisesRegex(DatasetError, "archive identity"):
                hcpe3_dataset_info(manifest)
        del entry["sha256"]
        manifest.write_text(json.dumps(config))
        Path(entry["path"]).write_bytes(b"short")
        with self.assertRaisesRegex(DatasetError, "archive identity"):
            next(iter_hcpe3_batches(manifest, 8))

    def test_block_resume_after_retargeting_symlink_without_archive_hash(self):
        manifest, config = self._mix()
        del config["archive_rows"], config["shuffle_buffer_rows"]
        entry = config["archives"][1]
        config["archives"] = [entry]
        del entry["sha256"]
        original = Path(entry["path"])
        alias = original.with_name("alias.hcpe3.xz")
        alias.hardlink_to(original)
        link = original.with_name("current.hcpe3.xz")
        link.symlink_to(original)
        entry["path"] = str(link)
        manifest.write_text(json.dumps(config))
        fingerprint = hcpe3_dataset_info(manifest)["fingerprint"]
        full = self._labels(manifest)
        self.assertEqual(len(full), 5)
        link.unlink()
        link.symlink_to(alias)
        self.assertEqual(self._labels(manifest, 2, expected_fingerprint=fingerprint), full[2:])
        index = manifest.with_suffix(".json.counts") / fingerprint
        self.assertEqual([p.name for p in index.iterdir()], [sha256(os.fsencode(entry["path"])).hexdigest()])

    def test_block_counts_without_archive_hashes(self):
        manifest, config = self._mix()
        del config["archive_rows"], config["shuffle_buffer_rows"]
        config["interleave_archives"] = 3
        for entry in config["archives"]:
            del entry["sha256"]
        manifest.write_text(json.dumps(config))
        full, = iter_hcpe3_batches(manifest, 8)
        self.assertCountEqual(full.legal_index[:, 0].tolist(), [17, 47, 48, 49, 51, 50])
        resumed, = iter_hcpe3_batches(manifest, 8, start_row=2)
        self.assertTrue(torch.equal(full.legal_index[2:], resumed.legal_index))
        index = manifest.with_suffix(".json.counts") / hcpe3_dataset_info(manifest)["fingerprint"]
        self.assertCountEqual([int(path.read_text().split()[0]) for path in index.iterdir()], [1, 5, 0])

    def test_manifest_without_archive_value_settings(self):
        manifest, config = self._mix()
        manifest.write_text(json.dumps(config))
        signatures = [list(hcpe3_stream._signature(Path(entry["path"]))) for entry in config["archives"]]
        content = sha256(manifest.read_bytes()).hexdigest()
        fingerprint = sha256(json.dumps([content, signatures]).encode()).hexdigest()
        marks = hcpe3_stream.InputStateMarks([2])
        batch, = iter_hcpe3_batches(manifest, 8, expected_fingerprint=fingerprint, marks=marks)
        self.assertEqual(batch.legal_index[:, 0].tolist(), [17, 47, 48, 49, 51, 50])
        self.assertEqual(batch.value.tolist(), [1.0] * 6)
        state = marks.capture(2)
        self.assertEqual(state.fingerprint, fingerprint)
        # 一時ファイルのパスと stat に依存する部分だけを固定する。
        state = dataclasses.replace(state, fingerprint="0" * 64)
        saved = hcpe3_stream.save_input_state(manifest.parent / "state", state)
        self.assertEqual(sha256(saved.read_bytes()).hexdigest(),
                         "893f2b0869c0a01b524b7fbcbf1b2db405b6cd0fa38733e91374e15989fc7b4c")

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
        rng, tree, remaining, actual = random.Random(7), hcpe3_stream._fenwick(counts), counts.copy(), []
        while total := sum(remaining):
            index = hcpe3_stream._proportional_draw(rng, tree, total)
            remaining[index] -= 1
            actual.append(index)
        rng, remaining, expected = random.Random(7), counts.copy(), []
        while sum(remaining):
            rank = rng.randrange(sum(remaining))
            index = 0
            while rank >= remaining[index]:
                rank -= remaining[index]
                index += 1
            remaining[index] -= 1
            expected.append(index)
        self.assertEqual(actual, expected)

    def _resumable_mix(self, *, native_skip):
        temporary = artifact_tempdir()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        script = None
        if native_skip:
            script = (
                "if '--help' in sys.argv:\n"
                "    print('--skip-games N')\n"
                "    sys.exit(0)\n"
                "content = Path(sys.argv[-1]).read_bytes() if sys.argv[-1] != '-' else sys.stdin.buffer.read()\n"
                "skip = int(sys.argv[sys.argv.index('--skip-games') + 1]) if '--skip-games' in sys.argv else 0\n"
                "offset = 8\n"
                "for _ in range(skip):\n"
                "    offset += 36 + int.from_bytes(content[offset + 34:offset + 36], 'little')"
                f" * {TOKEN_COUNT + 15}\n"
                "sys.stdout.buffer.write(content[:8] + content[offset:])\n"
            )
        encoder = _encoder(root, script)
        first, second, third = (root / name for name in ("first.hcpe3", "second.hcpe3.xz", "third.hcpe3"))
        first.write_bytes(_multi_row_archive(13, range(1, 21), 3, protected=(3, 1)))
        second.write_bytes(lzma.compress(_multi_row_archive(200, range(21, 41), 2)))
        third.write_bytes(_multi_row_archive(400, range(42, 50, 2), 2))
        games = root / "games.bin"
        games.write_bytes(bytes([1]) * 32)
        tokens = root / "tokens.bin"
        board = empty_board_tokens()
        board[0] += 1
        tokens.write_bytes(bytes(board))
        manifest = root / "mix.json"
        config = {
            "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
            "archives": [dict(_identity(path), size=path.stat().st_size) for path in (first, second, third)],
            "protected_tokens": _identity(tokens), "protected_games": _identity(games), "heldout_modulus": 2,
            "seed": 42,
        }
        manifest.write_text(json.dumps(config))
        fingerprint = hcpe3_dataset_info(manifest)["fingerprint"]
        counts = [hcpe3_stream._count_archive(manifest, index, fingerprint) for index in range(3)]
        self.assertEqual(counts[2], 0)
        manifest.write_text(json.dumps(dict(config, archive_rows=counts, shuffle_buffer_rows=7)))
        return root, manifest

    @staticmethod
    def _labels(manifest, start=0, **options):
        return [
            label for batch in iter_hcpe3_batches(manifest, 4, start_row=start, **options)
            for label in batch.legal_index[:, 0].tolist()
        ]

    def test_mixed_rows_keep_the_order_of_the_unsaved_reader(self):
        _, manifest = self._resumable_mix(native_skip=False)
        _, encoder, config, archives, protected, games, _, fingerprint = hcpe3_stream._manifest(manifest)
        for size in (1, 7, 1000):
            with self.subTest(shuffle_buffer_rows=size):
                config = dict(config, shuffle_buffer_rows=size)
                expected = list(_reference_mix(encoder, config, archives, protected, games))
                with closing(hcpe3_stream._mixed_rows(
                    encoder, config, archives, protected, games, fingerprint,
                )) as rows:
                    self.assertEqual(list(rows), expected)

    def test_saved_state_resumes_like_a_continuous_run(self):
        for native_skip in (False, True):
            with (
                self.subTest(native_skip=native_skip),
                mock.patch("rshogi_dl.hcpe3_stream._KEPT_STATE_MARKS", 1000),
            ):
                root, manifest = self._resumable_mix(native_skip=native_skip)
                marks = hcpe3_stream.InputStateMarks(range(0, 1000, 5))
                full = self._labels(manifest, marks=marks)
                self.assertEqual(len(set(full)), len(full))
                states = list(marks._marks)
                self.assertEqual([state.position for state in states], list(range(5, len(full), 5)))
                self.assertTrue(any(state.draining for state in states))
                self.assertTrue(any(
                    not state.draining and any(head and head[1] for head in state.heads) for state in states
                ))
                for state in states:
                    path = hcpe3_stream.save_input_state(root / "mix.input-state", state)
                    loaded = hcpe3_stream.load_input_state(path)
                    self.assertEqual(loaded, state)
                    for cursor in (state.position, min(state.position + 2, len(full))):
                        with _record_children() as children:
                            resumed = self._labels(manifest, cursor, state=loaded)
                        self.assertEqual(resumed, full[cursor:])
                        replays = [
                            child.args for child in children if child.args[0] != "xz" and "--help" not in child.args
                        ]
                        self.assertEqual(len(replays), sum(head is not None for head in state.heads))
                        skipped = [arguments for arguments in replays if "--skip-games" in arguments]
                        self.assertEqual(bool(skipped), native_skip and any(
                            head and head[0] for head in state.heads
                        ))
                        self.assertTrue(all(child.returncode is not None for child in children))

    def test_restored_state_is_released_once_the_buffer_is_taken(self):
        root, manifest = self._resumable_mix(native_skip=False)
        marks = hcpe3_stream.InputStateMarks([10])
        full = self._labels(manifest, marks=marks)
        path = hcpe3_stream.save_input_state(root / "mix.input-state", marks.capture(10))
        loaded = hcpe3_stream.load_input_state(path)
        released = weakref.ref(loaded)
        batches = iter_hcpe3_batches(manifest, 4, start_row=10, state=loaded)
        del loaded
        first = next(batches)
        gc.collect()
        self.assertIsNone(released())
        labels = first.legal_index[:, 0].tolist() + [
            label for batch in batches for label in batch.legal_index[:, 0].tolist()
        ]
        self.assertEqual(labels, full[10:])

    def test_unusable_saved_state_falls_back_to_rereading(self):
        with (
            mock.patch("rshogi_dl.hcpe3_stream._KEPT_STATE_MARKS", 1000),
        ):
            root, manifest = self._resumable_mix(native_skip=False)
            marks = hcpe3_stream.InputStateMarks(range(0, 1000, 5))
            full = self._labels(manifest, marks=marks)
            state = marks.capture(12)
            self.assertEqual(state.position, 10)
            self.assertIsNone(marks.capture(4))
            for changed, cursor, message in (
                (state, 9, "ahead of the resume cursor"),
                (dataclasses.replace(state, fingerprint="0" * 64), 12, "another input manifest"),
                (dataclasses.replace(state, remaining=(0, 0, 0)), 12, "does not match the manifest"),
            ):
                with self.subTest(message=message):
                    errors = io.StringIO()
                    with redirect_stderr(errors):
                        self.assertEqual(self._labels(manifest, cursor, state=changed), full[cursor:])
                    self.assertIn(message, errors.getvalue())
            path = hcpe3_stream.save_input_state(root / "mix.input-state", state)
            data = bytearray(path.read_bytes())
            data[len(data) // 2] ^= 1
            path.write_bytes(data)
            with self.assertRaisesRegex(DatasetError, "corrupt"):
                hcpe3_stream.load_input_state(path)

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
