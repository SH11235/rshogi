use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};
use tools::book_db::{child_position_after_move, strip_ply};

const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wait_for(mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(35), "serve の状態遷移が期限を超えました");
        std::thread::sleep(Duration::from_millis(30));
    }
}
fn progress(state: &Path) -> Value {
    std::fs::read_to_string(state.join("progress.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}
fn journal_rows(state: &Path) -> Vec<Value> {
    std::fs::read_to_string(state.join("journal.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
fn mock_engine() -> &'static Path {
    static MOCK: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    MOCK.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let result = Command::new("rustc")
            .arg("--edition=2024")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/book_tree_engine.rs"))
            .arg("-o")
            .arg(dir.path().join(format!("engine{}", std::env::consts::EXE_SUFFIX)))
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        dir
    })
    .path()
}
fn engine_path() -> std::path::PathBuf {
    mock_engine().join(format!("engine{}", std::env::consts::EXE_SUFFIX))
}
fn prepare_config(config: &Path) -> std::path::PathBuf {
    let data: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    let mut text = String::new();
    for (name, value) in data.as_object().unwrap() {
        if name == "positions" {
            for (key, rows) in value.as_object().unwrap() {
                let rows: Vec<_> = rows
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| format!("{} {} {}", r["move"].as_str().unwrap(), r["cp"], r["depth"]))
                    .collect();
                text.push_str(&format!("{key}\t{}\n", rows.join("|")));
            }
        } else {
            text.push_str(&format!(
                "{name}\t{}\n",
                value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())
            ));
        }
    }
    let path = config.with_extension("tsv");
    std::fs::write(&path, text).unwrap();
    path
}
fn start(state: &Path, config: &Path) -> Server {
    Server(serve_command(state, config, 3).spawn().unwrap())
}
fn serve_command(state: &Path, config: &Path, multipv: usize) -> Command {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("server.log"))
        .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_book_mine"));
    command
        .args(["tree", "serve", "--state"])
        .arg(state)
        .arg("--engine")
        .arg(engine_path())
        .arg("--engine-option")
        .arg(format!("FixtureFile={}", prepare_config(config).display()))
        .arg("--engine-option")
        .arg(format!("EvalFile={}", config.display()))
        .arg("--multipv")
        .arg(multipv.to_string())
        .args([
            "--nodes",
            "100",
            "--hash",
            "16",
            "--workers",
            "4",
            "--stall-secs",
            "1",
            "--max-restarts",
            "3",
        ])
        .arg("--out-root")
        .arg(state.parent().unwrap())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    command
}
fn edit_config(config: &Path, change: impl FnOnce(&mut Value)) {
    let mut data: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    change(&mut data);
    std::fs::write(config, serde_json::to_vec(&data).unwrap()).unwrap();
}
fn fixture(state: &Path) -> PathBuf {
    let mut positions = BTreeMap::new();
    let root_moves = ["5i4i", "5i6i", "5i5h"];
    positions.insert(
        ROOT.to_string(),
        json!(
            root_moves
                .iter()
                .map(|m| json!({"move":m,"cp":10,"depth":8}))
                .collect::<Vec<_>>()
        ),
    );
    for mv in root_moves {
        let sfen = child_position_after_move(&format!("{ROOT} 1"), mv).unwrap().to_sfen();
        positions.insert(strip_ply(&sfen).to_owned(),json!([{"move":"5a4a","cp":500,"depth":8},{"move":"5a6a","cp":450,"depth":8},{"move":"5a5b","cp":400,"depth":8}]));
    }
    let config = state.join("engine.json");
    std::fs::write(
        &config,
        serde_json::to_vec(
            &json!({"positions":positions,"delay":0.05,"log":state.join("protocol.jsonl")}),
        )
        .unwrap(),
    )
    .unwrap();
    config
}
fn out(state: &Path, name: &str, own: &str) -> PathBuf {
    state.parent().unwrap().join(name).join(own).join("g1")
}
fn try_enqueue(state: &Path, lines: &[Value]) -> Output {
    let file = state.parent().unwrap().join("lines.jsonl");
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&file, text).unwrap();
    Command::new(env!("CARGO_BIN_EXE_book_mine"))
        .args(["tree", "enqueue", "--state"])
        .arg(state)
        .arg("--from")
        .arg(file)
        .output()
        .unwrap()
}
fn enqueue(state: &Path, line: Value) -> String {
    let result = try_enqueue(state, &[line]);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}
fn tree_line(name: &str) -> Value {
    json!({"id":name,"root":format!("sfen {ROOT} 1"),"own":"b","depth":1,"game":[["5i4i"]],
        "opts":{"opp_n":2,"stop":300,"rounds":0,"extra":["5i5h"]}})
}
fn add_tree(state: &Path, name: &str) -> String {
    enqueue(state, tree_line(name))
}
fn targets_status(state: &Path) -> Value {
    std::fs::read_to_string(state.join("targets.status.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}
/// 起動の途中の serve は動いていないと見なされて失敗するので、状態が書かれてから呼ぶ。
fn wait_cmd(state: &Path, receipt: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_book_mine"))
        .args(["tree", "wait", "--state"])
        .arg(state)
        .arg("--receipt")
        .arg(receipt)
        .output()
        .unwrap()
}
/// 起動に失敗するはずの serve を、常駐してしまっても待ち続けないよう期限付きで待つ。
fn exits_with_failure(mut command: Command) -> bool {
    let mut child = Server(command.spawn().unwrap());
    wait_for(|| child.0.try_wait().unwrap().is_some());
    !child.0.wait().unwrap().success()
}
fn protocol(state: &Path) -> Vec<(u32, String)> {
    std::fs::read_to_string(state.join("protocol.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
fn searches(state: &Path) -> usize {
    std::fs::read_to_string(state.join("protocol.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("go nodes"))
        .count()
}
fn status(path: &Path) -> String {
    std::fs::read_to_string(path.join("STATUS")).unwrap_or_default()
}
/// 止めた後に同じ state で起動し直せるよう、停止の合図は消しておく。
fn stop(state: &Path, server: &mut Server) {
    std::fs::write(state.join("stop"), "").unwrap();
    wait_for(|| server.0.try_wait().unwrap().is_some());
    assert!(server.0.wait().unwrap().success());
    std::fs::remove_file(state.join("stop")).unwrap();
}
fn alerts(state: &Path) -> String {
    std::fs::read_to_string(state.join("ALERT")).unwrap_or_default()
}

#[test]
fn killed_serve_resumes_from_saved_readings_without_reading_them_again() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    std::fs::write(state.join("workers"), "1").unwrap();
    let config = fixture(state);
    edit_config(&config, |data| {
        data["delay"] = json!(0.2);
        data["crash_once"] = json!(state.join("crashed"));
    });
    add_tree(state, "a");
    let mut server = start(state, &config);
    let journal = || std::fs::read_to_string(state.join("journal.jsonl")).unwrap_or_default();
    wait_for(|| journal().ends_with('\n'));
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    let before = journal();
    let mut server = start(state, &config);
    wait_for(|| out(state, "a", "b").join("own_nodes.tsv").exists());
    stop(state, &mut server);
    assert!(journal().starts_with(&before));
    let rows = journal_rows(state);
    let keys: BTreeSet<_> = rows.iter().map(|r| r["reading"]["key"].as_str().unwrap()).collect();
    assert_eq!((rows.len(), keys.len()), (4, 4));
    // 根の局面は、engine が落ちた 1 回と読み終えた 1 回だけ送る。
    let root = format!("position sfen {ROOT} ");
    assert_eq!(protocol(state).iter().filter(|(_, line)| line.starts_with(&root)).count(), 2);
}

#[test]
fn failed_positions_are_isolated_and_leave_no_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    let config = fixture(state);
    let short = "k8/9/RP7/9/9/9/9/9/8K w -";
    let terminal = "k8/1G7/RP7/9/9/9/9/9/8K w -";
    let broken = "k8/9/9/9/9/9/9/9/8K w -";
    let crash = "k8/9/9/9/9/9/9/9/8K b -";
    edit_config(&config, |data| {
        data["positions"][short] = json!([{"move":"9a8a","cp":500,"depth":8}]);
        data["positions"][terminal] = json!([]);
        data["positions"][broken] =
            json!([{"move":"9a8a","cp":0,"depth":8},{"move":"9a8a","cp":0,"depth":8}]);
        data["crash_key"] = json!(crash);
    });
    for (name, key) in [
        ("short", short),
        ("terminal", terminal),
        ("broken", broken),
        ("crash", crash),
    ] {
        enqueue(
            state,
            json!({"id":name,"root":format!("sfen {key} 1"),"own":"w","depth":1,
                "opts":{"opp_n":2,"stop":300,"rounds":0}}),
        );
    }
    let stale = out(state, "crash", "w").join("own_nodes.tsv");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, "stale").unwrap();
    add_tree(state, "good");
    let mut server = start(state, &config);
    wait_for(|| {
        status(&out(state, "good", "b")) == "DONE\n"
            && status(&out(state, "short", "w")) == "DONE\n"
            && status(&out(state, "terminal", "w")) == "DONE\n"
            && status(&out(state, "broken", "w")) == "FAIL\n"
            && status(&out(state, "crash", "w")) == "FAIL\n"
    });
    assert!(!stale.exists());
    stop(state, &mut server);
    let rows = journal_rows(state);
    let terminal_row = rows.iter().find(|r| r["reading"]["key"] == terminal).unwrap();
    assert_eq!(terminal_row["reading"]["multipv"], json!([]));
    assert_eq!(terminal_row["reading"]["bestmove"], "resign");
}

#[test]
fn enqueue_checks_everything_before_writing_and_repair_truncates_only_the_partial_tail() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    let queue = state.join("targets.jsonl");
    let mut illegal = tree_line("bad");
    illegal["game"] = json!([["5i4i", "5i4i"]]);
    let mut unsafe_id = tree_line("bad");
    unsafe_id["id"] = json!("../x");
    for bad in [illegal, unsafe_id] {
        assert!(!try_enqueue(state, &[tree_line("good"), bad]).status.success());
        assert!(std::fs::read(&queue).unwrap_or_default().is_empty());
    }
    add_tree(state, "a");
    let complete = std::fs::read(&queue).unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(&queue).unwrap();
    std::io::Write::write_all(&mut file, b"{\"id\":\"half").unwrap();
    assert!(!try_enqueue(state, &[tree_line("d")]).status.success());
    let result = Command::new(env!("CARGO_BIN_EXE_book_mine"))
        .args(["tree", "enqueue", "--repair", "--state"])
        .arg(state)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(std::fs::read(&queue).unwrap(), complete);
    // 書き手が同時に来ても行は混ざらず、受領の範囲は重ならない。
    let writers: Vec<_> = (0..8)
        .map(|i| {
            let file = dir.path().join(format!("w{i}.jsonl"));
            std::fs::write(
                &file,
                format!("{}\n{}\n", tree_line(&format!("w{i}a")), tree_line(&format!("w{i}b"))),
            )
            .unwrap();
            Command::new(env!("CARGO_BIN_EXE_book_mine"))
                .args(["tree", "enqueue", "--state"])
                .arg(state)
                .arg("--from")
                .arg(file)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut ranges: Vec<(u64, u64)> = writers
        .into_iter()
        .map(|w| {
            let output = w.wait_with_output().unwrap();
            assert!(output.status.success());
            let r: Value = serde_json::from_slice(&output.stdout).unwrap();
            (r["start"].as_u64().unwrap(), r["end"].as_u64().unwrap())
        })
        .collect();
    ranges.sort();
    assert_eq!(ranges[0].0, complete.len() as u64);
    assert!(ranges.windows(2).all(|w| w[0].1 == w[1].0));
    let text = std::fs::read_to_string(&queue).unwrap();
    assert_eq!(ranges.last().unwrap().1, text.len() as u64);
    assert_eq!(text.lines().count(), 1 + 16);
    for line in text.lines() {
        serde_json::from_str::<Value>(line).unwrap();
    }
}

#[test]
fn generations_follow_the_resolved_definition_and_reuse_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    let config = fixture(state);
    let mut server = start(state, &config);
    let ready = |generation: u64| {
        let current = targets_status(state);
        let target = &current["targets"][0];
        target["generation"] == generation && target["ready"] == true
    };
    let mut line = tree_line("a");
    enqueue(state, line.clone());
    wait_for(|| ready(1));
    let outputs = dir.path().join("a/b");
    let own = std::fs::read(outputs.join("g1/own_nodes.tsv")).unwrap();
    line["priority"] = json!(5);
    enqueue(state, line.clone());
    wait_for(|| targets_status(state)["targets"][0]["priority"] == 5);
    assert!(ready(1));
    assert!(!outputs.join("g2").exists());
    line["depth"] = json!(2);
    enqueue(state, line.clone());
    wait_for(|| ready(2));
    assert_eq!(status(&outputs.join("g1")), "SUPERSEDED\n");
    assert_eq!(std::fs::read(outputs.join("g1/own_nodes.tsv")).unwrap(), own);
    let before = searches(state);
    line["depth"] = json!(1);
    let receipt = enqueue(state, line.clone());
    wait_for(|| ready(3));
    let result = wait_cmd(state, &receipt);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let waited: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(waited["targets"][0]["generation"], 3);
    assert_eq!(waited["targets"][0]["ready"], true);
    assert_eq!(std::fs::read(outputs.join("g3/own_nodes.tsv")).unwrap(), own);
    assert_eq!(searches(state), before);
    // root と own は id ごとに固定。拒否しても有効な定義と出力は前のまま。
    line["root"] = json!("startpos");
    line.as_object_mut().unwrap().remove("game");
    line["opts"].as_object_mut().unwrap().remove("extra");
    let receipt = enqueue(state, line);
    let result = wait_cmd(state, &receipt);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("root と own"));
    assert!(ready(3));
    assert!(outputs.join("g3/own_nodes.tsv").exists());
    stop(state, &mut server);
}

#[test]
fn restart_hides_old_ready_and_serves_do_not_share_outputs_or_journals() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    let config = fixture(state);
    let receipt = add_tree(state, "a");
    let mut server = start(state, &config);
    wait_for(|| targets_status(state)["targets"][0]["ready"] == true);
    let first_run = targets_status(state)["run_id"].clone();
    // 同じ出力の根を別の state の serve は使えない。
    let second = dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    assert!(exits_with_failure(serve_command(&second, &config, 3)));
    assert!(std::fs::read_to_string(second.join("ALERT")).unwrap().contains("出力の根"));
    stop(state, &mut server);
    // 止まった serve の状態は ready=true のままでも、wait はそれを使わない。
    let result = wait_cmd(state, &receipt);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("serve が動いていません"));
    // 台帳を別の serve が持っている間は起動に失敗するが、その前に古い ready を消す。
    let other = dir.path().join("other/state");
    std::fs::create_dir_all(&other).unwrap();
    let mut holder = Server(
        serve_command(&other, &config, 3)
            .arg("--journal")
            .arg(state.join("journal.jsonl"))
            .spawn()
            .unwrap(),
    );
    // progress.json は台帳を開いた後の周回で書かれる。
    wait_for(|| other.join("progress.json").exists());
    assert!(exits_with_failure(serve_command(state, &config, 3)));
    let resumed = targets_status(state);
    assert_ne!(resumed["run_id"], first_run);
    assert_eq!(resumed["targets"][0]["state"], "RESUMING");
    assert_eq!(resumed["targets"][0]["ready"], false);
    stop(&other, &mut holder);
}

#[test]
fn restart_redoes_side_effects_and_processes_each_queue_line_once() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    std::fs::write(state.join("workers"), "0").unwrap();
    let config = fixture(state);
    std::fs::write(state.join("targets.jsonl"), "invalid\n").unwrap();
    add_tree(state, "a");
    let mut server = start(state, &config);
    wait_for(|| out(state, "a", "b").join("paths.record.tsv").exists());
    stop(state, &mut server);
    let first = std::fs::read_to_string(state.join("accepted.json")).unwrap();
    let append = |text: &str| {
        let mut queue = std::fs::OpenOptions::new()
            .append(true)
            .open(state.join("targets.jsonl"))
            .unwrap();
        std::io::Write::write_all(&mut queue, text.as_bytes()).unwrap();
    };
    // チェックポイントの後、副作用の前に落ちた: 出力先が無くても再開で作り直す。
    std::fs::remove_dir_all(dir.path().join("a")).unwrap();
    // 書きかけの行は、改行まで揃うまで処理しない。
    let line = tree_line("b").to_string();
    let (head, tail) = line.split_at(line.len() / 2);
    append(head);
    let mut server = start(state, &config);
    wait_for(|| status(&out(state, "a", "b")) == "STOPPED\n");
    assert!(out(state, "a", "b").join("paths.record.tsv").exists());
    assert_eq!(std::fs::read_to_string(state.join("accepted.json")).unwrap(), first);
    append(&format!("{tail}\ninvalid again\n"));
    let processed = || {
        let current = targets_status(state);
        current["targets"].as_array().is_some_and(|t| t.len() == 2)
            && current["rejected"].as_array().is_some_and(|r| r.len() == 2)
    };
    wait_for(processed);
    stop(state, &mut server);
    let second = std::fs::read_to_string(state.join("accepted.json")).unwrap();
    // チェックポイントの前に落ちた: 行は未処理のまま残り、次の起動で 1 回だけ処理する。
    std::fs::write(state.join("accepted.json"), &first).unwrap();
    std::fs::remove_dir_all(dir.path().join("b")).unwrap();
    let before = targets_status(state)["run_id"].clone();
    let mut server = start(state, &config);
    wait_for(|| targets_status(state)["run_id"] != before && processed());
    assert_eq!(std::fs::read_to_string(state.join("accepted.json")).unwrap(), second);
    wait_for(|| status(&out(state, "b", "b")) == "STOPPED\n");
    stop(state, &mut server);
}

/// 記録から MultiPV を組み直す。
fn multipv_at(lines: &[&str]) -> Vec<Value> {
    let mut last = BTreeMap::new();
    for line in lines {
        let tokens: Vec<_> = line.split_whitespace().collect();
        if !line.contains(" pv ")
            || !line.contains(" score ")
            || tokens.contains(&"lowerbound")
            || tokens.contains(&"upperbound")
        {
            continue;
        }
        let get = |name| tokens.iter().position(|t| *t == name).map(|i| tokens[i + 1]);
        let index: usize = get("multipv").unwrap_or("1").parse().unwrap();
        assert_eq!(get("score"), Some("cp"));
        last.insert(
            index,
            json!({"move": get("pv").unwrap(), "cp": get("cp").unwrap().parse::<i32>().unwrap(),
                "depth": get("depth").unwrap().parse::<u32>().unwrap()}),
        );
    }
    last.into_values().collect()
}

#[test]
fn trace_keeps_the_info_lines_behind_each_completed_reading() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    // 出力の根 (state の親) の外に置く。
    let trace_root = tempfile::tempdir().unwrap();
    let trace = trace_root.path().join("trace");
    let config = fixture(state);
    edit_config(&config, |data| {
        data["noisy"] = json!(true);
        data["crash_once"] = json!(state.join("crashed"));
    });
    add_tree(state, "a");
    let mut server =
        Server(serve_command(state, &config, 3).arg("--trace-dir").arg(&trace).spawn().unwrap());
    wait_for(|| out(state, "a", "b").join("own_nodes.tsv").exists());
    stop(state, &mut server);
    // crash_once で 1 回の探索が途中で落ち、その局面は読み直される。
    assert_eq!(searches(state), 5);
    let files: Vec<_> = std::fs::read_dir(&trace).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1);
    let records: Vec<Value> = std::fs::read_to_string(&files[0])
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let journal = journal_rows(state);
    assert_eq!((records.len(), journal.len()), (4, 4));
    for record in &journal {
        let reading = &record["reading"];
        let t = records.iter().find(|t| t["key"] == reading["key"]).unwrap();
        assert_eq!(t["ply"], reading["ply"]);
        assert_eq!(t["bestmove"], reading["bestmove"]);
        assert_eq!(t["fingerprint"], record["settings"]["fingerprint"]);
        let lines: Vec<_> =
            t["lines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
        assert!(lines.iter().any(|l| l.contains(" lowerbound ")));
        assert_eq!(reading["multipv"], json!(multipv_at(&lines)));
    }
}

#[test]
fn worker_recreation_rejects_a_changed_model_without_appending() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    std::fs::write(state.join("workers"), "1").unwrap();
    let config = fixture(state);
    add_tree(state, "a");
    let mut server = start(state, &config);
    wait_for(|| out(state, "a", "b").join("own_nodes.tsv").exists());
    std::fs::write(state.join("workers"), "0").unwrap();
    wait_for(|| protocol(state).iter().any(|(_, line)| line == "quit"));
    let before = std::fs::read(state.join("journal.jsonl")).unwrap();
    let old_log = protocol(state);
    std::fs::write(&config, "B").unwrap();
    enqueue(
        state,
        json!({"id":"b","root":"sfen 4k4/9/9/9/9/9/9/9/2K6 w - 1","own":"w","depth":0}),
    );
    std::fs::write(state.join("workers"), "1").unwrap();
    wait_for(|| server.0.try_wait().unwrap().is_some());
    assert!(!server.0.wait().unwrap().success());
    assert!(alerts(state).contains("入力の指紋"));
    assert_eq!(std::fs::read(state.join("journal.jsonl")).unwrap(), before);
    assert_eq!(protocol(state), old_log);
}

/// 根の列の `second` は `release` ができるまで読み終わらず、その間に `predicted` を先読みさせる。
fn prefetch_fixture(state: &Path, release: &Path) -> (PathBuf, String, Value) {
    std::fs::create_dir_all(state).unwrap();
    std::fs::write(state.join("workers"), "2").unwrap();
    let child = |key: &str, mv: &str| {
        strip_ply(&child_position_after_move(&format!("{key} 1"), mv).unwrap().to_sfen()).to_owned()
    };
    let a = child(ROOT, "5i4i");
    let second = child(&a, "5a4a");
    let c = child(ROOT, "5i5h");
    let predicted = child(ROOT, "5i6i");
    let mut positions = BTreeMap::new();
    positions.insert(
        ROOT.to_owned(),
        json!([{"move":"5i4i","cp":100,"depth":8},{"move":"5i5h","cp":80,"depth":8},{"move":"5i6i","cp":60,"depth":8}]),
    );
    positions.insert(a, json!([{"move":"5a5b","cp":500,"depth":8}]));
    positions.insert(c, json!([{"move":"5a5b","cp":500,"depth":8}]));
    let config = state.join("engine.json");
    let mut data = json!({"positions":positions,"log":state.join("protocol.jsonl")});
    data[format!("release:{second}")] = json!(release);
    std::fs::write(&config, serde_json::to_vec(&data).unwrap()).unwrap();
    let line = json!({"id":"predict","root":format!("sfen {ROOT} 11"),"roots":[format!("sfen {second} 7")],"own":"b","depth":1,"opts":{"opp_n":1,"stop":300,"rounds":1}});
    (config, predicted, line)
}
fn start_prefetch(state: &Path, config: &Path) -> Server {
    Server(serve_command(state, config, 3).arg("--prefetch").spawn().unwrap())
}

#[test]
fn stopped_prefetch_is_discarded_and_its_engine_reads_the_next_position() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let never = dir.path().join("never");
    let (config, predicted, mut line) = prefetch_fixture(&state, &never);
    let normal = "4k4/9/9/9/9/9/9/9/K8 b -";
    edit_config(&config, |data| {
        data[format!("release:{predicted}")] = json!(never);
        data["positions"][normal] = json!([{"move":"9i8i","cp":77,"depth":8}]);
    });
    enqueue(&state, line.clone());
    let _server = start_prefetch(&state, &config);
    let position = format!("position sfen {predicted} ");
    wait_for(|| protocol(&state).iter().any(|(_, cmd)| cmd.starts_with(&position)));
    line["hold"] = json!(true);
    enqueue(&state, line);
    wait_for(|| protocol(&state).iter().any(|(_, cmd)| cmd == "stop"));
    // もう 1 つの worker は終わらない読みを続けるので、止めた engine だけが読める。
    enqueue(
        &state,
        json!({"id":"normal","root":format!("sfen {normal} 1"),"own":"b","depth":0}),
    );
    wait_for(|| ["DONE\n", "NOT_READY\n"].contains(&status(&out(&state, "normal", "b")).as_str()));
    let rows = journal_rows(&state);
    let row = rows.iter().find(|r| r["reading"]["key"] == normal).unwrap();
    assert_eq!(row["reading"]["multipv"], json!([{"move":"9i8i","cp":77,"depth":8}]));
    assert!(rows.iter().all(|r| r["reading"]["key"] != predicted));
    let log = protocol(&state);
    let stopped = log.iter().position(|(_, cmd)| cmd == "stop").unwrap();
    assert!(log[stopped..].iter().any(|(pid, cmd)| {
        *pid == log[stopped].0 && cmd.starts_with(&format!("position sfen {normal} "))
    }));
}

#[test]
fn prefetch_completion_is_used_after_advance_and_matches_replay() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let release = dir.path().join("release");
    let (config, predicted, line) = prefetch_fixture(&state, &release);
    enqueue(&state, line);
    let mut server = start_prefetch(&state, &config);
    let journal = || std::fs::read_to_string(state.join("journal.jsonl")).unwrap_or_default();
    wait_for(|| journal().contains(&predicted));
    std::fs::write(&release, "").unwrap();
    wait_for(|| targets_status(&state)["targets"][0]["ready"] == true);
    stop(&state, &mut server);
    let ledger = journal();
    let rows = journal_rows(&state);
    let prefetched: Vec<_> = rows.iter().filter(|r| r["prefetch"] == true).collect();
    assert_eq!(prefetched.len(), 1);
    assert_eq!(prefetched[0]["reading"]["key"], predicted);
    assert_eq!(prefetched[0]["reading"]["ply"], 12);
    let output = out(&state, "predict", "b");
    let before: BTreeMap<_, _> = std::fs::read_dir(&output)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file() && p.file_name().unwrap() != "tree.lock")
        .map(|p| (p.file_name().unwrap().to_owned(), std::fs::read(&p).unwrap()))
        .collect();
    let paths = dir.path().join("predict.paths.tsv");
    std::fs::copy(output.join("paths.record.tsv"), &paths).unwrap();
    let definition = dir.path().join("predict.toml");
    std::fs::write(
        &definition,
        format!(
            "paths='{}'\nout='{}'\ndepth=1\nopp_n=1\nstop=300\nown='b'\nrounds=1\n",
            paths.display(),
            output.display()
        ),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_book_mine"))
        .args(["tree", "replay", "--journal"])
        .arg(state.join("journal.jsonl"))
        .arg("--tree")
        .arg(definition)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(journal(), ledger);
    for (name, bytes) in before {
        assert_eq!(std::fs::read(output.join(&name)).unwrap(), bytes, "{name:?}");
    }
}

#[test]
fn progress_reports_the_queue_and_reads_follow_priority() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("workers"), "1").unwrap();
    let config = fixture(&state);
    let urgent = "4k4/9/9/9/9/9/9/9/K8 b -";
    let release = dir.path().join("release");
    edit_config(&config, |data| data[format!("release:{urgent}")] = json!(release));
    for (id, key, priority) in [("low", ROOT, 10), ("high", urgent, 1)] {
        enqueue(
            &state,
            json!({"id":id,"root":format!("sfen {key} 21"),"own":"b","depth":0,"priority":priority}),
        );
    }
    let mut server = start(&state, &config);
    let mut snapshot = Value::Null;
    wait_for(|| {
        snapshot = progress(&state);
        snapshot["workers"][0]["key"] == urgent
    });
    assert_eq!(snapshot["queued"], 1);
    assert_eq!(snapshot["status"], "RUNNING");
    for (index, queued, running) in [(0, 1, 0), (1, 0, 1)] {
        let tree = &snapshot["trees"][index];
        assert_eq!(tree["read"], 0);
        assert_eq!(tree["requested"], 1);
        assert_eq!(tree["queued"], queued);
        assert_eq!(tree["running"], running);
        assert_eq!(tree["finished"], false);
        assert_eq!(tree["failed"], false);
    }
    std::fs::write(&release, "").unwrap();
    wait_for(|| progress(&state)["status"] == "IDLE");
    let snapshot = progress(&state);
    assert_eq!(snapshot["queued"], 0);
    for tree in snapshot["trees"].as_array().unwrap() {
        assert_eq!(tree["read"], 1);
        assert_eq!(tree["running"], 0);
        assert_eq!(tree["finished"], true);
    }
    stop(&state, &mut server);
    let keys: Vec<_> =
        journal_rows(&state).iter().map(|row| row["reading"]["key"].clone()).collect();
    assert_eq!(keys, [json!(urgent), json!(ROOT)]);
}

#[test]
fn short_first_file_reorders_waiting_trees_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("workers"), "0").unwrap();
    let config = fixture(&state);
    let short = "4k4/9/9/9/9/9/9/9/K8 b -";
    for (id, key, settle) in [("long", ROOT, 1), ("short", short, 0)] {
        enqueue(
            &state,
            json!({"id":id,"root":format!("sfen {key} 21"),"own":"b","depth":0,
                "opts":{"extend":0,"settle_rounds":settle}}),
        );
    }
    let mut server = start(&state, &config);
    wait_for(|| progress(&state)["queued"] == 2);
    assert_eq!(progress(&state)["short_first"], Value::Null);
    std::fs::write(state.join("short-first"), "0\n").unwrap();
    wait_for(|| progress(&state)["short_first"] == 0);
    std::fs::write(state.join("workers"), "1").unwrap();
    wait_for(|| progress(&state)["status"] == "IDLE");
    stop(&state, &mut server);
    let keys: Vec<_> =
        journal_rows(&state).iter().map(|row| row["reading"]["key"].clone()).collect();
    assert_eq!(keys[..2], [json!(short), json!(ROOT)]);
}

#[test]
fn mixed_conditions_share_default_reads_and_exact_trees_read_their_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    let config = fixture(state);
    std::fs::write(state.join("workers"), "1").unwrap();
    let line = |id: &str, priority, multipv, nodes, required| {
        json!({"id":id,"root":format!("sfen {ROOT} 1"),"own":"b","depth":0,
            "priority":priority,"opts":{"multipv":multipv,"nodes":nodes,
                "require_condition":required}})
    };
    enqueue(state, line("first", 1, 1, 200, false));
    enqueue(state, line("shared", 2, 2, 300, false));
    let mut server =
        Server(serve_command(state, &config, 3).args(["--threads", "2"]).spawn().unwrap());
    wait_for(|| {
        status(&out(state, "first", "b")) == "DONE\n"
            && status(&out(state, "shared", "b")) == "DONE\n"
    });
    assert_eq!(searches(state), 1);
    enqueue(state, line("exact", 0, 2, 300, true));
    wait_for(|| status(&out(state, "exact", "b")) == "DONE\n");
    stop(state, &mut server);
    assert_eq!(searches(state), 2);
    let rows = journal_rows(state);
    assert_eq!(rows.len(), 2);
    let log = protocol(state);
    for (row, multipv, nodes) in [(&rows[0], 1, 200), (&rows[1], 2, 300)] {
        assert_eq!(row["settings"]["multipv"], multipv);
        assert_eq!(row["settings"]["nodes"], nodes);
        assert_eq!(row["settings"]["options"]["MultiPV"], multipv.to_string());
        assert_eq!(row["settings"]["options"]["Threads"], "2");
        assert_eq!(row["reading"]["threads"], 2);
        assert_eq!(row["reading"]["nodes_limit"], nodes);
        assert_eq!(row["reading"]["multipv"].as_array().unwrap().len(), multipv);
        for command in [
            format!("setoption name MultiPV value {multipv}"),
            format!("go nodes {nodes}"),
        ] {
            assert!(log.iter().any(|(_, line)| *line == command), "{command}");
        }
    }
    assert!(log.iter().any(|(_, line)| line == "setoption name Threads value 2"));
    assert_ne!(rows[0]["settings"]["fingerprint"], rows[1]["settings"]["fingerprint"]);
}

#[test]
fn restart_with_a_different_default_condition_continues_accepted_trees() {
    let dir = tempfile::tempdir().unwrap();
    let state = &dir.path().join("state");
    std::fs::create_dir(state).unwrap();
    let config = fixture(state);
    enqueue(
        state,
        json!({"id":"retained","root":format!("sfen {ROOT} 1"),
        "own":"b","depth":0,"opts":{"require_condition":true}}),
    );
    let mut server = start(state, &config);
    wait_for(|| status(&out(state, "retained", "b")) == "DONE\n");
    stop(state, &mut server);
    let before = journal_rows(state).remove(0);
    let first_run = targets_status(state)["run_id"].clone();
    edit_config(&config, |data| data["identity"] = json!("different net contents"));
    let mut server = Server(serve_command(state, &config, 2).spawn().unwrap());
    wait_for(|| {
        let current = targets_status(state);
        current["run_id"] != first_run && current["targets"][0]["ready"] == true
    });
    stop(state, &mut server);
    let after = journal_rows(state);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before);
    assert_ne!(after[0]["settings"]["fingerprint"], after[1]["settings"]["fingerprint"]);
    assert_eq!(after[1]["settings"]["multipv"], 2);
    assert_eq!(targets_status(state)["targets"][0]["generation"], 1);
    assert_eq!(searches(state), 2);
}
