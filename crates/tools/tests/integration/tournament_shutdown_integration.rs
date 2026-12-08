#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn run_case(mode: &str, concurrency: u32) -> (tempfile::TempDir, serde_json::Value, String) {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("engine.sh");
    fs::write(
        &engine,
        r#"#!/bin/sh
printf '%s\n' "$$" >> "$GATE/pids"
while IFS= read -r line; do
  case "$line" in
    usi)
      if [ "$MODE" = "fail" ]; then exit 1; fi
      if [ "$MODE" = "partial-init" ]; then
        if [ -f "$GATE/initialized" ]; then exit 1; fi
        : > "$GATE/initialized"
      fi
      printf 'id name shutdown-mock
usiok
' ;;
    isready) printf 'readyok
' ;;
    go*)
      if [ "$MODE" = "interrupt" ]; then
        if mkdir "$GATE/first" 2>/dev/null; then
          if [ "$CONCURRENCY" = "2" ]; then
            attempts=0
            while [ ! -d "$GATE/second" ] && [ "$attempts" -lt 100 ]; do
              sleep 0.02
              attempts=$((attempts + 1))
            done
          fi
          kill -INT "$PPID"
          sleep 0.2
        else
          mkdir "$GATE/second"
          sleep 0.5
        fi
      fi
      printf 'bestmove resign
' ;;
    quit)
      printf '%s\n' "$$" >> "$GATE/quit-pids"
      if [ "$MODE" = "quit-fail" ]; then exit 7; fi
      if [ "$MODE" = "quit-signal" ]; then kill -TERM "$$"; fi
      if [ "$MODE" = "quit-ignore" ]; then
        while IFS= read -r ignored; do :; done
      fi
      break ;;

  esac
done
"#,
    )
    .unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    let stdout = dir.path().join("stdout");
    let stderr = dir.path().join("stderr");
    let mut child = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_tournament"))
            .args(["--engine"])
            .arg(&engine)
            .args(["--engine-label", "a", "--engine"])
            .arg(&engine)
            .args([
                "--engine-label",
                "b",
                "--games",
                "1",
                "--nodes",
                "1",
                "--concurrency",
            ])
            .arg(concurrency.to_string())
            .arg("--out-dir")
            .arg(dir.path().join("out"))
            .env("MODE", mode)
            .env("GATE", dir.path())
            .env("CONCURRENCY", concurrency.to_string())
            .stdout(Stdio::from(fs::File::create(&stdout).unwrap()))
            .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "shutdown timed out: {}",
            fs::read_to_string(&stderr).unwrap()
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.success(), mode == "complete", "{}", fs::read_to_string(&stderr).unwrap());
    if mode.starts_with("quit-") || mode == "partial-init" {
        assert_eq!(status.code(), Some(1), "{}", fs::read_to_string(&stderr).unwrap());
    }
    #[cfg(target_os = "linux")]
    for pid in fs::read_to_string(dir.path().join("pids")).unwrap().lines() {
        assert!(pid.parse::<u32>().is_ok());
        assert!(!std::path::Path::new("/proc").join(pid).exists(), "mock child {pid} remains");
    }
    let meta =
        serde_json::from_slice(&fs::read(dir.path().join("out/meta.json")).unwrap()).unwrap();
    let output = fs::read_to_string(stdout).unwrap();
    (dir, meta, output)
}

#[test]
fn interrupt_saves_both_inflight_results_and_marks_run_invalid() {
    let (dir, meta, output) = run_case("interrupt", 2);
    let rows = fs::read_to_string(dir.path().join("out/pair-0-1__a-vs-b.jsonl")).unwrap();
    let results = rows
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["type"] == "result")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2, "両 worker の終了を待った結果が保存される");
    assert_eq!(results[0]["pair_index"], results[1]["pair_index"]);
    assert_ne!(results[0]["pair_slot"], results[1]["pair_slot"]);
    assert_eq!(meta["run_status"], "interrupted");
    assert_eq!(meta["invalid"], true);
    assert_eq!(meta["incomplete_pairs"], 0);
    assert_eq!(meta["unreturned_games"], 0);
    assert!(output.contains("Tournament Interrupted"));
    assert!(!output.contains("Tournament Complete"));
}

#[test]
fn interrupt_records_unfinished_pair() {
    let (dir, meta, _) = run_case("interrupt", 1);
    let rows = fs::read_to_string(dir.path().join("out/pair-0-1__a-vs-b.jsonl")).unwrap();
    assert_eq!(
        rows.lines()
            .filter(
                |line| serde_json::from_str::<serde_json::Value>(line).unwrap()["type"] == "result"
            )
            .count(),
        1
    );
    assert_eq!(meta["incomplete_pairs"], 1);
    assert_eq!(meta["invalid"], true);
}

#[test]
fn initialization_failure_exits_without_waiting_for_ticket_and_records_failure() {
    let (_, meta, output) = run_case("fail", 1);
    assert_eq!(meta["run_status"], "worker_failed");
    assert_eq!(meta["invalid"], true);
    assert!(!output.contains("Tournament Complete"));
}

#[test]
fn preflight_failure_exits_before_creating_game_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("engine.sh");
    fs::write(&engine, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    let out_dir = dir.path().join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_tournament"))
        .arg("--engine")
        .arg(&engine)
        .args(["--engine-label", "a", "--engine"])
        .arg(&engine)
        .args(["--engine-label", "b", "--engine"])
        .arg(&engine)
        .args(["--engine-label", "c", "--nodes", "1", "--out-dir"])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("engine preflight failed for a"));
    assert!(!out_dir.join("meta.json").exists());
    assert!(!out_dir.join("pair-0-1__a-vs-b.jsonl").exists());
}

#[test]
fn normal_completion_remains_valid() {
    let (_, meta, output) = run_case("complete", 1);
    assert_eq!(meta["run_status"], "completed");
    assert_eq!(meta["invalid"], false);
    assert_eq!(meta["incomplete_pairs"], 0);
    assert_eq!(meta["unreturned_games"], 0);
    assert!(output.contains("Tournament Complete"));
}

#[test]
fn recovered_complete_pair_is_rejected_by_analyzer_after_interruption() {
    let (dir, meta, _) = run_case("interrupt", 2);
    assert_eq!(meta["incomplete_pairs"], 0);
    assert_eq!(meta["unreturned_games"], 0);
    for partial in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
        command.arg(dir.path().join("out/pair-0-1__a-vs-b.jsonl")).args([
            "--json",
            "--sprt",
            "--sprt-base-label",
            "a",
            "--sprt-test-label",
            "b",
            "--sprt-nelo0",
            "0",
            "--sprt-nelo1",
            "10",
            "--sprt-alpha",
            "0.05",
            "--sprt-beta",
            "0.05",
        ]);
        if partial {
            command.arg("--allow-partial");
        }
        let output = command.output().unwrap();
        let analysis: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(output.status.success(), partial);
        assert_eq!(analysis["sprt"]["pairs"], 1);
        assert_eq!(analysis["extra"]["invalid"], true);
        assert_eq!(analysis["sprt"]["decision"], "invalid");
    }
}

#[test]
fn sprt_stop_closes_started_pairs_and_records_stop_decision() {
    let dir = tempfile::tempdir().unwrap();
    let write_engine = |name: &str, bestmove: &str| {
        let path = dir.path().join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    \
                 usi) printf 'id name {name}\\nusiok\\n' ;;\n    \
                 isready) printf 'readyok\\n' ;;\n    \
                 go*) printf 'bestmove {bestmove}\\n' ;;\n    \
                 quit) break ;;\n  esac\ndone\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    // winner は先手番で 1 手指し、loser は手番が来たら投了するので winner が全勝する。
    let winner = write_engine("winner.sh", "7g7f");
    let loser = write_engine("loser.sh", "resign");
    let out = dir.path().join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_tournament"))
        .arg("--engine")
        .arg(&winner)
        .args(["--engine-label", "test", "--engine"])
        .arg(&loser)
        .args([
            "--engine-label",
            "base",
            "--games",
            "500",
            "--nodes",
            "1",
            "--concurrency",
            "3",
            "--sprt",
            "--sprt-test-label",
            "test",
            "--sprt-base-label",
            "base",
        ])
        .arg("--out-dir")
        .arg(&out)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["run_status"], "completed");
    assert_eq!(meta["invalid"], false);
    assert_eq!(meta["incomplete_pairs"], 0);
    assert_eq!(meta["sprt_stopped_at"]["decision"], "accept_h1");
    let stopped_pairs = meta["sprt_stopped_at"]["pairs"].as_u64().unwrap();
    assert!(stopped_pairs < 500, "SPRT は target より前に止まるはず");

    let jsonl = fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && path
                    .file_name()
                    .is_some_and(|name| name != tools::selfplay::ENGINE_INIT_FILE_NAME)
        })
        .unwrap();
    let analysis = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg(&jsonl)
        .args(["--json", "--sprt"])
        .output()
        .unwrap();
    assert!(analysis.status.success(), "{}", String::from_utf8_lossy(&analysis.stderr));
    let analysis: serde_json::Value = serde_json::from_slice(&analysis.stdout).unwrap();
    assert_eq!(analysis["extra"]["invalid"], false);
    assert_eq!(analysis["sprt"]["stopped_at"]["decision"], "accept_h1");
    assert_eq!(analysis["sprt"]["stopped_at"]["pairs"], stopped_pairs);
    assert!(analysis["sprt"]["pairs"].as_u64().unwrap() >= stopped_pairs);
}

#[test]
fn abnormal_exit_after_resign_invalidates_run_and_reaps_all_children() {
    for mode in ["quit-fail", "quit-signal", "quit-ignore"] {
        let (dir, meta, output) = run_case(mode, 2);
        assert_eq!(meta["run_status"], "worker_failed");
        assert_eq!(meta["invalid"], true);
        assert!(!output.contains("Tournament Complete"));
        let pids = fs::read_to_string(dir.path().join("pids")).unwrap();
        let quit_pids = fs::read_to_string(dir.path().join("quit-pids")).unwrap();
        let mut started = pids.lines().collect::<Vec<_>>();
        let mut quit = quit_pids.lines().collect::<Vec<_>>();
        started.sort_unstable();
        quit.sort_unstable();
        assert_eq!(started.len(), 4);
        assert_eq!(quit, started);
        let rows = fs::read_to_string(dir.path().join("out/pair-0-1__a-vs-b.jsonl")).unwrap();
        let results = rows
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["type"] == "result")
            .collect::<Vec<_>>();
        assert!(!results.is_empty());
        assert!(results.iter().all(|row| row["reason"] == "resign"));
    }
}

#[test]
fn partial_initialization_failure_closes_previously_initialized_child() {
    let (dir, meta, _) = run_case("partial-init", 1);
    assert_eq!(meta["run_status"], "worker_failed");
    assert_eq!(meta["invalid"], true);
    let pids = fs::read_to_string(dir.path().join("pids")).unwrap();
    let quit = fs::read_to_string(dir.path().join("quit-pids")).unwrap();
    assert_eq!(pids.lines().count(), 2);
    assert_eq!(quit.lines().collect::<Vec<_>>(), vec![pids.lines().next().unwrap()]);
    let error = fs::read_to_string(dir.path().join("stderr")).unwrap();
    assert!(error.contains("failed to spawn engine 1"));
    assert!(!error.contains("worker: engine shutdown error:"));
}
