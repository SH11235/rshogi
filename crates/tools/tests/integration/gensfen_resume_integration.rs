#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_gensfen");

fn write_engine(dir: &Path, crash_on_go: bool) -> PathBuf {
    let path = dir.join("mock-engine.sh");
    let go_action = if crash_on_go {
        "exit 42"
    } else {
        "sleep 0.05; printf 'info score cp 0 nodes 1\\nbestmove 7g7f\\n'"
    };
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    usi) printf 'id name resume-test\\nusiok\\n' ;;\n    isready) printf 'readyok\\n' ;;\n    go*) {go_action} ;;\n    quit) break ;;\n  esac\ndone\n"
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).unwrap();
    path
}

/// 2 回目以降の `go` に、返したパスのファイルが消えるまで応答しないエンジンを作る。
fn write_held_engine(dir: &Path) -> (PathBuf, PathBuf) {
    let engine = write_engine(dir, false);
    let hold = dir.join("hold");
    let answered = dir.join("answered");
    fs::write(&hold, b"").unwrap();
    let wait = format!(
        "while [ -e '{}' ] && [ -e '{}' ]; do sleep 0.01; done; : > '{}'; ",
        hold.display(),
        answered.display(),
        answered.display()
    );
    let script = fs::read_to_string(&engine).unwrap().replace("sleep 0.05; ", &wait);
    fs::write(&engine, script).unwrap();
    (engine, hold)
}

fn base_command(engine: &Path, out_dir: &Path) -> Command {
    command_with_concurrency(engine, out_dir, 2)
}

fn command_with_concurrency(engine: &Path, out_dir: &Path, concurrency: usize) -> Command {
    let mut command = Command::new(BIN);
    command.args([
        "--native=false",
        "--engine-path",
        engine.to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--games",
        "4",
        "--nodes",
        "1",
        "--max-moves",
        "1",
        "--concurrency",
        &concurrency.to_string(),
        "--dedup-hash-size",
        "0",
        "--shuffle-seed",
        "42",
        "--emit-game-id-sidecar",
        out_dir.join("gensfen.game_ids.bin").to_str().unwrap(),
        "--log-info",
        "--emit-eval-file",
        "--emit-metrics",
    ]);
    command
}

fn wait_for_first_result(child: &mut Child, out_dir: &Path) {
    let checkpoint = out_dir.join("gensfen.w0.jsonl");
    let deadline = Instant::now() + Duration::from_secs(60);
    // 書きかけの行は JSON として読めないので数えない。
    while !fs::read_to_string(&checkpoint).is_ok_and(|text| {
        text.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|value| value["type"] == "result")
        })
    }) {
        assert!(child.try_wait().unwrap().is_none(), "gensfen exited before result checkpoint");
        assert!(Instant::now() < deadline, "timed out waiting for result checkpoint");
        thread::sleep(Duration::from_millis(10));
    }
}

fn result_ids(path: &Path) -> Vec<u32> {
    let mut ids: Vec<u32> = fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            (value["type"] == "result").then(|| value["game_id"].as_u64().unwrap() as u32)
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn result_values(path: &Path) -> Vec<serde_json::Value> {
    let mut values: Vec<_> = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|value| value["type"] == "result")
        .collect();
    values.sort_by_key(|value| value["game_id"].as_u64().unwrap());
    values
}

fn sidecar_ids(path: &Path) -> Vec<u32> {
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes.len() % 4, 0);
    let mut ids: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    ids.sort_unstable();
    ids
}

fn assert_exact_outputs(out_dir: &Path) {
    assert_eq!(result_ids(&out_dir.join("gensfen.jsonl")), vec![1, 2, 3, 4]);
    assert_eq!(fs::metadata(out_dir.join("gensfen.psv")).unwrap().len(), 4 * 40);
    assert_eq!(sidecar_ids(&out_dir.join("gensfen.game_ids.bin")), vec![1, 2, 3, 4]);
    for (path, expected_lines) in [
        ("gensfen.info.jsonl", 4),
        ("gensfen.eval.txt", 12),
        ("gensfen.metrics.jsonl", 4),
    ] {
        assert_eq!(
            fs::read_to_string(out_dir.join(path)).unwrap().lines().count(),
            expected_lines,
            "unexpected line count in {path}"
        );
    }
}

#[test]
fn resume_rejects_missing_worker_output_without_truncating_psv() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("missing-sidecar");
    let (engine, hold) = write_held_engine(dir.path());
    let mut child = command_with_concurrency(&engine, &out_dir, 1)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_first_result(&mut child, &out_dir);
    child.kill().unwrap();
    child.wait().unwrap();
    fs::remove_file(&hold).unwrap();

    let psv = out_dir.join("gensfen.w0.psv");
    let psv_before = fs::read(&psv).unwrap();
    fs::remove_file(out_dir.join("gensfen.w0.game_ids.bin")).unwrap();
    let status = command_with_concurrency(&engine, &out_dir, 1)
        .args(["--resume", "--force-unlock"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(fs::read(&psv).unwrap(), psv_before);
}

#[test]
fn output_collision_detection_resolves_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("symlink-collision");
    fs::create_dir(&out_dir).unwrap();
    let worker_path = out_dir.join("gensfen.w0.psv");
    fs::write(&worker_path, b"preserve").unwrap();
    let training_alias = out_dir.join("training-alias.psv");
    symlink(&worker_path, &training_alias).unwrap();
    let engine = write_engine(dir.path(), false);

    let status = command_with_concurrency(&engine, &out_dir, 1)
        .args(["--output-training-data", training_alias.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(fs::read(&worker_path).unwrap(), b"preserve");
    assert!(!out_dir.join(".gensfen.lock").exists());
}

#[test]
fn resume_rolls_back_to_last_fsync_interval_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("fsync-boundary");
    let engine = write_engine(dir.path(), false);
    let status = command_with_concurrency(&engine, &out_dir, 1)
        .args(["--fsync-interval-games", "2"])
        .env("RSHOGI_GENSFEN_FAULT", "before_result:4")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(result_ids(&out_dir.join("gensfen.jsonl")), vec![1, 2]);
    assert_eq!(fs::metadata(out_dir.join("gensfen.psv")).unwrap().len(), 2 * 40);

    assert!(
        command_with_concurrency(&engine, &out_dir, 1)
            .args(["--resume", "--fsync-interval-games", "2"])
            .status()
            .unwrap()
            .success()
    );
    assert_exact_outputs(&out_dir);
    for relative in [
        "gensfen.w0.jsonl",
        "gensfen.w0.psv",
        "gensfen.w0.game_ids.bin",
        "gensfen.w0.info.jsonl",
        "gensfen.w0.eval.txt",
        "gensfen.w0.metrics.jsonl",
        ".gensfen.finalization.json",
        ".gensfen.finalization.json.tmp",
        ".gensfen.lock",
    ] {
        assert!(!out_dir.join(relative).exists(), "{relative} remains after resume");
    }
}

#[test]
fn worker_crash_returns_nonzero_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("run");
    let engine = write_engine(dir.path(), true);
    let status: ExitStatus = base_command(&engine, &out_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
}

#[test]
fn successful_worker_exit_rejects_missing_output_before_finalization() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("run");
    let engine = write_engine(dir.path(), false);
    let missing = out_dir.join("gensfen.w0.psv");
    let script = fs::read_to_string(&engine).unwrap().replace("sleep 0.05; ", "");
    fs::write(&engine, format!("{script}rm -f -- '{}'\n", missing.display())).unwrap();
    let output = command_with_concurrency(&engine, &out_dir, 1).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("gensfen.w0.psv is missing"), "{stderr}");
    assert!(!out_dir.join(".gensfen.finalization.json").exists());
    assert!(!out_dir.join("gensfen.finalized.json").exists());
}

#[test]
fn non_resume_rejects_existing_training_output_and_merge_temp() {
    let dir = tempfile::tempdir().unwrap();
    let engine = write_engine(dir.path(), false);

    let training_dir = dir.path().join("existing-training");
    fs::create_dir(&training_dir).unwrap();
    let training_path = training_dir.join("gensfen.psv");
    fs::write(&training_path, b"keep").unwrap();
    assert!(!base_command(&engine, &training_dir).status().unwrap().success());
    assert_eq!(fs::read(&training_path).unwrap(), b"keep");

    let merge_dir = dir.path().join("existing-merge");
    fs::create_dir(&merge_dir).unwrap();
    let merge_path = merge_dir.join(".gensfen.jsonl.merge.tmp");
    fs::write(&merge_path, b"incomplete").unwrap();
    assert!(!base_command(&engine, &merge_dir).status().unwrap().success());
    assert_eq!(fs::read(&merge_path).unwrap(), b"incomplete");
}

#[test]
fn uncommitted_worker_tails_are_not_finalized() {
    for fault in ["before_result", "result_partial", "sidecar_partial"] {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join(fault);
        let engine = write_engine(dir.path(), false);
        let status = base_command(&engine, &out_dir)
            .env("RSHOGI_GENSFEN_FAULT", fault)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "fault {fault} unexpectedly succeeded");
        assert!(result_ids(&out_dir.join("gensfen.jsonl")).is_empty());
        assert_eq!(fs::metadata(out_dir.join("gensfen.psv")).unwrap().len(), 0);
        assert_eq!(fs::metadata(out_dir.join("gensfen.game_ids.bin")).unwrap().len(), 0);
        assert_eq!(fs::metadata(out_dir.join("gensfen.info.jsonl")).unwrap().len(), 0);
        assert_eq!(fs::metadata(out_dir.join("gensfen.eval.txt")).unwrap().len(), 0);
        assert_eq!(fs::metadata(out_dir.join("gensfen.metrics.jsonl")).unwrap().len(), 0);

        assert!(base_command(&engine, &out_dir).arg("--resume").status().unwrap().success());
        assert_exact_outputs(&out_dir);
    }
}

#[test]
fn finalization_rename_is_idempotent_after_abort() {
    for rename_index in [1, 3, 6] {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join(format!("rename-{rename_index}"));
        let engine = write_engine(dir.path(), false);
        let status = command_with_concurrency(&engine, &out_dir, 1)
            .env("RSHOGI_GENSFEN_FAULT", format!("after_final_rename_{rename_index}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "rename fault {rename_index} unexpectedly succeeded");
        assert!(out_dir.join(".gensfen.finalization.json").exists());

        assert!(
            command_with_concurrency(&engine, &out_dir, 1)
                .args(["--resume", "--force-unlock"])
                .status()
                .unwrap()
                .success()
        );
        assert_exact_outputs(&out_dir);
        assert!(!out_dir.join(".gensfen.finalization.json").exists());
    }
}

#[test]
fn finalization_journal_atomic_rename_faults_are_recoverable() {
    for fault in ["before_journal_rename", "after_journal_rename"] {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join(fault);
        let engine = write_engine(dir.path(), false);
        let status = command_with_concurrency(&engine, &out_dir, 1)
            .env("RSHOGI_GENSFEN_FAULT", fault)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "journal fault {fault} unexpectedly succeeded");

        assert!(
            command_with_concurrency(&engine, &out_dir, 1)
                .args(["--resume", "--force-unlock"])
                .status()
                .unwrap()
                .success()
        );
        assert_exact_outputs(&out_dir);
        assert!(!out_dir.join(".gensfen.finalization.json").exists());
        assert!(!out_dir.join(".gensfen.finalization.json.tmp").exists());
    }
}

#[test]
fn merge_staging_without_journal_is_regenerated_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("before-journal");
    let engine = write_engine(dir.path(), false);
    let status = command_with_concurrency(&engine, &out_dir, 1)
        .env("RSHOGI_GENSFEN_FAULT", "before_journal_write")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(out_dir.join(".gensfen.jsonl.merge.tmp").exists());
    assert!(!out_dir.join(".gensfen.finalization.json").exists());
    assert!(!out_dir.join(".gensfen.finalization.json.tmp").exists());

    assert!(
        command_with_concurrency(&engine, &out_dir, 1)
            .arg("--resume")
            .status()
            .unwrap()
            .success()
    );
    assert_exact_outputs(&out_dir);
    assert!(!out_dir.join(".gensfen.jsonl.merge.tmp").exists());
}

#[test]
fn finalization_cleanup_crash_discards_already_committed_worker_temps() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("cleanup");
    let engine = write_engine(dir.path(), false);
    let status = base_command(&engine, &out_dir)
        .env("RSHOGI_GENSFEN_FAULT", "after_worker_temp_delete_1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(out_dir.join(".gensfen.finalization.json").exists());
    assert!(out_dir.join("gensfen.jsonl").exists());
    assert!((0..2).any(|worker| out_dir.join(format!("gensfen.w{worker}.jsonl")).exists()));

    assert!(
        base_command(&engine, &out_dir)
            .args(["--resume", "--force-unlock"])
            .status()
            .unwrap()
            .success()
    );
    assert_exact_outputs(&out_dir);
    assert!(!out_dir.join(".gensfen.finalization.json").exists());
    for worker in 0..2 {
        assert!(!out_dir.join(format!("gensfen.w{worker}.jsonl")).exists());
    }
}

#[test]
fn resume_rejects_same_length_final_content_corruption_without_rebaselining_hash() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("same-length-corruption");
    let engine = write_engine(dir.path(), false);
    assert!(base_command(&engine, &out_dir).status().unwrap().success());
    let state_path = out_dir.join("gensfen.finalized.json");
    let state_before = fs::read(&state_path).unwrap();
    let psv_path = out_dir.join("gensfen.psv");
    let mut psv = fs::read(&psv_path).unwrap();
    psv[0] ^= 0x80;
    fs::write(&psv_path, &psv).unwrap();

    let status = base_command(&engine, &out_dir)
        .arg("--resume")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(fs::read(&state_path).unwrap(), state_before);
    assert_eq!(fs::read(&psv_path).unwrap(), psv);
    assert!(!out_dir.join(".gensfen.finalization.json").exists());
}

#[test]
fn resume_rejects_replaced_path_valued_usi_option_content() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("option-model");
    let engine = write_engine(dir.path(), false);
    let model = dir.path().join("eval.bin");
    fs::write(&model, b"model-a").unwrap();
    let option = format!("EvalFile={}", model.display());
    assert!(
        base_command(&engine, &out_dir)
            .args(["--usi-option", &option])
            .status()
            .unwrap()
            .success()
    );
    fs::write(&model, b"model-b").unwrap();
    assert!(
        !base_command(&engine, &out_dir)
            .args(["--usi-option", &option, "--resume"])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn uninterrupted_and_hard_kill_resume_outputs_match() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, hold) = write_held_engine(dir.path());
    let full_dir = dir.path().join("full");
    let resumed_dir = dir.path().join("resumed");

    let mut child = command_with_concurrency(&engine, &resumed_dir, 1)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_first_result(&mut child, &resumed_dir);
    child.kill().unwrap();
    child.wait().unwrap();
    fs::remove_file(&hold).unwrap();
    assert_eq!(result_ids(&resumed_dir.join("gensfen.w0.jsonl")).len(), 1);
    assert!(command_with_concurrency(&engine, &full_dir, 1).status().unwrap().success());
    assert!(
        command_with_concurrency(&engine, &resumed_dir, 1)
            .args(["--resume", "--force-unlock"])
            .status()
            .unwrap()
            .success()
    );

    assert_eq!(
        fs::read(full_dir.join("gensfen.psv")).unwrap(),
        fs::read(resumed_dir.join("gensfen.psv")).unwrap()
    );
    assert_eq!(
        fs::read(full_dir.join("gensfen.game_ids.bin")).unwrap(),
        fs::read(resumed_dir.join("gensfen.game_ids.bin")).unwrap()
    );
    assert_eq!(
        result_values(&full_dir.join("gensfen.jsonl")),
        result_values(&resumed_dir.join("gensfen.jsonl"))
    );
}
