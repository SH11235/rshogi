#![cfg(unix)]
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;
use std::process::Command;

fn engine(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
printf 'launch %s\n' "$$" >> "$LAUNCH_LOG"
trap 'printf "exit %s\n" "$$" >> "$LAUNCH_LOG"' EXIT
played=0
while IFS= read -r line; do
  case "$line" in
    usi) printf 'id name output-mock
usiok
' ;;
    isready) printf 'readyok
' ;;
    go*) played=1; printf 'bestmove resign
' ;;
    quit)
      if [ "${FAIL_QUIT_AFTER_PLAY:-0}" = 1 ] && [ "${played:-0}" = 1 ]; then exit 7; fi
      break ;;
  esac
done
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn tournament_command(engine: &Path, output: &Path, labels: &[&str], launches: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tournament"));
    for label in labels {
        cmd.arg("--engine").arg(engine).arg(format!("--engine-label={label}"));
    }
    cmd.args([
        "--games",
        "1",
        "--concurrency",
        "1",
        "--nodes",
        "1",
        "--out-dir",
    ])
    .arg(output)
    .env("LAUNCH_LOG", launches);
    cmd
}

fn run(engine: &Path, output: &Path, labels: &[&str], launches: &Path) -> std::process::Output {
    tournament_command(engine, output, labels, launches).output().unwrap()
}

#[test]
fn base_vs_n_preserves_colors_and_limits_live_engines() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let output = dir.path().join("run");
    let launches = dir.path().join("launches");
    let result = tournament_command(&mock, &output, &["base", "a", "b"], &launches)
        .args(["--base-label", "base"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.lines().any(|line| line == "Engine swaps: 1"), "{stdout}");

    for (index, opponent) in [(1, "a"), (2, "b")] {
        let jsonl =
            fs::read_to_string(output.join(format!("pair-0-{index}__base-vs-{opponent}.jsonl")))
                .unwrap();
        let rows: Vec<Value> =
            jsonl.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let [meta, first_move, first_result, second_move, second_result] = rows.as_slice() else {
            panic!("unexpected JSONL rows: {jsonl}");
        };
        assert_eq!(meta["engine_cmd"]["label_black"], "base");
        assert_eq!(meta["engine_cmd"]["label_white"], opponent);
        for (slot, ((played, result), (black, white))) in
            [(first_move, first_result), (second_move, second_result)]
                .into_iter()
                .zip([("base", opponent), (opponent, "base")])
                .enumerate()
        {
            assert_eq!(played["type"], "move");
            assert_eq!(played["engine"], black);
            assert_eq!(result["type"], "result");
            assert_eq!(result["pair_slot"], slot);
            assert_eq!(result["reason"], "resign");
            assert_eq!(result["winner"], white);
        }
    }

    let events = fs::read_to_string(launches).unwrap();
    let mut live = HashSet::new();
    let mut peak = 0;
    let mut launch_count = 0;
    for line in events.lines() {
        let (event, pid) = line.split_once(' ').unwrap();
        match event {
            "launch" => {
                assert!(live.insert(pid), "{events}");
                peak = peak.max(live.len());
                launch_count += 1;
            }
            "exit" => assert!(live.remove(pid), "{events}"),
            _ => panic!("unknown engine event: {line}"),
        }
    }
    assert!(live.is_empty(), "{events}");
    assert_eq!(peak, 2, "{events}");
    assert_eq!(launch_count, 6, "{events}");
    let init = fs::read_to_string(output.join(tools::selfplay::ENGINE_INIT_FILE_NAME)).unwrap();
    let rows = init
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), launch_count);
    for (row, pid) in
        rows.iter().zip(events.lines().filter_map(|line| line.strip_prefix("launch ")))
    {
        assert_eq!(row["type"], "engine_init");
        assert_eq!(row["ready"], true);
        assert!(row["error"].is_null());
        assert_eq!(row["pid"], pid.parse::<u32>().unwrap());
        assert_eq!(
            row["label"],
            ["base", "a", "b"][row["engine_index"].as_u64().unwrap() as usize]
        );
    }
    assert!(rows[..3].iter().all(|row| {
        row["phase"] == "preflight" && row["worker_id"].is_null() && row["slot_index"].is_null()
    }));
    assert!(rows[3..].iter().all(|row| {
        row["phase"] == "match" && row["worker_id"] == 1 && row["slot_index"].is_null()
    }));
}

#[test]
fn failed_preflight_can_rerun_in_the_same_output_directory() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let third_engine = dir.path().join("third.sh");
    fs::write(
        &third_engine,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    usi) printf '%s\n' 'usiok' ;;
    isready) printf '%s\n' 'info string initialization failed'; exit 1 ;;
  esac
done
"#,
    )
    .unwrap();
    fs::set_permissions(&third_engine, fs::Permissions::from_mode(0o755)).unwrap();
    let output = dir.path().join("run");
    let launches = dir.path().join("launches");
    let tournament = || {
        let mut cmd = tournament_command(&mock, &output, &["a", "b"], &launches);
        cmd.arg("--engine").arg(&third_engine).arg("--engine-label=c");
        cmd
    };
    let result = tournament().args(["--base-label", "missing"]).output().unwrap();
    assert!(!result.status.success());
    let init = output.join(tools::selfplay::ENGINE_INIT_FILE_NAME);
    assert!(!init.exists());

    let result = tournament().output().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(stderr.contains("engine preflight failed for c"), "{stderr}");
    assert!(stderr.contains("c: engine exited unexpectedly"), "{stderr}");
    assert!(stderr.contains("typical causes:"), "{stderr}");
    let rows = fs::read_to_string(&init).unwrap();
    let rows = rows
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    let failed = &rows[2];
    assert_eq!(failed["phase"], "preflight");
    assert_eq!(failed["label"], "c");
    assert!(failed["pid"].as_u64().is_some_and(|pid| pid > 0));
    assert_eq!(failed["ready"], false);
    assert_eq!(failed["error"], "c: engine exited unexpectedly");
    assert_eq!(failed["info_strings"], serde_json::json!(["info string initialization failed"]));
    assert!(!output.join("meta.json").exists());

    engine(&third_engine);
    let result = tournament().output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let rows = fs::read_to_string(init).unwrap();
    let preflight = rows
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["phase"] == "preflight")
        .count();
    assert_eq!(preflight, 3);
    assert!(output.join("pair-0-2__a-vs-c.jsonl").exists());
}

#[test]
fn tournament_logs_ponder_sync_error_as_failed_initialization() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    fs::write(
        &mock,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    usi) printf '%s\n' 'usiok' ;;
    'setoption name USI_Ponder value true') ponder=true ;;
    isready)
      if [ "$ponder" = true ]; then
        printf '%s\n' 'info string ponder sync' 'info string Error: ponder failed'
      else
        printf '%s\n' 'info string initial sync'
      fi
      printf '%s\n' 'readyok' ;;
    quit) break ;;
  esac
done
"#,
    )
    .unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();
    let launches = dir.path().join("launches");

    for (phase, labels) in [
        ("match", &["a", "b"][..]),
        ("preflight", &["a", "b", "c"][..]),
    ] {
        let output = dir.path().join(phase);
        let result = tournament_command(&mock, &output, labels, &launches)
            .args(["--ponder", "0:true"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(stderr.contains("a: info string Error: ponder failed"), "{stderr}");
        let init = fs::read_to_string(output.join(tools::selfplay::ENGINE_INIT_FILE_NAME)).unwrap();
        let failed: Value = serde_json::from_str(init.trim()).unwrap();
        assert_eq!(failed["phase"], phase);
        assert!(failed["pid"].as_u64().is_some_and(|pid| pid > 0));
        assert_eq!(failed["ready"], false);
        assert_eq!(failed["error"], "a: info string Error: ponder failed");
        assert_eq!(failed["info_strings"], serde_json::json!(["info string initial sync"]));
    }
}

#[test]
fn read_only_leftover_engine_init_log_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let output = dir.path().join("run");
    fs::create_dir(&output).unwrap();
    let init = output.join(tools::selfplay::ENGINE_INIT_FILE_NAME);
    fs::write(&init, "previous startup log\n").unwrap();
    fs::set_permissions(&init, fs::Permissions::from_mode(0o444)).unwrap();
    if fs::OpenOptions::new().write(true).open(&init).is_ok() {
        return;
    }

    let result = run(&mock, &output, &["a", "b"], &dir.path().join("launches"));
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert!(
        !stderr.contains(&format!("warning: failed to open {}", init.display())),
        "{stderr}"
    );
    let log = fs::read_to_string(&init).unwrap();
    assert!(!log.contains("previous startup log"), "{log}");
    assert!(log.lines().count() > 0, "{log}");
    let card = fs::read_to_string(output.join("pair-0-1__a-vs-b.jsonl")).unwrap();
    let completed = card.lines().filter(|line| {
        let row: Value = serde_json::from_str(line).unwrap();
        row["type"] == "result" && row["reason"] == "resign"
    });
    assert_eq!(completed.count(), 2);
}

#[test]
fn engine_exit_failure_during_swap_invalidates_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let output = dir.path().join("run");
    let launches = dir.path().join("launches");
    let result = tournament_command(&mock, &output, &["base", "a", "b"], &launches)
        .args(["--base-label", "base"])
        .env("FAIL_QUIT_AFTER_PLAY", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("engine a exited with exit status: 7"), "{stderr}");
    let meta: Value = serde_json::from_slice(&fs::read(output.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["run_status"], "worker_failed");
    assert_eq!(meta["invalid"], true);
    assert_eq!(meta["unreturned_games"], 1);

    let events = fs::read_to_string(launches).unwrap();
    assert_eq!(events.lines().filter(|line| line.starts_with("launch ")).count(), 5);
}

#[test]
fn live_engine_limit_of_one_is_rejected_before_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let launches = dir.path().join("launches");
    let result = tournament_command(&mock, &dir.path().join("run"), &["a", "b"], &launches)
        .args(["--max-live-engines-per-worker", "1"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("--max-live-engines-per-worker must be 0 or at least 2"),
        "{stderr}"
    );
    assert!(!launches.exists());
}

#[test]
fn colliding_labels_produce_six_distinct_complete_card_files() {
    assert_complete_cards(&["a", "b-vs-c", "a-vs-b", "c"], &["a", "b-vs-c", "a-vs-b", "c"]);
}

#[test]
fn sanitized_and_truncated_labels_preserve_original_metadata_and_distinct_cards() {
    let long_a = format!("{}a", "x".repeat(48));
    let long_b = format!("{}b", "x".repeat(48));
    assert_complete_cards(
        &["a/b", "a\\b", &long_a, &long_b],
        &["a-b", "a-b", &"x".repeat(48), &"x".repeat(48)],
    );
    assert_complete_cards(
        &["", "日本語", "../: *?\"<>|", "-Step_200000.nnue-"],
        &["engine", "engine", "engine", "Step_200000-nnue"],
    );
}

fn assert_complete_cards(labels: &[&str; 4], display_labels: &[&str; 4]) {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let output = dir.path().join("run");
    let result = run(&mock, &output, labels, &dir.path().join("launches"));
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let jsonls = fs::read_dir(&output)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.path().extension().is_some_and(|ext| ext == "jsonl")
                && entry.file_name() != tools::selfplay::ENGINE_INIT_FILE_NAME
        })
        .count();
    assert_eq!(jsonls, 6);
    let meta: Value = serde_json::from_slice(&fs::read(output.join("meta.json")).unwrap()).unwrap();
    for (i, label) in labels.iter().enumerate() {
        assert_eq!(meta["engines"][i]["label"], *label);
    }
    #[cfg(feature = "csa-replay")]
    {
        use tools::replay::{GameSource, JsonlSource};
        let source = JsonlSource::new(&output);
        let index = source.build_index().unwrap();
        assert_eq!(index.pair_files.len(), 6);
        assert_eq!(index.entries.len(), 12);
        assert!(index.warnings.is_empty());
        for entry in &index.entries {
            source.load_game(&index, entry).unwrap();
        }
    }
    for i in 0..4 {
        for j in i + 1..4 {
            let rows = fs::read_to_string(output.join(format!(
                "pair-{i}-{j}__{}-vs-{}.jsonl",
                display_labels[i], display_labels[j]
            )))
            .unwrap();
            let rows = rows
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(rows[0]["engine_cmd"]["label_black"], labels[i]);
            assert_eq!(rows[0]["engine_cmd"]["label_white"], labels[j]);
            assert_eq!(rows.iter().filter(|row| row["type"] == "result").count(), 2);
        }
    }
}

#[test]
fn existing_run_and_symlink_directories_are_preserved_before_engine_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    for kind in ["populated", "symlink"] {
        let output = dir.path().join(kind);
        let target = dir.path().join(format!("{kind}-target"));
        if kind == "symlink" {
            fs::create_dir(&target).unwrap();
            symlink(&target, &output).unwrap();
        } else {
            fs::create_dir(&output).unwrap();
        }
        fs::write(output.join("meta.json"), b"original bytes").unwrap();
        let launches = dir.path().join(format!("{kind}-launches"));
        let result = run(&mock, &output, &["a", "b"], &launches);
        assert!(!result.status.success());
        assert!(!launches.exists());
        assert_eq!(fs::read(output.join("meta.json")).unwrap(), b"original bytes");
    }
}

#[test]
fn prepared_stderr_directory_is_compatible_and_old_run_cannot_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mock = dir.path().join("engine.sh");
    engine(&mock);
    let output = dir.path().join("prepared");
    fs::create_dir_all(output.join("engine-stderr/base")).unwrap();
    fs::write(output.join("engine-stderr/base/real-bin"), b"wrapper setup").unwrap();
    let launches = dir.path().join("launches");
    assert!(run(&mock, &output, &["a", "b"], &launches).status.success());
    assert_eq!(fs::read(output.join("engine-stderr/base/real-bin")).unwrap(), b"wrapper setup");
    let meta = fs::read(output.join("meta.json")).unwrap();
    let card = fs::read(output.join("pair-0-1__a-vs-b.jsonl")).unwrap();
    let old_launches = fs::read(&launches).unwrap();
    assert!(!run(&mock, &output, &["a", "b"], &launches).status.success());
    assert_eq!(fs::read(output.join("meta.json")).unwrap(), meta);
    assert_eq!(fs::read(output.join("pair-0-1__a-vs-b.jsonl")).unwrap(), card);
    assert_eq!(fs::read(launches).unwrap(), old_launches);
}
