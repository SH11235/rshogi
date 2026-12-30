from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, redirect_stderr
from dataclasses import replace
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
import struct
import tempfile
from time import monotonic
import unittest
from unittest import mock

import onnx
import torch

from rshogi_dl._step_graph import _eligible, _pad
from rshogi_dl.contract import POLICY_SIZE
from rshogi_dl.data import collate, validate_record
from rshogi_dl import hcpe3_stream
from rshogi_dl.hcpe3_stream import FORMAT as HCPE3_FORMAT
from rshogi_dl.loss import policy_value_loss, soft_policy_loss
from rshogi_dl.model import TEST_CONFIG
from rshogi_dl.psv_stream import FORMAT, iter_psv_batches, psv_cursor, psv_dataset_info
from rshogi_dl.sharded import DatasetError, convert_jsonl
from rshogi_dl.trainer import TrainerConfig, _datasets, _micro_batches, _read_ahead, run_training
from rshogi_dl.trainer_checkpoint import ResumeError, load_resume

from .support import artifact_tempdir, empty_board_tokens, env_binary, label_from_usi, synthetic_records, write_jsonl
from .test_hcpe3_stream import (
    _archive_value_manifest, _encoder, _expected_archive_values, _identity, _multi_row_archive, _record_children,
)


_MODEL = Path(__file__).resolve().parents[3] / "crates/rshogi-dl/tests/fixtures/token-column.onnx"


def psv_fixture(root, *, hcpe3_count=11, psv_count=10):
    tokens = bytes(empty_board_tokens())
    hcpe3 = root / "gct.hcpe3"
    hcpe3.write_bytes(b"RSDLHC01" + b"".join(
        struct.pack("<32sHHH96sHHHBHHHH", bytes([key]) * 32, 1, 1, 0, tokens, 10, 2, 1, 2, 10, 11, 10, 5)
        for key in range(1, hcpe3_count + 1)
    ))
    hcpe3_encoder = _encoder(root)
    hcpe3_manifest = root / "gct.json"
    hcpe3_manifest.write_text(json.dumps({
        "format": HCPE3_FORMAT, "encoder": str(hcpe3_encoder), "encoder_sha256": _identity(hcpe3_encoder)["sha256"],
        "archives": [dict(_identity(hcpe3), size=hcpe3.stat().st_size)],
        "seed": 8, "protected_tokens": None, "heldout_modulus": 0,
    }))
    encoder = root / "psv-encoder"
    encoder.write_text(
        "#!/usr/bin/env python3\n"
        "import struct, sys\n"
        "start = int(sys.argv[sys.argv.index('--start-record') + 1])\n"
        "out = sys.stdout.buffer\n"
        "policy = '--model' in sys.argv\n"
        "out.write(b'RSDLPS02' if policy else b'RSDLPS01')\n"
        "with open(sys.argv[-1], 'rb') as source:\n"
        "    source.seek(start * 40)\n"
        "    while row := source.read(40):\n"
        f"        tokens = {tokens!r}\n"
        "        out.write(bytes([row[0] % 28]) + tokens[1:] + struct.pack('<f', row[0] / 100))\n"
        "        if policy:\n"
        "            out.write(struct.pack('<HHH', 0, 0, 0) if row[0] == 2 else\n"
        "                struct.pack('<9H', 10, 2, 2, 10, 11, 10, 2, 11, 1))\n"
        "out.flush()\n"
        "if '--confirm-dump' in sys.argv and sys.stdin.buffer.read(1) == b'\\x01':\n"
        "    with open(sys.argv[sys.argv.index('--dump-hcpe3') + 1], 'xb') as f:\n"
        "        f.write(b'confirmed')\n"
        "    out.write(b'\\x01')\n"
        "    out.flush()\n"
    )
    encoder.chmod(0o755)
    inputs = []
    for name, values in (("first.psv", [1]), ("second.psv", range(2, psv_count + 1))):
        source = root / name
        source.write_bytes(b"".join(bytes([value]) + bytes(39) for value in values))
        inputs.append({"path": str(source), "size": source.stat().st_size})
    return {
        "format": FORMAT, "encoder": str(encoder), "encoder_sha256": _identity(encoder)["sha256"],
        "inputs": inputs, "score_label": "single",
        "hcpe3_manifest": str(hcpe3_manifest), "psv_fraction": 0.3, "seed": 42,
    }


class PsvStreamTest(unittest.TestCase):
    def setUp(self):
        temporary = artifact_tempdir()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.config = psv_fixture(self.root)
        self.encoder = Path(self.config["encoder"])
        self.manifest = self.root / "psv.json"
        self.model = self.root / "model.onnx"
        self.model.write_bytes(_MODEL.read_bytes())
        self.write_manifest()

    def write_manifest(self, **changes):
        self.manifest.write_text(json.dumps({**self.config, **changes}))

    def starts(self, children):
        return [
            (Path(child.args[-1]).name, int(child.args[child.args.index("--start-record") + 1]))
            for child in children if child.args[0] == self.encoder
        ]

    def test_mixed_hcpe3_archive_values(self):
        _archive_value_manifest(Path(self.config["hcpe3_manifest"]))
        self.write_manifest(psv_fraction=0.2)
        batches = list(iter_psv_batches(self.manifest, 4))
        rows = [
            (label, value) for batch in batches
            for label, value in zip(
                batch.legal_index[batch.policy_present, 0].tolist(), batch.value[batch.policy_present].tolist(),
            )
        ]
        self.assertCountEqual(rows, _expected_archive_values())
        psv = [value for batch in batches for value in batch.value[~batch.policy_present].tolist()]
        self.assertEqual(sorted(psv), torch.tensor([0.01, 0.02, 0.03, 0.04, 0.05]).tolist())

    def test_manifest_checks_and_fingerprint(self):
        valid = psv_dataset_info(self.manifest)
        self.assertEqual(valid["manifest"]["psv_fraction"], [3, 10])
        for changes, message in [
            ({"encoder_sha256": "0" * 64}, "does not match"),
            ({"score_label": "auto"}, "invalid PSV input manifest"),
            ({"value_eval_weight": True}, "weight"),
            ({"value_eval_scale": float("inf")}, "scale"),
            ({"psv_fraction": 1}, "psv_fraction"),
            ({"seed": True}, "seed"),
            ({"inputs": self.config["inputs"] * 2}, "identity"),
            ({"inputs": [{"path": self.config["inputs"][0]["path"], "size": 39}]}, "identity"),
        ]:
            with self.subTest(changes=changes):
                self.write_manifest(**changes)
                with self.assertRaisesRegex(DatasetError, message):
                    psv_dataset_info(self.manifest)
        self.write_manifest()
        source = Path(self.config["inputs"][0]["path"])
        source.write_bytes(bytes(40))
        with self.assertRaisesRegex(DatasetError, "changed before opening"):
            list(iter_psv_batches(self.manifest, 4, expected_fingerprint=valid["fingerprint"]))

    def test_policy_settings_and_model_contents_are_checked_on_resume(self):
        model = self.model
        policy = {"model": str(model), "gpu_id": -1}
        for changes, message in [
            ({"model": None}, "model"),
            ({"model": str(model) + ".missing"}, "model"),
            ({"routes": "entered:one=x"}, "routes"),
            ({"routes": ["padding:256=x"]}, "route"),
            ({"routes": ["entered:some=x"]}, "route"),
            ({"routes": ["padding:1"]}, "route"),
            ({"top_k": 594}, "top_k"),
            ({"temperature": float("nan")}, "temperature"),
            ({"batch_size": 0}, "batch_size"),
            ({"read_rows": True}, "read_rows"),
            ({"gpu_id": 1 << 31}, "gpu_id"),
            ({"tensorrt": True}, "tensorrt"),
            ({"tensorrt_cache": str(self.root)}, "TensorRT"),
            ({"cuda_arena_mib": 128}, "cuda_arena_mib"),
            ({"dump_hcpe3": str(self.root / "out.json")}, "dump_hcpe3"),
            ({"dump_hcpe3": str(self.root / "out.hcpe3")}, "exactly one"),
            ({"unknown": 0}, "configuration"),
        ]:
            with self.subTest(changes=changes):
                self.write_manifest(policy={**policy, **changes})
                with self.assertRaisesRegex(DatasetError, message):
                    psv_dataset_info(self.manifest)
        self.write_manifest(policy=policy)
        valid = psv_dataset_info(self.manifest)
        self.assertEqual(valid["manifest"]["teacher_kind"], "train-visits")
        self.write_manifest(policy={**policy, "top_k": 3})
        with self.assertRaisesRegex(DatasetError, "changed before opening"):
            next(iter_psv_batches(self.manifest, 4, start_row=8, start_psv=2, expected_fingerprint=valid["fingerprint"]))
        self.write_manifest(policy=policy)
        updated = onnx.load(model)
        updated.producer_name = "updated model"
        onnx.save(updated, model)
        with self.assertRaisesRegex(DatasetError, "changed before opening"):
            next(iter_psv_batches(self.manifest, 4, start_row=8, start_psv=2, expected_fingerprint=valid["fingerprint"]))

    def test_rejects_external_onnx_data_in_default_and_route_models(self):
        external = self.root / "external.onnx"
        weights = onnx.helper.make_tensor("weights", onnx.TensorProto.FLOAT, [1], struct.pack("<f", 1), raw=True)
        output = onnx.helper.make_tensor_value_info("weights", onnx.TensorProto.FLOAT, [1])
        for node_attribute in (False, True):
            if node_attribute:
                graph = onnx.helper.make_graph(
                    [onnx.helper.make_node("Constant", [], ["weights"], value=weights)], "external", [], [output],
                )
            else:
                graph = onnx.helper.make_graph([], "external", [], [output], initializer=[weights])
            sidecar = self.root / "weights.bin"
            onnx.save_model(
                onnx.helper.make_model(graph), external, save_as_external_data=True,
                location=sidecar.name, size_threshold=0, convert_attribute=True,
            )
            sidecar.unlink()
            for policy in ({"model": str(external)}, {"model": str(self.model), "routes": [f"padding:0={external}"]}):
                with self.subTest(node_attribute=node_attribute, policy=policy):
                    self.write_manifest(policy=policy)
                    with self.assertRaisesRegex(DatasetError, r"must be self-contained; external data.*external\.onnx"):
                        psv_dataset_info(self.manifest)

    def test_reuses_onnx_validation_until_model_contents_change(self):
        self.write_manifest(policy={"model": str(self.model)})
        with mock.patch.object(onnx, "load", wraps=onnx.load) as load:
            first = psv_dataset_info(self.manifest)
            self.assertEqual(psv_dataset_info(self.manifest), first)
            load.assert_called_once()
            self.model.write_bytes(b"invalid protobuf")
            with self.assertRaisesRegex(DatasetError, "invalid PSV policy ONNX model"):
                psv_dataset_info(self.manifest)
            self.assertEqual(load.call_count, 2)

    def test_model_replaced_during_validation_is_not_remembered_as_checked(self):
        self.write_manifest(policy={"model": str(self.model)})
        original = self.model.read_bytes()
        real_load = onnx.load

        def replace_while_loading(path, *args, **kwargs):
            model = real_load(path, *args, **kwargs)
            self.model.write_bytes(original + b"\0")
            return model

        with mock.patch.object(onnx, "load", side_effect=replace_while_loading):
            with self.assertRaisesRegex(DatasetError, "changed while validating"):
                psv_dataset_info(self.manifest)
        self.model.write_bytes(original)
        self.write_manifest(policy={"model": str(self.model)})
        with mock.patch.object(onnx, "load", wraps=onnx.load) as load:
            psv_dataset_info(self.manifest)
            load.assert_called_once()

    def test_policy_targets_in_mixed_batches_are_graph_eligible(self):
        model = self.model
        self.write_manifest(policy={
            "model": str(model), "gpu_id": -1, "batch_size": 2, "read_rows": 3, "temperature": 2,
            "routes": [f"padding:1={model}", f"entered:both={model}"],
        })
        with _record_children() as children:
            batches = list(iter_psv_batches(self.manifest, 4))
        policy_children = [child for child in children if child.args[0] == self.encoder]
        self.assertEqual(len(policy_children), 2)
        for child in policy_children:
            self.assertEqual(child.args.count("--route"), 2)
            for flag, value in [("--gpu-id", "-1"), ("--batch-size", "2"), ("--read-rows", "3"), ("--temperature", "2")]:
                self.assertEqual(child.args[child.args.index(flag) + 1], value)
        self.assertEqual([int(batch.policy_present.sum()) for batch in batches], [4, 3, 4, 3])
        self.assertTrue(all(_eligible(batch, 4, mixed_policy=True) for batch in batches[:3]))
        for batch in batches:
            psv = batch.value < 0.5
            labeled = psv & batch.policy_present
            if labeled.any():
                self.assertTrue(torch.equal(batch.legal_index[labeled], torch.tensor([[10, 11]])))
                torch.testing.assert_close(batch.policy_target[labeled], torch.tensor([[2 / 3, 1 / 3]]))
            if (psv & ~batch.policy_present).any():
                self.assertEqual(batch.value[psv & ~batch.policy_present].item(), torch.tensor(0.02).item())

    def test_dump_waits_for_all_rows_and_is_disabled_on_resume(self):
        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        self.config["inputs"] = self.config["inputs"][1:]
        model = self.model
        dump = self.root / "out.hcpe3"
        self.write_manifest(policy={"model": str(model), "gpu_id": -1, "dump_hcpe3": str(dump)})
        fingerprint = psv_dataset_info(self.manifest)["fingerprint"]
        validation_source = self.root / "validation.jsonl"
        write_jsonl(validation_source, synthetic_records(seed=7, count=3))
        validation = self.root / "validation"
        convert_jsonl(
            validation_source, validation, teacher_kind="synthetic-validation-targets",
            split="validation", training_status="validation-only",
        )
        settings = TrainerConfig(
            max_steps=1, batch_size=4, threads=1, validation_only=True, validation_batches=1,
        )
        first = run_training(self.manifest, validation, self.root / "first", TEST_CONFIG, settings)
        self.assertEqual(first["progress"]["psv_cursor"], 4)
        self.assertFalse(dump.exists())
        changed = {"model": str(model), "gpu_id": -1, "dump_hcpe3": str(dump), "top_k": 3}
        self.write_manifest(policy=changed)
        with self.assertRaisesRegex(ResumeError, "dataset identity differs"):
            run_training(
                self.manifest, validation, self.root / "changed", TEST_CONFIG,
                replace(settings, max_steps=2), resume=self.root / "first" / "resume-final.pt",
            )
        del changed["top_k"]
        self.write_manifest(policy=changed)
        with _record_children() as children:
            resumed = list(iter_psv_batches(self.manifest, 4, start_row=4, start_psv=4, expected_fingerprint=fingerprint))
        self.assertEqual(sum(len(batch.tokens) for batch in resumed), 5)
        self.assertNotIn("--dump-hcpe3", children[0].args)
        self.assertFalse(dump.exists())
        complete = list(iter_psv_batches(self.manifest, 4))
        self.assertEqual(sum(len(batch.tokens) for batch in complete), 9)
        self.assertEqual(dump.read_bytes(), b"confirmed")
        resumed = run_training(
            self.manifest, validation, self.root / "resumed", TEST_CONFIG,
            replace(settings, max_steps=2), resume=self.root / "first" / "resume-final.pt",
        )
        self.assertEqual(resumed["progress"]["psv_cursor"], 8)

    def test_existing_dump_paths_are_rejected_before_spawning(self):
        dump = self.root / "out.hcpe3"
        self.write_manifest(
            inputs=self.config["inputs"][:1],
            policy={"model": str(self.model), "gpu_id": -1, "dump_hcpe3": str(dump)},
        )
        dump.write_bytes(b"complete")
        metadata = dump.with_suffix(".hcpe3.json")
        metadata.write_text("{}")
        for path in (dump, metadata):
            with self.subTest(path=path), _record_children() as children:
                with self.assertRaisesRegex(DatasetError, "dump output already exists") as caught:
                    list(iter_psv_batches(self.manifest, 4))
                self.assertIn(str(path), str(caught.exception))
                self.assertFalse(children)
            path.unlink()

    def test_dump_exit_timeout_starts_after_publication(self):
        dump = self.root / "out.hcpe3"
        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        self.config["inputs"] = self.config["inputs"][:1]
        encoder = self.encoder.read_text().replace(
            "    with open(sys.argv[sys.argv.index('--dump-hcpe3') + 1]",
            "    import time\n    time.sleep(0.75)\n    with open(sys.argv[sys.argv.index('--dump-hcpe3') + 1]",
        )
        policy = {"model": str(self.model), "gpu_id": -1, "dump_hcpe3": str(dump)}
        for mode, suffix, error in (
            ("success", "", None),
            ("no confirmation", "sys.exit(2)\n", "failed to confirm publication"),
            ("slow exit", "    time.sleep(5)\n", "timed out closing PSV stream"),
        ):
            with self.subTest(mode=mode):
                script = encoder if mode != "no confirmation" else encoder.rsplit("    out.write", 1)[0]
                self.encoder.write_text(script + suffix)
                self.write_manifest(encoder_sha256=_identity(self.encoder)["sha256"], policy=policy)
                with _record_children() as children, mock.patch("rshogi_dl.psv_stream._DUMP_EXIT_TIMEOUT", 0.5):
                    if error:
                        with self.assertRaisesRegex(DatasetError, error):
                            list(iter_psv_batches(self.manifest, 4))
                    else:
                        self.assertEqual(len(list(iter_psv_batches(self.manifest, 4))), 1)
                self.assertEqual(dump.read_bytes(), b"confirmed")
                self.assertTrue(all(child.poll() is not None for child in children))
                dump.unlink()

    def test_dump_encoder_exit_is_detected_while_another_process_holds_stdout(self):
        dump = self.root / "out.hcpe3"
        release = self.root / "release-stdout"
        expired = self.root / "stdout-holder-expired"
        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        holder = (
            "from pathlib import Path\n"
            "from time import monotonic, sleep\n"
            "deadline = monotonic() + 5\n"
            f"release = Path({str(release)!r})\n"
            "while release.parent.is_dir() and not release.exists():\n"
            "    if monotonic() >= deadline:\n"
            f"        Path({str(expired)!r}).touch()\n"
            "        break\n"
            "    sleep(0.02)\n"
        )
        encoder = self.encoder.read_text().split("    with open(sys.argv[sys.argv.index('--dump-hcpe3')", 1)[0]
        self.encoder.write_text(encoder + (
            "    import subprocess\n"
            f"    subprocess.Popen([sys.executable, '-c', {holder!r}])\n"
            "    sys.exit(2)\n"
        ))
        self.write_manifest(
            inputs=self.config["inputs"][:1],
            encoder_sha256=_identity(self.encoder)["sha256"],
            policy={"model": str(self.model), "gpu_id": -1, "dump_hcpe3": str(dump)},
        )
        try:
            with self.assertRaisesRegex(DatasetError, "failed to confirm publication"):
                list(iter_psv_batches(self.manifest, 4))
            self.assertFalse(expired.exists())
        finally:
            release.touch()

    def test_reads_policy_rows_and_dump_from_rust_encoder_on_cpu(self):
        encoder = Path(env_binary(self, "RSHOGI_PSV_ENCODER_BIN"))
        import cshogi
        import numpy as np

        source = self.root / "real.psv"
        expected_labels = []
        board = cshogi.Board()
        with source.open("wb") as stream:
            for move, result in (("7g7f", 1), ("3c3d", -1)):
                packed = np.empty(32, dtype=np.uint8)
                board.to_psfen(packed)
                stream.write(struct.pack("<32shHHbB", packed.tobytes(), 0, 0, board.move_number, result, 0))
                expected_labels.append(sorted(
                    label_from_usi(cshogi.move_to_usi(legal), board.turn == cshogi.WHITE) for legal in board.legal_moves
                ))
                board.push_usi(move)

        dump = self.root / "real.hcpe3"
        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        self.write_manifest(
            inputs=[{"path": str(source), "size": source.stat().st_size}],
            encoder=str(encoder), encoder_sha256=_identity(encoder)["sha256"],
            value_eval_weight=0,
            policy={"model": str(self.model), "gpu_id": -1, "top_k": 1, "dump_hcpe3": str(dump)},
        )
        batch, = iter_psv_batches(self.manifest, 2)
        self.assertEqual(batch.policy_present.tolist(), [True, True])
        self.assertEqual(batch.value.tolist(), [1.0, 0.0])
        self.assertEqual(batch.plies.tolist(), [1, 2])
        self.assertEqual([
            sorted(labels[mask].tolist()) for labels, mask in zip(batch.legal_index, batch.legal_mask, strict=True)
        ], expected_labels)
        self.assertEqual(batch.policy_target.count_nonzero(dim=1).tolist(), [1, 1])
        self.assertEqual(batch.policy_target.sum(dim=1).tolist(), [1.0, 1.0])
        self.assertGreater(dump.stat().st_size, 0)
        self.assertEqual(json.loads(dump.with_suffix(".hcpe3.json").read_text())["rows"], 2)

    def test_psv_manifest_outside_data_root_reports_psv_path_error(self):
        with tempfile.TemporaryDirectory(dir=self.root) as data_root:
            with mock.patch.dict("os.environ", {"SHOGI_DATA": data_root}):
                with self.assertRaisesRegex(DatasetError, "PSV input manifest must be below SHOGI_DATA"):
                    _datasets(self.manifest, self.manifest, TrainerConfig(max_steps=1))

    def test_ratio_order_and_direct_seek_on_resume(self):
        full = list(iter_psv_batches(self.manifest, 4))
        repeated = list(iter_psv_batches(self.manifest, 4))
        self.assertEqual([len(batch.tokens) for batch in full], [4, 4, 4, 3])
        self.assertEqual([int((~batch.policy_present).sum()) for batch in full], [1, 1, 1, 1])
        self.assertEqual(torch.cat([batch.tokens[~batch.policy_present, 0] for batch in full]).tolist(), [1, 2, 3, 4])
        for expected, actual in zip(full, repeated, strict=True):
            self.assert_batch_equal(expected, actual)
        with _record_children() as children:
            resumed = list(iter_psv_batches(self.manifest, 4, start_row=8, start_psv=2))
        self.assertEqual(self.starts(children), [("second.psv", 1)])
        self.assertTrue(all(child.poll() is not None for child in children))
        for expected, actual in zip(full[2:], resumed, strict=True):
            self.assert_batch_equal(expected, actual)

    def assert_batch_equal(self, expected, actual):
        for name in vars(expected):
            left, right = getattr(expected, name), getattr(actual, name)
            self.assertTrue(left is right is None or torch.equal(left, right), name)

    def test_auxiliary_hcpe3_rows_keep_targets_and_psv_rows_are_marked_absent(self):
        tokens = bytes(empty_board_tokens())
        hcpe3 = self.root / "gct.hcpe3"
        hcpe3.write_bytes(b"RSDLHC03" + b"".join(
            struct.pack("<32sHHH96sHHHBHHBHHHH", bytes([key]) * 32, 1, 1, 0, tokens, 10, 2, 1, 2, 0xFFFF, 1, 8,
                        10, 11, 10, 5)
            for key in range(1, 12)
        ))
        hcpe3_manifest = Path(self.config["hcpe3_manifest"])
        nested = json.loads(hcpe3_manifest.read_text())
        nested.update(archives=[dict(_identity(hcpe3), size=hcpe3.stat().st_size)], auxiliary_targets=True)
        hcpe3_manifest.write_text(json.dumps(nested))
        batches = list(iter_psv_batches(self.manifest, 8))
        self.assertTrue(all(batch.moves_left is not None for batch in batches))
        moves = torch.cat([batch.moves_left for batch in batches])
        present = torch.cat([batch.policy_present for batch in batches])
        self.assertEqual(moves[present].tolist(), [1.0] * 11)
        self.assertEqual(moves[~present].tolist(), [0.0] * int((~present).sum()))
        self.assertTrue((torch.cat([batch.opponent_label for batch in batches]) == -1).all())
        self.assertEqual(torch.cat([batch.end_flags for batch in batches])[present].tolist(), [8] * 11)

    def test_ply_rows_carry_the_psv_game_ply_to_batches(self):
        tokens = bytes(empty_board_tokens())
        self.encoder.write_text(
            "#!/usr/bin/env python3\n"
            "import struct, sys\n"
            "assert '--with-ply' in sys.argv\n"
            "start = int(sys.argv[sys.argv.index('--start-record') + 1])\n"
            "policy = '--model' in sys.argv\n"
            "out = sys.stdout.buffer\n"
            "out.write(b'RSDLPS04' if policy else b'RSDLPS03')\n"
            "with open(sys.argv[-1], 'rb') as source:\n"
            "    source.seek(start * 40)\n"
            "    while row := source.read(40):\n"
            f"        out.write(bytes([row[0] % 28]) + {tokens[1:]!r} + struct.pack('<fH', row[0] / 100, row[0] * 10))\n"
            "        if policy:\n"
            "            out.write(struct.pack('<HHH', 0, 0, 0) if row[0] == 2 else\n"
            "                struct.pack('<9H', 10, 2, 2, 10, 11, 10, 2, 11, 1))\n"
            "out.flush()\n"
        )
        for policy in (None, {"model": str(self.model)}):
            changes = {"encoder_sha256": _identity(self.encoder)["sha256"]}
            if policy is not None:
                changes["policy"] = policy
            self.write_manifest(**changes)
            with self.subTest(policy=policy is not None):
                batches = list(iter_psv_batches(self.manifest, 4))
                plies = torch.cat([batch.plies for batch in batches])
                first = torch.cat([batch.tokens[:, 0] for batch in batches])
                psv = first != 0
                self.assertEqual(plies[psv].tolist(), (first[psv] * 10).tolist())
                # 混ぜた HCPE3 の行は、対局の最初の手の局面なので手数 1。
                self.assertEqual(plies[~psv].tolist(), [1] * int((~psv).sum()))

    def test_value_only_and_mixed_policy_loss(self):
        batch = next(iter_psv_batches(self.manifest, 4))
        absent = ~batch.policy_present
        self.assertFalse(batch.legal_mask[absent].any())
        self.assertTrue(_eligible(batch, 4, mixed_policy=True))
        self.assertFalse(_eligible(batch, 5, mixed_policy=True))
        self.assertFalse(_eligible(batch, 4))
        logits = torch.zeros((4, POLICY_SIZE), requires_grad=True)
        value = torch.zeros((4, 1), requires_grad=True)
        parts = policy_value_loss(logits, value, batch, compute_policy_entropy=True)
        soft = soft_policy_loss(logits, batch)
        self.assertGreater(soft.item(), 0)
        self.assertGreater(parts.policy_entropy.item(), 0)
        (parts.total + soft + parts.policy_entropy).backward()
        self.assertTrue(logits.grad[batch.policy_present].abs().any())
        self.assertFalse(logits.grad[absent].abs().any())
        self.assertTrue(value.grad[absent].abs().all())

        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        self.write_manifest()
        batches = list(iter_psv_batches(self.manifest, 4))
        self.assertEqual([len(batch.tokens) for batch in batches], [4, 4, 2])
        self.assertTrue(all(batch.policy_rows.numel() == 0 for batch in batches))
        value_only = policy_value_loss(logits, value, batches[0], compute_policy_entropy=True)
        self.assertEqual(value_only.policy.item(), 0)
        self.assertEqual(value_only.policy_entropy.item(), 0)
        self.assertEqual(soft_policy_loss(logits, batches[0]).item(), 0)
        self.assertFalse(_eligible(batches[0], 4, mixed_policy=True))

    def test_fixed_shape_policy_weights_match_eager_with_variable_policy_counts(self):
        generator = torch.Generator().manual_seed(13)

        def losses(policy, auxiliary, evaluation, batch, policy_weights=None, value_weight=1.0):
            parts = policy_value_loss(
                policy, evaluation, batch, compute_policy_entropy=True, policy_weights=policy_weights,
            )
            return torch.stack((
                parts.policy, soft_policy_loss(auxiliary, batch, policy_weights=policy_weights),
                parts.policy_entropy, parts.value * value_weight,
            ))

        for steps in (1, 2):
            policy_scale = torch.zeros(())
            for policy_count in (4, 3, 2, 3, 0):
                with self.subTest(accumulation_steps=steps, policy_count=policy_count):
                    records = synthetic_records(seed=13, count=4)
                    for row, record in enumerate(records):
                        record["policy"] = [[record["legal_labels"][0], 1]] if row < policy_count else None
                    batch = collate([validate_record(record) for record in records])
                    self.assertEqual(_eligible(batch, 4, mixed_policy=True), policy_count > 0)
                    logits = torch.randn((4, POLICY_SIZE), generator=generator)
                    soft = torch.randn((4, POLICY_SIZE), generator=generator)
                    for head in (logits, soft):
                        head[~batch.policy_present] = float("nan")
                        head.requires_grad_()
                    value = torch.randn((4, 1), generator=generator, requires_grad=True)
                    inputs = (logits, soft, value)
                    eager = losses(*inputs, batch)
                    policy_scale.fill_(1 / policy_count if policy_count else 0)
                    micro_size = 4 // steps
                    fixed_parts = []
                    for index, micro in enumerate(_micro_batches(batch, micro_size)):
                        rows = slice(index * micro_size, (index + 1) * micro_size)
                        micro = replace(_pad(micro), policy_rows=micro.policy_rows[:0])
                        fixed_parts.append(losses(
                            logits[rows], soft[rows], value[rows], micro,
                            policy_weights=micro.policy_present * policy_scale, value_weight=1 / steps,
                        ))
                    fixed = torch.stack(fixed_parts).sum(dim=0)
                    torch.testing.assert_close(fixed, eager)
                    coefficients = torch.tensor([1.3, 0.52, -0.26, 0.7])
                    torch.testing.assert_close(
                        torch.autograd.grad(fixed.dot(coefficients), inputs),
                        torch.autograd.grad(eager.dot(coefficients), inputs, materialize_grads=True),
                    )

    def test_times_out_after_the_last_row_while_encoder_is_still_running(self):
        encoder = self.encoder.read_text()
        for close_stdout in (False, True):
            with self.subTest(close_stdout=close_stdout):
                finish = "import os\nos.close(1)\n" if close_stdout else ""
                self.encoder.write_text(encoder + "out.flush()\n" + finish + "import time\ntime.sleep(5)\n")
                self.write_manifest(encoder_sha256=_identity(self.encoder)["sha256"])
                with _record_children() as children, mock.patch("rshogi_dl.psv_stream._EXIT_TIMEOUT", 0.25):
                    start = monotonic()
                    with self.assertRaisesRegex(DatasetError, "timed out closing PSV stream"):
                        next(iter_psv_batches(self.manifest, 4))
                    self.assertLess(monotonic() - start, 4)
                self.assertTrue(all(child.poll() is not None for child in children))

    def test_chunk_copy_crosses_pipe_and_input_file_boundaries(self):
        source = Path(self.config["inputs"][1]["path"])
        source.write_bytes(b"".join(bytes([index % 28]) + bytes(39) for index in range(520)))
        self.config["inputs"][1]["size"] = source.stat().st_size
        for key in ("hcpe3_manifest", "psv_fraction", "seed"):
            del self.config[key]
        self.write_manifest()
        batches = list(iter_psv_batches(self.manifest, 519))
        self.assertEqual([len(batch.tokens) for batch in batches], [519, 2])
        self.assertEqual(
            torch.cat([batch.tokens[:, 0] for batch in batches]).tolist(),
            [1] + [index % 28 for index in range(520)],
        )

    def test_rejects_encoder_failure_and_insufficient_psv(self):
        self.write_manifest(inputs=self.config["inputs"][:1])
        with self.assertRaisesRegex(DatasetError, "mixing quota"):
            list(iter_psv_batches(self.manifest, 4))
        self.encoder.write_text("#!/usr/bin/env python3\nprint('invalid')\n")
        self.write_manifest(encoder_sha256=_identity(self.encoder)["sha256"])
        with self.assertRaisesRegex(DatasetError, "unsupported PSV value stream"):
            list(iter_psv_batches(self.manifest, 4))
        self.encoder.write_text("#!/usr/bin/env python3\nimport sys\nsys.stdout.buffer.write(b'RSDLPS01')\n")
        self.write_manifest(encoder_sha256=sha256(self.encoder.read_bytes()).hexdigest())
        with self.assertRaisesRegex(DatasetError, "incomplete PSV"):
            list(iter_psv_batches(self.manifest, 4))

    def test_rejects_replacing_encoder_between_files(self):
        with closing(iter_psv_batches(self.manifest, 4)) as batches:
            next(batches)
            updated = self.encoder.with_suffix(".new")
            updated.write_bytes(self.encoder.read_bytes())
            updated.chmod(0o755)
            updated.replace(self.encoder)
            with self.assertRaisesRegex(DatasetError, "encoder changed before replay"):
                next(batches)

    def test_early_close_reports_failed_encoder(self):
        path = self.root / "large-enough.psv"
        path.write_bytes(bytes(513 * 40))
        encoded = struct.pack("<96sf", bytes(empty_board_tokens()), 0.5)
        self.encoder.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"sys.stdout.buffer.write(b'RSDLPS01' + {encoded!r} * 512)\n"
            "sys.exit(23)\n"
        )
        self.write_manifest(
            inputs=[{"path": str(path), "size": path.stat().st_size}],
            encoder_sha256=_identity(self.encoder)["sha256"],
        )
        with _record_children() as children, closing(iter_psv_batches(self.manifest, 4)) as batches:
            next(batches)
            child = next(child for child in children if child.args[0] == self.encoder)
            self.assertEqual(child.wait(timeout=5), 23)
            with self.assertRaisesRegex(DatasetError, "PSV encoder failed"):
                batches.close()

    def use_proportional_hcpe3(self):
        archive = self.root / "gct.hcpe3"
        archive.write_bytes(_multi_row_archive(13, range(1, 12), 2))
        hcpe3_manifest = Path(self.config["hcpe3_manifest"])
        config = json.loads(hcpe3_manifest.read_text())
        config["archives"] = [dict(_identity(archive), size=archive.stat().st_size)]
        hcpe3_manifest.write_text(json.dumps(config))
        fingerprint = hcpe3_stream.hcpe3_dataset_info(hcpe3_manifest)["fingerprint"]
        rows = [hcpe3_stream._count_archive(hcpe3_manifest, 0, fingerprint)]
        hcpe3_manifest.write_text(json.dumps(dict(config, archive_rows=rows, shuffle_buffer_rows=3)))
        self.write_manifest()

    def test_saved_hcpe3_mix_state_resumes_psv_batches(self):
        self.use_proportional_hcpe3()
        with (
            mock.patch("rshogi_dl.hcpe3_stream._KEPT_STATE_MARKS", 1000),
        ):
            marks = hcpe3_stream.InputStateMarks(range(0, 100, 2))
            full = list(iter_psv_batches(self.manifest, 4, marks=marks))
            restored = 0
            for batches in range(1, len(full)):
                start_row = 4 * batches
                start_psv = psv_cursor((3, 10), start_row)
                state = marks.capture(start_row - start_psv)
                restored += state is not None and state.position == start_row - start_psv
                resumed = list(iter_psv_batches(
                    self.manifest, 4, start_row=start_row, start_psv=start_psv, state=state,
                ))
                self.assertEqual(len(resumed), len(full) - batches)
                for expected, actual in zip(full[batches:], resumed, strict=True):
                    self.assert_batch_equal(expected, actual)
            self.assertGreater(restored, 2)

    def test_trainer_saves_and_resumes_from_hcpe3_mix_state(self):
        self.use_proportional_hcpe3()
        validation_source = self.root / "validation.jsonl"
        write_jsonl(validation_source, synthetic_records(seed=7, count=3))
        validation = self.root / "validation"
        convert_jsonl(
            validation_source, validation, teacher_kind="synthetic-validation-targets",
            split="validation", training_status="validation-only",
        )
        config = TrainerConfig(
            max_steps=6, batch_size=4, threads=1, deterministic=True, validation_only=True,
            validation_batches=1, checkpoint_every=2,
        )

        def train(name, settings, **options):
            return run_training(self.manifest, validation, self.root / name, TEST_CONFIG, settings, **options)

        first = self.root / "first" / "resume-final.pt"

        def assert_same_as_full(name, report):
            self.assertEqual(full["progress"], report["progress"])
            expected = load_resume(self.root / "full" / "resume-final.pt")
            actual = load_resume(self.root / name / "resume-final.pt")
            for key, parameter in expected["model_state"].items():
                self.assertTrue(torch.equal(parameter, actual["model_state"][key]), key)

        def restored_state(name, settings):
            mixed.reset_mock()
            errors = StringIO()
            with redirect_stderr(errors):
                report = train(name, settings, resume=first)
            assert_same_as_full(name, report)
            return mixed.call_args.args[6], errors.getvalue()

        with mock.patch("rshogi_dl.hcpe3_stream._mixed_rows", wraps=hcpe3_stream._mixed_rows) as mixed:
            full = train("full", config)
            self.assertFalse(list((self.root / "full").glob("*.input-state")))
            train("first", replace(config, max_steps=2, save_input_state=True))
            self.assertTrue(first.with_suffix(".input-state").exists())
            self.assertFalse((self.root / "first" / "resume-0000000002.input-state").exists())

            source_partial = self.root / "first" / ".resume-final.input-state.partial"
            source_partial.write_bytes(b"may belong to another run")
            own_partial = self.root / "resumed" / ".resume-0000000004.input-state.partial"
            save = hcpe3_stream.save_input_state

            def save_and_leave_partial(path, saved_state):
                # 書き出しの途中で止まった run の残りを、次の書き出しが消すかを見る。
                result = save(path, saved_state)
                if path.name == "resume-0000000004.input-state":
                    own_partial.write_bytes(b"left by a stopped run")
                return result

            with mock.patch("rshogi_dl.hcpe3_stream.save_input_state", side_effect=save_and_leave_partial):
                state, _ = restored_state("resumed", replace(config, save_input_state=True))
            self.assertIsNotNone(state)
            self.assertTrue(source_partial.exists())
            self.assertFalse(own_partial.exists())
            source_partial.unlink()
            self.assertTrue((self.root / "resumed" / "resume-0000000004.input-state").exists())

            state, _ = restored_state("resumed-without-option", config)
            self.assertIsNotNone(state)
            self.assertFalse(list((self.root / "resumed-without-option").glob("*.input-state")))

            kept = replace(config, save_input_state=True, checkpoint_keep_latest=1)
            train("kept", kept)
            self.assertEqual(
                sorted(path.name for path in (self.root / "kept").glob("*.input-state")),
                ["resume-0000000004.input-state", "resume-final.input-state"],
            )

            with mock.patch("rshogi_dl.hcpe3_stream.save_input_state", side_effect=OSError(28, "No space left")):
                errors = StringIO()
                with redirect_stderr(errors):
                    train("no-space", replace(config, save_input_state=True))
            self.assertIn("could not save the input state", errors.getvalue())
            self.assertTrue((self.root / "no-space" / "resume-0000000004.pt").exists())
            self.assertFalse(list((self.root / "no-space").glob("*.input-state")))

            saved = first.with_suffix(".input-state")
            data = bytearray(saved.read_bytes())
            data[len(data) // 2] ^= 1
            saved.write_bytes(data)
            state, warnings = restored_state("resumed-corrupt", config)
            self.assertIsNone(state)
            self.assertIn("ignoring the saved input state", warnings)

    def test_marks_survive_the_trainer_read_ahead(self):
        self.use_proportional_hcpe3()
        boundaries = [(rows, rows - psv_cursor((3, 10), rows)) for rows in range(4, 32, 4)]
        marks = hcpe3_stream.InputStateMarks(position for _, position in boundaries)
        full = list(iter_psv_batches(self.manifest, 4))
        with ThreadPoolExecutor(max_workers=1) as executor:
            source = _read_ahead(iter_psv_batches(self.manifest, 4, marks=marks), executor)
            states = []
            for (rows, position), _ in zip(boundaries, source):
                state = marks.capture(position)
                self.assertEqual(state.position, position)
                states.append((rows, state))
            source.close()
        for rows, state in states:
            resumed = list(iter_psv_batches(
                self.manifest, 4, start_row=rows, start_psv=psv_cursor((3, 10), rows), state=state,
            ))
            for expected, actual in zip(full[rows // 4:], resumed, strict=True):
                self.assert_batch_equal(expected, actual)

    def test_trainer_checkpoint_resumes_with_the_same_model_and_cursor(self):
        validation_source = self.root / "validation.jsonl"
        write_jsonl(validation_source, synthetic_records(seed=7, count=3))
        validation = self.root / "validation"
        convert_jsonl(
            validation_source, validation, teacher_kind="synthetic-validation-targets",
            split="validation", training_status="validation-only",
        )
        config = TrainerConfig(
            max_steps=6, batch_size=4, threads=1, deterministic=True, validation_only=True,
            validation_batches=1, gradient_accumulation_steps=2,
        )

        def train(name, settings, **options):
            return run_training(self.manifest, validation, self.root / name, TEST_CONFIG, settings, **options)

        full = train("full", config)
        first = train("first", replace(config, max_steps=2))
        checkpoint = self.root / "first" / "resume-final.pt"
        self.assertEqual(first["progress"]["psv_cursor"], 2)
        self.assertEqual(load_resume(checkpoint)["progress"]["psv_cursor"], 2)
        with _record_children() as children:
            resumed = train("resumed", config, resume=checkpoint)
        self.assertEqual(self.starts(children), [("second.psv", 1)])
        self.assertEqual(full["progress"], resumed["progress"])
        self.assertEqual(full["progress"]["psv_cursor"], 4)
        self.assertEqual(full["datasets"]["validation"]["path"], str(validation))
        self.assertEqual(full["progress"]["samples_seen"], 15)
        self.assertEqual(full["progress"]["epoch"], 1)
        expected = load_resume(self.root / "full" / "resume-final.pt")
        actual = load_resume(self.root / "resumed" / "resume-final.pt")
        for name, parameter in expected["model_state"].items():
            self.assertTrue(torch.equal(parameter, actual["model_state"][name]), name)
