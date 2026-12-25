//! golden 生成（基準 SHA 8a740655、mock は本 worktree でビルド）:
//! ```text
//! cargo build -p tools --bin spsa_test_engine
//! BASELINE=/path/to/baseline/spsa.exe
//! MOCK="$PWD/target/debug/spsa_test_engine.exe" # Linux は .exe を外す
//! GOLDEN=crates/tools/tests/golden/spsa
//! OUT="target/spsa-golden-$(date +%s)"
//! for mode in cyclic random; do
//!   random=false; [ "$mode" = random ] && random=true
//!   for concurrency in 1 3; do
//!     run="$OUT/$mode-$concurrency"
//!     SPSA_TEST_ENGINE_MODE=value_driven "$BASELINE" \
//!       --run-dir "$run" --engine-path "$MOCK" \
//!       --init-from "$GOLDEN/canonical.params" --startpos-file "$GOLDEN/startpos.txt" \
//!       --total-pairs 4 --batch-pairs 2 --concurrency "$concurrency" \
//!       --seed 1 --nodes 1000 --threads 1 --hash-mb 16 --random-startpos "$random" || exit 1
//!     mkdir -p "$GOLDEN/$mode-$concurrency"
//!     cp "$run/values.csv" "$run/stats.csv" "$GOLDEN/$mode-$concurrency/"
//!     {
//!       printf '%s\n' '# spsa-format: c-end-r-end-v1'
//!       cat "$run/state.params"
//!     } > "$GOLDEN/$mode-$concurrency/state.params"
//!   done
//! done
//! cargo test -p tools --test integration spsa_run_dir_integration::value_driven_matches_fixed_sha_golden
//! ```
//! 詳細・互換性範囲は docs/spsa_runbook.md の §14 を参照。

use std::path::Path;
use std::process::Command;

const SPSA_BIN: &str = env!("CARGO_BIN_EXE_spsa");
const FAKE_ENGINE_BIN: &str = env!("CARGO_BIN_EXE_spsa_test_engine");

/// 最小限の canonical params (整数 1 個 + 浮動 1 個) を tempfile に書く。
fn write_canonical(path: &Path) {
    let body = "\
# spsa-format: c-end-r-end-v1
SPSA_TEST_INT,int,5,0,10,1,0.001 //test integer param
SPSA_TEST_FLOAT,float,1.5,0.0,3.0,0.5,0.001 //test float param
";
    std::fs::write(path, body).unwrap();
}

/// 1 行だけの startpos sfen。
fn write_startpos_file(path: &Path) {
    std::fs::write(path, "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1\n")
        .unwrap();
}

fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path).unwrap_or_default().lines().count()
}

/// SPSA を起動するヘルパ。`total_pairs` は常に `--total-pairs` として渡し、
/// 追加の CLI 引数は `extra` で付与する。
fn run_spsa_args_with_total_pairs(
    run_dir: &Path,
    canonical: &Path,
    startpos: &Path,
    total_pairs: u32,
    extra: &[&str],
) -> std::process::Output {
    let mut args: Vec<String> = vec![
        "--run-dir".into(),
        run_dir.display().to_string(),
        "--engine-path".into(),
        FAKE_ENGINE_BIN.into(),
        "--init-from".into(),
        canonical.display().to_string(),
        "--total-pairs".into(),
        total_pairs.to_string(),
        "--batch-pairs".into(),
        "1".into(),
        "--concurrency".into(),
        "1".into(),
        "--seed".into(),
        "1".into(),
        "--byoyomi".into(),
        "50".into(),
        "--threads".into(),
        "1".into(),
        "--hash-mb".into(),
        "16".into(),
        "--startpos-file".into(),
        startpos.display().to_string(),
    ];
    for s in extra {
        args.push((*s).to_string());
    }
    Command::new(SPSA_BIN)
        .args(&args)
        .output()
        .expect("failed to spawn spsa binary")
}

/// `total_pairs=1` の薄いラッパ (大半のテストはこれで足りる)。
fn run_spsa_args(
    run_dir: &Path,
    canonical: &Path,
    startpos: &Path,
    extra: &[&str],
) -> std::process::Output {
    run_spsa_args_with_total_pairs(run_dir, canonical, startpos, 1, extra)
}

#[test]
fn bail_on_existing_state_without_flags() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().join("canonical.params");
    let startpos = dir.path().join("startpos.txt");
    let run_dir = dir.path().join("run");
    write_canonical(&canonical);
    write_startpos_file(&startpos);

    // 1 回目: fresh start で state.params を作る
    let out1 = run_spsa_args(&run_dir, &canonical, &startpos, &[]);
    assert!(out1.status.success());

    // 2 回目: --init-from を渡しているが --resume も --force-init もなし → bail
    let out2 = run_spsa_args(&run_dir, &canonical, &startpos, &[]);
    assert!(!out2.status.success(), "should bail when state exists but no flag");
    let stderr = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr.contains("--resume") && stderr.contains("--force-init"),
        "stderr should suggest --resume / --force-init: {stderr}"
    );
}

/// v3 形式の meta.json を v4 で resume できる (silent migration) ことを確認。
#[test]
fn v3_meta_silent_migrates_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().join("canonical.params");
    let startpos = dir.path().join("startpos.txt");
    let run_dir = dir.path().join("run");
    write_canonical(&canonical);
    write_startpos_file(&startpos);
    std::fs::create_dir_all(&run_dir).unwrap();

    // v4 で 1 batch 完走させて、meta を v3 形式に書き換える。
    let out1 = run_spsa_args(&run_dir, &canonical, &startpos, &[]);
    assert!(out1.status.success());

    // meta.json を読んで format_version=4 → 3 に書き換え + v4 専用フィールド削除。
    let meta_path = run_dir.join("meta.json");
    let mut v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    let m = v.as_object_mut().unwrap();
    m.insert("format_version".into(), serde_json::json!(3));
    m.remove("total_pairs");
    m.remove("batch_pairs");
    m.remove("completed_pairs");
    std::fs::write(&meta_path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();

    // resume を実行。silent migrate されて成功するはず (warning は stderr に出る)。
    let out2 = run_spsa_args_with_total_pairs(
        &run_dir,
        &canonical,
        &startpos,
        2,
        &["--resume", "--force-schedule"],
    );
    assert!(
        out2.status.success(),
        "v3 → v4 silent migration が失敗: stderr={}",
        String::from_utf8_lossy(&out2.stderr),
    );
    let stderr = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr.contains("silent migrate"),
        "silent migration の warning が出ているはず: {stderr}"
    );

    // resume 後の meta は v4 形式
    let v_after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    assert_eq!(v_after["format_version"], 4);
    assert_eq!(v_after["total_pairs"], 2);
    assert_eq!(v_after["batch_pairs"], 1);
}

#[test]
fn resume_rejects_changed_batch_pairs_or_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().join("canonical.params");
    let startpos = dir.path().join("startpos.txt");
    let run_dir = dir.path().join("run");
    write_canonical(&canonical);
    write_startpos_file(&startpos);
    assert!(run_spsa_args(&run_dir, &canonical, &startpos, &[]).status.success());

    let meta_path = run_dir.join("meta.json");
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    let mut batch_pairs = meta.clone();
    batch_pairs["batch_pairs"] = serde_json::json!(4);
    let mut schedule = meta;
    schedule["schedule"]["alpha"] = serde_json::json!(0.7);
    for (changed, message) in [
        (batch_pairs, "total_pairs/batch_pairs が meta と異なります"),
        (schedule, "schedule mismatch"),
    ] {
        std::fs::write(&meta_path, changed.to_string()).unwrap();
        let output = run_spsa_args(&run_dir, &canonical, &startpos, &["--resume"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(stderr.contains(message), "{stderr}");
    }
}

/// 子の出力はファイルへ流し、親は独立した期限で監視する。
pub(super) struct PoolTest {
    dir: tempfile::TempDir,
}

impl PoolTest {
    pub(super) fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    pub(super) fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }
    pub(super) fn run(
        &self,
        mode: &str,
        total: u32,
        batch: u32,
        concurrency: usize,
        extra: &[&str],
        env: &[(&str, &Path)],
    ) -> std::process::Output {
        let batch = batch.to_string();
        let mut args = vec!["--batch-pairs", &batch];
        args.extend_from_slice(extra);
        self.run_with(mode, total, concurrency, &args, env)
    }
    /// `--batch-pairs` を付けずに起動する (`--dispatch async` 用)。
    pub(super) fn run_with(
        &self,
        mode: &str,
        total: u32,
        concurrency: usize,
        extra: &[&str],
        env: &[(&str, &Path)],
    ) -> std::process::Output {
        self.run_with_limit(mode, total, concurrency, &["--nodes", "1000"], extra, env)
    }
    /// 探索の制限 (`--nodes` や `--btime`) を指定して起動する。
    pub(super) fn run_with_limit(
        &self,
        mode: &str,
        total: u32,
        concurrency: usize,
        limit: &[&str],
        extra: &[&str],
        env: &[(&str, &Path)],
    ) -> std::process::Output {
        use std::process::Stdio;
        use std::time::{Duration, Instant};
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/spsa");
        let stdout = std::fs::File::create(self.path("stdout")).unwrap();
        let stderr = std::fs::File::create(self.path("stderr")).unwrap();
        let mut command = Command::new(SPSA_BIN);
        command
            .args(["--run-dir"])
            .arg(self.path("run"))
            .arg("--engine-path")
            .arg(FAKE_ENGINE_BIN)
            .arg("--init-from")
            .arg(if self.path("canonical.params").exists() {
                self.path("canonical.params")
            } else {
                fixtures.join("canonical.params")
            })
            .arg("--startpos-file")
            .arg(fixtures.join("startpos.txt"))
            .args([
                "--total-pairs",
                &total.to_string(),
                "--concurrency",
                &concurrency.to_string(),
                "--seed",
                "1",
                "--threads",
                "1",
                "--hash-mb",
                "16",
            ])
            .args(limit)
            .args(extra)
            .env("SPSA_TEST_ENGINE_MODE", mode)
            .env("SPSA_TEST_ENGINE_SPAWN_LOG", self.path("spawns"))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = TestChild {
            child: command.spawn().unwrap(),
            spawn_log: self.path("spawns"),
            mocks: Vec::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(45);
        let status = loop {
            child.record_mocks();
            if let Some(status) = child.child.try_wait().unwrap() {
                // 最後の poll 後に spawn log へ現れた個体も記録する。
                child.record_mocks();
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "spsa parent deadline exceeded: {}",
                std::fs::read_to_string(self.path("stderr")).unwrap()
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        // 障害注入の exit (86) は engine を回収しないので、stdin の EOF で engine が終わるのを待つ。
        // 通常の終了では spsa が回収し終えているはずなので待たない。
        let wait_for_eof = status.code() == Some(86);
        let survivor = loop {
            let system = child.current_processes();
            let survivor = child
                .mocks
                .iter()
                .find(|mock| system.process(mock.pid).is_some_and(|process| mock.matches(process)))
                .map(|mock| mock.pid);
            if survivor.is_none() || !wait_for_eof || Instant::now() >= deadline {
                break survivor;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(survivor.is_none(), "engine survived parent exit: {survivor:?}");
        std::process::Output {
            status,
            stdout: std::fs::read(self.path("stdout")).unwrap(),
            stderr: std::fs::read(self.path("stderr")).unwrap(),
        }
    }
    pub(super) fn bytes(&self, file: &str) -> Vec<u8> {
        std::fs::read(self.path("run").join(file)).unwrap()
    }
    pub(super) fn meta(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes("meta.json")).unwrap()
    }
}

struct TestChild {
    child: std::process::Child,
    spawn_log: std::path::PathBuf,
    mocks: Vec<MockIdentity>,
}

struct MockIdentity {
    pid: sysinfo::Pid,
    start_time: u64,
    exe_name: std::ffi::OsString,
}

impl MockIdentity {
    fn matches(&self, process: &sysinfo::Process) -> bool {
        process.pid() == self.pid
            && process.start_time() == self.start_time
            && process.exe().and_then(Path::file_name) == Some(self.exe_name.as_os_str())
    }
}

impl TestChild {
    fn current_processes(&self) -> sysinfo::System {
        let pids: Vec<_> = self.mocks.iter().map(|mock| mock.pid).collect();
        let mut system = sysinfo::System::new();
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pids), true);
        system
    }

    fn record_mocks(&mut self) {
        // この run 専用の spawn log が所有関係の根拠。PPID は再親付けで変わるため使わない。
        // 親の待機中から個体情報を保持し、PID 再利用時に別個体を回収しない。
        let pids: Vec<_> = std::fs::read_to_string(&self.spawn_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse::<usize>().ok().map(sysinfo::Pid::from))
            .filter(|pid| !self.mocks.iter().any(|mock| mock.pid == *pid))
            .collect();
        if pids.is_empty() {
            return;
        }
        let mut system = sysinfo::System::new();
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pids), true);
        for pid in pids {
            if let Some(process) = system.process(pid)
                && let Some(exe) = process.exe().filter(|exe| is_mock_engine(exe))
                && let Some(exe_name) = exe.file_name()
            {
                self.mocks.push(MockIdentity {
                    pid,
                    start_time: process.start_time(),
                    exe_name: exe_name.to_owned(),
                });
            }
        }
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        self.record_mocks();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.record_mocks();
        // engine は Unix では別 process group。親だけでなく記録した子も回収する。
        let system = self.current_processes();
        for mock in &self.mocks {
            if let Some(process) = system.process(mock.pid)
                && mock.matches(process)
            {
                process.kill();
            }
        }
    }
}

pub(super) fn assert_success(output: &std::process::Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

fn is_mock_engine(path: &Path) -> bool {
    path.file_name().zip(Path::new(FAKE_ENGINE_BIN).file_name()).is_some_and(
        |(actual, expected)| {
            actual.to_string_lossy().eq_ignore_ascii_case(&expected.to_string_lossy())
        },
    )
}

#[test]
fn fatal_error_cancels_before_engine_drop_and_next_go() {
    let test = PoolTest::new();
    let output = test.run(
        "cancel_script",
        2,
        2,
        2,
        &["--engine-retries", "0", "--nodes-timeout-ms", "20000"],
        &[
            ("SPSA_TEST_ENGINE_SCRIPT_GATE", &test.path("gate")),
            ("SPSA_TEST_ENGINE_PROTOCOL_LOG", &test.path("protocol")),
        ],
    );
    assert!(!output.status.success());
    assert!(test.path("gate.waiting").exists());
    assert!(test.path("gate.quit").exists());
    let log = std::fs::read_to_string(test.path("protocol")).unwrap();
    assert_eq!(log.lines().filter(|line| line.contains(" go ")).count(), 2, "{log}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("batch=1 game_id="), "{stderr}");
    let final_error = stderr.rsplit_once("Error:").expect("final error missing").1;
    assert!(final_error.contains("engine exited unexpectedly"), "{stderr}");
    assert!(!final_error.contains("worker cancelled"), "{stderr}");
    assert_eq!(test.meta()["completed_pairs"], 0);
}

#[test]
fn active_parameters_are_resent_in_protocol_order_each_game() {
    let test = PoolTest::new();
    assert_success(&test.run(
        "value_driven",
        4,
        2,
        1,
        &[],
        &[("SPSA_TEST_ENGINE_PROTOCOL_LOG", &test.path("protocol"))],
    ));
    let log = std::fs::read_to_string(test.path("protocol")).unwrap();
    let mut engines = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for line in log.lines() {
        let (pid, command) = line.split_once(' ').unwrap();
        engines.entry(pid).or_default().push(command);
    }
    assert_eq!(engines.len(), 2);
    // seed=1 の batch 1 では INT の flip が +1 なので、初回 INT が大きい個体が plus。
    let plus_pid = *engines
        .iter()
        .max_by_key(|(_, commands)| {
            commands
                .iter()
                .find_map(|command| {
                    command
                        .strip_prefix("setoption name SPSA_TEST_INT value ")
                        .map(|value| value.parse::<i64>().unwrap())
                })
                .unwrap()
        })
        .unwrap()
        .0;
    let minus_pid = *engines.keys().find(|pid| **pid != plus_pid).unwrap();
    // 個体別の初期化を除外した共有ログを、その到着順のまま比較する。
    let mut initialized = std::collections::BTreeSet::new();
    let mut preparation = Vec::new();
    for line in log.lines() {
        let (pid, command) = line.split_once(' ').unwrap();
        if !initialized.contains(pid) {
            if command == "usinewgame" {
                initialized.insert(pid);
            }
            continue;
        }
        let kind = if command.starts_with("setoption name SPSA_TEST_INT ") {
            "int"
        } else if command.starts_with("setoption name SPSA_TEST_FLOAT ") {
            "float"
        } else if matches!(command, "isready" | "usinewgame") {
            command
        } else {
            continue;
        };
        preparation.push((pid, kind));
    }
    let expected = [
        (plus_pid, "int"),
        (plus_pid, "float"),
        (plus_pid, "isready"),
        (minus_pid, "int"),
        (minus_pid, "float"),
        (minus_pid, "isready"),
        (plus_pid, "usinewgame"),
        (plus_pid, "isready"),
        (minus_pid, "usinewgame"),
        (minus_pid, "isready"),
    ];
    assert_eq!(preparation.len(), 8 * expected.len());
    for (game, commands) in preparation.chunks_exact(expected.len()).enumerate() {
        assert_eq!(commands, expected, "game={game}\n{log}");
    }
    let mut vectors = Vec::new();
    for commands in engines.values() {
        let mut games = Vec::new();
        // initialize が送る最初の usinewgame は game task の準備と別。
        let initial = commands.iter().position(|command| *command == "usinewgame").unwrap();
        assert_eq!(commands[initial - 1], "isready");
        for (index, command) in commands.iter().enumerate().skip(initial + 1) {
            if *command != "usinewgame" {
                continue;
            }
            assert_eq!(commands[index - 1], "isready");
            assert_eq!(commands[index + 1], "isready");
            let int = commands[index - 3]
                .strip_prefix("setoption name SPSA_TEST_INT value ")
                .unwrap()
                .parse::<i64>()
                .unwrap();
            let float = commands[index - 2]
                .strip_prefix("setoption name SPSA_TEST_FLOAT value ")
                .unwrap()
                .parse::<f64>()
                .unwrap();
            games.push((int, float));
        }
        assert_eq!(games.len(), 8);
        for batch in games.as_chunks::<4>().0 {
            assert!(batch.iter().all(|v| *v == batch[0]));
        }
        vectors.push(games);
    }
    // seed=1 の batch 1: θ=(5,1.5)、摂動=(+c,+c/2)。差分値の送信を検出する。
    vectors.sort_by_key(|games| games[0].0);
    assert_eq!(vectors[0][0].0, 4);
    assert_eq!(vectors[1][0].0, 6);
    assert_eq!(vectors[0][4].0, 4);
    assert_eq!(vectors[1][4].0, 6);
    let first_shift = 0.5 * 4_f64.powf(0.101);
    let second_shift = first_shift / 3_f64.powf(0.101);
    for (side, sign) in [(0, -1.0), (1, 1.0)] {
        assert!((vectors[side][0].1 - (1.5 + sign * first_shift)).abs() < 1e-6);
        assert!((vectors[side][4].1 - (1.503464 - sign * second_shift)).abs() < 1e-6);
    }
    assert!((vectors[0][0].1 + vectors[1][0].1 - 3.0).abs() < 1e-6);
    // batch 2 では更新済み θ と逆符号の FLOAT 摂動が両側へ反映される。
    assert!(vectors[0][0].1 < 1.5 && vectors[1][0].1 > 1.5);
    assert!(vectors[0][4].1 > 1.503464 && vectors[1][4].1 < 1.503464);
    assert!((vectors[0][4].1 + vectors[1][4].1 - 2.0 * 1.503464).abs() < 2e-6);
}

#[test]
fn regex_excluded_baseline_is_applied_to_both_engines_without_updates() {
    let test = PoolTest::new();
    std::fs::write(
        test.path("canonical.params"),
        concat!(
            "# spsa-format: c-end-r-end-v1\n",
            "FIXED_INT,int,20.4,0,100,1,0.1
",
            "FIXED_FLOAT,float,1.7,0,10,1,0.1
",
            "UNUSED,int,3,0,10,1,0.1 [[NOT USED]]
",
            "SPSA_TEST_INT,int,5,0,10,2,0.1
",
        ),
    )
    .unwrap();
    let protocol = test.path("protocol");
    assert_success(&test.run(
        "value_driven",
        3,
        1,
        1,
        &["--active-only-regex", "^SPSA_TEST_INT$"],
        &[("SPSA_TEST_ENGINE_PROTOCOL_LOG", &protocol)],
    ));
    let log = std::fs::read_to_string(protocol).unwrap();
    let mut engines = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for line in log.lines() {
        let (pid, command) = line.split_once(' ').unwrap();
        engines.entry(pid).or_default().push(command);
    }
    assert_eq!(engines.len(), 2);
    for commands in engines.values() {
        let mut fixed_int = None;
        let mut fixed_float = None;
        let mut active = Vec::new();
        let mut goes = 0;
        for command in commands {
            if let Some(value) = command.strip_prefix("setoption name FIXED_INT value ") {
                fixed_int = Some(value);
            }
            if let Some(value) = command.strip_prefix("setoption name FIXED_FLOAT value ") {
                fixed_float = Some(value);
            }
            if let Some(value) = command.strip_prefix("setoption name SPSA_TEST_INT value ") {
                active.push(value);
            }
            assert!(!command.starts_with("setoption name UNUSED "));
            if command.starts_with("go ") {
                assert_eq!(fixed_int, Some("20"));
                assert_eq!(fixed_float, Some("1.700000"));
                assert!(!active.is_empty());
                goes += 1;
            }
        }
        assert!(goes >= 3);
    }
    let state = String::from_utf8(test.bytes("state.params")).unwrap();
    assert!(state.contains("FIXED_INT,int,20.400000,"));
    assert!(state.contains("FIXED_FLOAT,float,1.700000,"));
    assert!(state.contains("UNUSED,int,3.000000,"));
    assert!(!state.contains("SPSA_TEST_INT,int,5.000000,"), "{state}");
}

#[test]
fn value_driven_matches_fixed_sha_golden() {
    for (mode, random) in [("cyclic", "false"), ("random", "true")] {
        for concurrency in [1, 3] {
            let test = PoolTest::new();
            assert_success(&test.run(
                "value_driven",
                4,
                2,
                concurrency,
                &["--random-startpos", random],
                &[],
            ));
            let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/golden/spsa/{mode}-{concurrency}"));
            for file in ["values.csv", "stats.csv", "state.params"] {
                assert_eq!(
                    test.bytes(file),
                    std::fs::read(golden.join(file)).unwrap(),
                    "{mode} concurrency={concurrency} {file}"
                );
            }
        }
    }
}

#[test]
fn failed_once_retries_same_game_and_completes() {
    let test = PoolTest::new();
    let output = test.run(
        "value_driven",
        4,
        2,
        1,
        &["--engine-retries", "1", "--random-startpos", "false"],
        &[("SPSA_TEST_ENGINE_FAIL_ONCE_MARKER", &test.path("failed"))],
    );
    assert_success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter(|line| line.starts_with("retry "))
            .count(),
        1
    );
    assert_eq!(test.meta()["completed_pairs"], 4);
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/spsa/cyclic-1");
    for file in ["values.csv", "stats.csv", "state.params"] {
        assert_eq!(test.bytes(file), std::fs::read(golden.join(file)).unwrap());
    }
}

#[test]
fn second_batch_failure_resumes_without_duplicate_rows() {
    let reference = PoolTest::new();
    assert_success(&reference.run(
        "value_driven",
        4,
        1,
        1,
        &[
            "--early-stop-avg-abs-update-threshold",
            "100",
            "--early-stop-result-variance-threshold",
            "100",
            "--early-stop-patience",
            "1",
        ],
        &[],
    ));
    let test = PoolTest::new();
    // 各 engine の 2 回目の go は batch 2。sleep ではなくプロトコルの進行で注入する。
    let output = test.run(
        "value_driven",
        4,
        1,
        1,
        &["--engine-retries", "0"],
        &[
            ("SPSA_TEST_ENGINE_FAIL_ONCE_MARKER", &test.path("failed")),
            ("SPSA_TEST_ENGINE_FAIL_AFTER_GO", Path::new("1")),
        ],
    );
    assert!(!output.status.success());
    assert_eq!(test.meta()["completed_pairs"], 1);
    assert_eq!(test.meta()["current_params_sha256"], reference.meta()["current_params_sha256"]);
    for file in ["state.params", "values.csv", "stats.csv"] {
        assert_eq!(test.bytes(file), reference.bytes(file));
    }
    assert!(!test.path("run/final.params").exists());
    assert_success(&test.run("value_driven", 4, 1, 1, &["--resume"], &[]));
    assert_eq!(test.meta()["completed_pairs"], 4);
    assert_eq!(test.meta()["completed_iterations"], 4);
    assert_eq!(count_lines(&test.path("run/values.csv")), 6);
    assert_eq!(count_lines(&test.path("run/stats.csv")), 5);
}

#[test]
fn watchdog_rejects_silence_and_info_flood() {
    for mode in ["hang_on_go", "info_flood"] {
        let test = PoolTest::new();
        let output = test.run(
            mode,
            1,
            1,
            1,
            &[
                "--nodes-timeout-ms",
                "100",
                "--timeout-margin-ms",
                "100",
                "--engine-retries",
                "1",
            ],
            &[],
        );
        assert!(!output.status.success(), "{mode}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let retries: Vec<_> = stderr.lines().filter(|line| line.starts_with("retry ")).collect();
        assert_eq!(retries.len(), 1, "{stderr}");
        assert!(retries[0].contains("watchdog"), "{stderr}");
        assert_eq!(test.meta()["completed_pairs"], 0);
        assert_eq!(count_lines(&test.path("run/stats.csv")), 1);
    }
}

#[test]
fn ignored_quit_is_killed_before_parent_returns() {
    let test = PoolTest::new();
    assert_success(&test.run("ignore_quit", 1, 1, 2, &[], &[]));
    assert_eq!(test.meta()["completed_pairs"], 1);
    assert!(!test.path("run/.lock").exists());
}
