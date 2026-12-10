from contextlib import closing
from dataclasses import replace
from hashlib import sha256
import json
from pathlib import Path
import struct
import tempfile
from time import monotonic
import unittest
from unittest import mock

import torch

from rshogi_dl._step_graph import _eligible, _pad
from rshogi_dl.contract import POLICY_SIZE
from rshogi_dl.data import collate, validate_record
from rshogi_dl.hcpe3_stream import FORMAT as HCPE3_FORMAT
from rshogi_dl.loss import policy_value_loss, soft_policy_loss
from rshogi_dl.model import TEST_CONFIG
from rshogi_dl.psv_stream import FORMAT, iter_psv_batches, psv_dataset_info
from rshogi_dl.sharded import DatasetError, convert_jsonl
from rshogi_dl.trainer import TrainerConfig, _datasets, _micro_batches, run_training
from rshogi_dl.trainer_checkpoint import ResumeError, load_resume

from .support import artifact_tempdir, empty_board_tokens, synthetic_records, write_jsonl
from .test_hcpe3_stream import _encoder, _identity, _record_children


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
        self.write_manifest()

    def write_manifest(self, **changes):
        self.manifest.write_text(json.dumps({**self.config, **changes}))

    def starts(self, children):
        return [
            (Path(child.args[-1]).name, int(child.args[child.args.index("--start-record") + 1]))
            for child in children if child.args[0] == self.encoder
        ]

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
        model = self.root / "model.onnx"
        model.write_bytes(b"first model")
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
        model.write_bytes(b"second model")
        with self.assertRaisesRegex(DatasetError, "changed before opening"):
            next(iter_psv_batches(self.manifest, 4, start_row=8, start_psv=2, expected_fingerprint=valid["fingerprint"]))

    def test_policy_targets_in_mixed_batches_are_graph_eligible(self):
        model = self.root / "model.onnx"
        model.write_bytes(b"model")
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
        model = self.root / "model.onnx"
        model.write_bytes(b"model")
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
            self.assertTrue(torch.equal(getattr(expected, name), getattr(actual, name)), name)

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
