use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn write_log(path: &Path, explicit_winner: bool, outcomes: &[(&str, &str)]) {
    let mut lines = vec![json!({
        "type": "meta", "settings": {"games": outcomes.len() * 2},
        "engine_cmd": {"path_black":"base","path_white":"test","label_black":"base","label_white":"test"}
    }).to_string()];
    for (pair, &(a, b)) in outcomes.iter().enumerate() {
        for (slot, outcome) in [a, b].into_iter().enumerate() {
            let mut row =
                json!({"type":"result","outcome":outcome,"pair_index":pair,"pair_slot":slot});
            if explicit_winner {
                let winner = match (outcome, slot) {
                    ("black_win", 0) | ("white_win", 1) => "base",
                    _ => "test",
                };
                row["winner"] = json!(winner);
            }
            lines.push(row.to_string());
        }
    }
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn analyze(paths: &[&Path], partial: bool) -> (bool, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
    command.args(paths).args([
        "--json",
        "--sprt",
        "--sprt-base-label",
        "base",
        "--sprt-test-label",
        "test",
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
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output.status.success(), value)
}

#[test]
fn missing_and_corrupt_files_cannot_turn_partial_counts_into_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.jsonl");
    write_log(&good, true, &vec![("white_win", "black_win"); 1000]);
    let (success, control) = analyze(&[&good], false);
    assert!(success);
    assert_eq!(control["sprt"]["decision"], "accept_h1");
    for corrupt in [false, true] {
        let bad = dir.path().join(if corrupt {
            "corrupt.jsonl"
        } else {
            "missing.jsonl"
        });
        if corrupt {
            fs::write(&bad, "{broken JSON").unwrap();
        }
        for partial in [false, true] {
            let (success, output) = analyze(&[&good, &bad], partial);
            assert_eq!(success, partial);
            assert_eq!(output["extra"]["invalid"], true);
            assert!(!output["extra"]["input_issues"].as_array().unwrap().is_empty());
            assert_eq!(output["sprt"]["decision"], "invalid");
            assert_eq!(output["sprt"]["pairs"], 1000);
        }
    }
}

#[test]
fn sprt_stop_is_shown_only_for_one_run_with_the_same_hypothesis() {
    let run = |nelo1: f64| {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pair.jsonl");
        write_log(&log, true, &[("white_win", "black_win")]);
        let meta = json!({
            "run_status": "completed",
            "sprt_stopped_at": {
                "base_label": "base", "test_label": "test",
                "nelo0": 0.0, "nelo1": nelo1, "alpha": 0.05, "beta": 0.05,
                "decision": "accept_h1", "pairs": 40, "llr": 3.0,
                "penta": {"ll": 0, "dl": 0, "dd": 0, "wl": 0, "wd": 0, "ww": 40}
            }
        });
        fs::write(dir.path().join("meta.json"), meta.to_string()).unwrap();
        (dir, log)
    };
    let (_same_dir, same) = run(10.0);
    let (_other_dir, other) = run(5.0);
    assert_eq!(analyze(&[&same], false).1["sprt"]["stopped_at"]["decision"], "accept_h1");
    for paths in [vec![other.as_path()], vec![same.as_path(), other.as_path()]] {
        let (success, value) = analyze(&paths, false);
        assert!(success);
        assert!(value["sprt"].get("stopped_at").is_none());
    }
}

#[test]
fn tournament_run_status_and_metadata_read_errors_are_not_legacy_absence() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("games.jsonl");
    write_log(&log, true, &[("white_win", "black_win")]);
    assert!(analyze(&[&log], false).0); // meta.json が無い旧ログ
    let meta = dir.path().join("meta.json");
    for value in [
        json!({"run_status":"interrupted","invalid":true,"incomplete_pairs":0,"unreturned_games":0}),
        json!({"run_status":"worker_failed","invalid":true}),
        json!({"run_status":"running"}),
        json!({"run_status":"unknown-future-state"}),
        json!({"run_status":"completed","incomplete_pairs":1}),
        json!({"run_status":"completed","unreturned_games":1}),
        json!({"invalid":true}),
    ] {
        fs::write(&meta, value.to_string()).unwrap();
        let (success, output) = analyze(&[&log], false);
        assert!(!success);
        assert_eq!(output["sprt"]["decision"], "invalid");
        assert_eq!(output["extra"]["invalid"], true);
    }
    for valid in [
        json!({"old_schema":1}),
        json!({"run_status":"completed","invalid":false}),
    ] {
        fs::write(&meta, valid.to_string()).unwrap();
        assert!(analyze(&[&log], false).0);
    }
    fs::write(&meta, "{invalid").unwrap();
    assert!(!analyze(&[&log], false).0);
    fs::remove_file(&meta).unwrap();
    fs::create_dir(&meta).unwrap(); // 存在するが通常ファイルとして読めない
    assert!(!analyze(&[&log], false).0);
}

#[test]
fn explicit_and_legacy_winners_agree_for_both_slots_and_draws() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("games.jsonl");
    let outcomes = [
        ("white_win", "black_win"),
        ("draw", "draw"),
        ("black_win", "white_win"),
    ];
    write_log(&log, true, &outcomes);
    let (success, explicit) = analyze(&[&log], false);
    assert!(success);
    write_log(&log, false, &outcomes);
    let (success, legacy) = analyze(&[&log], false);
    assert!(success);
    assert_eq!(explicit, legacy);
    assert_eq!(legacy["matchups"][0]["black_wins"], 2);
    assert_eq!(legacy["matchups"][0]["white_wins"], 2);
    assert_eq!(legacy["matchups"][0]["draws"], 2);
    assert_eq!(legacy["sprt"]["penta"]["ww"], 1);
    assert_eq!(legacy["sprt"]["penta"]["dd"], 1);
    assert_eq!(legacy["sprt"]["penta"]["ll"], 1);
}

#[test]
fn complete_json_line_with_missing_partner_is_still_partial_input() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("truncated.jsonl");
    write_log(&log, true, &vec![("white_win", "black_win"); 1000]);
    let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
    writeln!(file, "{}", json!({"type":"result","outcome":"white_win","winner":"test","pair_index":1000,"pair_slot":0})).unwrap();
    drop(file);
    for partial in [false, true] {
        let (success, output) = analyze(&[&log], partial);
        assert_eq!(success, partial);
        assert_eq!(output["extra"]["invalid"], true);
        assert_eq!(output["sprt"]["decision"], "invalid");
        assert_eq!(output["sprt"]["pairs"], 1000);
    }
}

fn csa_fixture() -> (Value, Value) {
    (
        json!({
            "type":"meta", "source":"csa_client", "settings":{"games":1},
            "engine_cmd":{
                "path_black":"base", "path_white":"test",
                "label_black":"base", "label_white":"test",
                "note":"csa_client: opponent path is reported as remote name; usi_options are for self-engine only"
            }
        }),
        json!({"type":"result", "game_id":1, "outcome":"black_win", "winner":"base", "plies":0}),
    )
}

fn write_rows(path: &Path, rows: &[Value]) {
    let text = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    fs::write(path, text + "\n").unwrap();
}

fn ordinary_analysis(paths: &[&Path]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .args(paths)
        .arg("--json")
        .output()
        .unwrap()
}

#[test]
fn mixed_csa_and_tournament_counts_games_but_never_runs_sprt() {
    let dir = tempfile::tempdir().unwrap();
    let tournament = dir.path().join("tournament.jsonl");
    let csa = dir.path().join("csa.jsonl");
    write_log(&tournament, true, &[("black_win", "white_win")]);
    let (meta, result) = csa_fixture();
    write_rows(&csa, &[meta, result]);
    let output = ordinary_analysis(&[&tournament, &csa]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["progress"]["done"], 3);
    assert_eq!(parsed["matchups"][0]["black_wins"], 3);
    for partial in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
        command.args([&tournament, &csa]).args(["--json", "--sprt"]);
        if partial {
            command.arg("--allow-partial");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("CSA単局ログ"));
    }
}

#[test]
fn duplicate_slots_are_counted_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("duplicates.jsonl");
    write_log(&path, true, &[("black_win", "white_win")]);
    let text = fs::read_to_string(&path).unwrap();
    let rows: Vec<_> = text.lines().collect();
    fs::write(
        &path,
        format!("{}\n{}\n{}\n{}\n{}\n", rows[0], rows[1], rows[1], rows[2], rows[2]),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["progress"]["done"], 2);
}
