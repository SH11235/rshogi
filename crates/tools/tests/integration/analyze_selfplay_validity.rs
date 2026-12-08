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
    fs::write(
        path,
        lines.join(
            "
",
        ) + "
",
    )
    .unwrap();
}

#[test]
fn engine_init_summary_counts_page_backing_per_process_and_label() {
    let dir = tempfile::tempdir().unwrap();
    let games = dir.path().join("games.jsonl");
    write_log(&games, true, &[("white_win", "black_win")]);
    let init = dir.path().join(tools::selfplay::ENGINE_INIT_FILE_NAME);
    let info = |message| format!("info string {}", json!({"type":"info","message":message}));
    let rows = [
        json!({"label":"base","info_strings":[
            info("Large Pages are used."),
            info("EvalHash: Large Pages were attempted; fell back to regular pages (VirtualAlloc failed).")
        ]}),
        json!({"label":"base","info_strings":[
            info("Large Pages were attempted; fell back to regular pages (GetLargePageMinimum returned 0)."),
            info("EvalHash: Huge-page hint requested; actual page backing is managed by the OS.")
        ]}),
        json!({"label":"test","info_strings":[
            "info string Large Pages are used.",
            info("Huge-page hint requested; actual page backing is managed by the OS."),
            info("The TT now uses regular pages.")
        ]}),
        json!({"label":"test","pid":123,"ready":false,"info_strings":[]}),
        json!({"label":"spawn-failed","pid":null,"ready":false,"info_strings":[]}),
    ];
    fs::write(&init, rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .args([&games, &init])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Page backing [base] TT: large pages=1, regular fallback=1, huge-page hint=0, unknown=0 | EvalHash: large pages=0, regular fallback=1, huge-page hint=1, unknown=0"));
    assert!(stdout.contains("Page backing [test] TT: large pages=0, regular fallback=0, huge-page hint=0, unknown=2 | EvalHash: large pages=0, regular fallback=0, huge-page hint=0, unknown=2"));
    assert!(!stdout.contains("Page backing [spawn-failed]"));

    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg(dir.path())
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(serde_json::from_slice::<Value>(&output.stdout).is_ok());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Page backing [base]"));

    fs::remove_file(&games).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Page backing [base]"));

    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg(&init)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), Value::Null);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Page backing [base]"));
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
fn pair_boundary_interruption_cannot_become_formal_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("games.jsonl");
    write_log(&log, true, &vec![("white_win", "black_win"); 1000]);
    let text = fs::read_to_string(&log).unwrap();
    let (_, results) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    header["settings"]["games"] = json!(10_000);
    fs::write(&log, format!("{header}\n{results}")).unwrap();
    let meta = dir.path().join("meta.json");
    for status in ["running", "interrupted", "worker_failed"] {
        fs::write(
            &meta,
            json!({
                "run_status": status, "invalid": false,
                "incomplete_pairs": 0, "unreturned_games": 0
            })
            .to_string(),
        )
        .unwrap();
        for partial in [false, true] {
            let (success, output) = analyze(&[&log], partial);
            assert_eq!(success, partial, "{status}");
            assert_eq!(output["sprt"]["pairs"], 1000);
            assert_eq!(output["sprt"]["decision"], "invalid");
            assert_eq!(output["extra"]["invalid"], true);
        }
    }
    // SPRT や動的目標変更による正常な早期終了は、起動時の予定局数未満でも有効。
    fs::write(
        &meta,
        json!({
            "run_status": "completed", "invalid": false,
            "incomplete_pairs": 0, "unreturned_games": 0
        })
        .to_string(),
    )
    .unwrap();
    let (success, output) = analyze(&[&log], false);
    assert!(success);
    assert_eq!(output["sprt"]["decision"], "accept_h1");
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

#[test]
fn by_startpos_cli_merges_directories_and_reports_legacy_exclusions() {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    for dir in &dirs {
        fs::write(
            dir.path().join("control_history.jsonl"),
            json!({"type":"control","target_games":2}).to_string(),
        )
        .unwrap();
        let log = dir.path().join("games.jsonl");
        write_log(&log, true, &[("black_win", "white_win"), ("draw", "draw")]);
        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .enumerate()
            .map(|(i, line)| {
                let mut row: Value = serde_json::from_str(line).unwrap();
                if i == 1 || i == 2 {
                    row["startpos_idx"] = json!(0);
                }
                row.to_string()
            })
            .collect();
        fs::write(&log, lines.join("\n")).unwrap();
        fs::write(
            dir.path().join("meta.json"),
            json!({"start_positions":["position startpos moves 7g7f"]}).to_string(),
        )
        .unwrap();
    }
    for json_output in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
        command.arg("--by-startpos").args(dirs.iter().map(|dir| dir.path()));
        if json_output {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("開始局面別集計から 4 局を除外"), "{stderr}");
        if json_output {
            let value: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(value["by_startpos"]["excluded_games"], 4);
            let rows = value["by_startpos"]["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["games"], 4);
            assert_eq!(rows[0]["black_wins"], 2);
            assert_eq!(rows[0]["white_wins"], 2);
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("1: position startpos moves 7g7f"));
            assert!(stdout.contains("1 4 2 2 0 0.5000"));
            assert!(stdout.contains("unknown=4"));
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .arg("--json")
        .arg(dirs[0].path())
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(value.get("by_startpos").is_none());
}

#[test]
fn csa_single_games_count_without_becoming_sprt_pairs() {
    use rshogi_csa::{Color, initial_position};
    use rshogi_csa_client::config::CsaClientConfig;
    use rshogi_csa_client::jsonl::write_game_jsonl;
    use rshogi_csa_client::protocol::{GameResult, GameSummary, TimeConfig};
    use rshogi_csa_client::record::GameRecord;

    for (black, white) in [
        ("alice", "bob"),
        ("alice.test", "alice@test"),
        ("", "unknown"),
    ] {
        for my_color in [Color::Black, Color::White] {
            for result in [GameResult::Win, GameResult::Lose, GameResult::Draw] {
                let dir = tempfile::tempdir().unwrap();
                let record = GameRecord::new(&GameSummary {
                    game_id: "identity-test".to_owned(),
                    my_color,
                    sente_name: black.to_owned(),
                    gote_name: white.to_owned(),
                    position: initial_position(),
                    initial_moves: Vec::new(),
                    black_time: TimeConfig::default(),
                    white_time: TimeConfig::default(),
                    reconnect_token: None,
                    entering_king_rule: None,
                });
                let path =
                    write_game_jsonl(dir.path(), &record, &CsaClientConfig::default(), &result)
                        .unwrap();
                let expected = match (&result, my_color) {
                    (GameResult::Win, Color::Black) | (GameResult::Lose, Color::White) => {
                        "black_wins"
                    }
                    (GameResult::Lose, Color::Black) | (GameResult::Win, Color::White) => {
                        "white_wins"
                    }
                    _ => "draws",
                };
                for without_source in [false, true] {
                    if without_source {
                        let lines: Vec<String> = fs::read_to_string(&path)
                            .unwrap()
                            .lines()
                            .map(|line| {
                                let mut row: Value = serde_json::from_str(line).unwrap();
                                if row["type"] == "meta" {
                                    row.as_object_mut().unwrap().remove("source");
                                }
                                row.to_string()
                            })
                            .collect();
                        fs::write(&path, lines.join("\n") + "\n").unwrap();
                    }
                    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
                        .arg(&path)
                        .arg("--json")
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
                    let mut expected_black =
                        if black.is_empty() { "unknown" } else { black }.to_owned();
                    let mut expected_white =
                        if white.is_empty() { "unknown" } else { white }.to_owned();
                    if expected_black == expected_white {
                        expected_black.push_str(" (black)");
                        expected_white.push_str(" (white)");
                    }
                    assert!(
                        parsed["matchups"][0]["black"]
                            .as_str()
                            .unwrap()
                            .ends_with(&format!("({expected_black})"))
                    );
                    assert!(
                        parsed["matchups"][0]["white"]
                            .as_str()
                            .unwrap()
                            .ends_with(&format!("({expected_white})"))
                    );
                    for count in ["black_wins", "white_wins", "draws"] {
                        assert_eq!(
                            parsed["matchups"][0][count],
                            u32::from(count == expected),
                            "{parsed}"
                        );
                    }
                    assert_eq!(parsed["progress"]["done"], 1);
                    for partial in [false, true] {
                        let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
                        command.arg(&path).args(["--json", "--sprt"]);
                        if partial {
                            command.arg("--allow-partial");
                        }
                        let output = command.output().unwrap();
                        assert!(!output.status.success());
                        assert!(String::from_utf8_lossy(&output.stderr).contains("CSA単局ログ"));
                    }
                }
                let text = fs::read_to_string(&path).unwrap();
                let result_line = text.lines().last().unwrap();
                fs::write(&path, format!("{text}{result_line}\n")).unwrap();
                let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
                    .arg(&path)
                    .arg("--json")
                    .output()
                    .unwrap();
                assert!(!output.status.success());
            }
        }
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
fn legacy_csa_sanitized_metadata_matches_raw_winner_without_merging_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.jsonl");
    let (mut meta, mut result) = csa_fixture();
    meta.as_object_mut().unwrap().remove("source");
    meta["engine_cmd"]["label_black"] = json!("alice_test");
    meta["engine_cmd"]["label_white"] = json!("bob_test");
    for (outcome, winner, count) in [
        ("black_win", "alice.test", "black_wins"),
        ("white_win", "bob@test", "white_wins"),
    ] {
        result["outcome"] = json!(outcome);
        result["winner"] = json!(winner);
        write_rows(&path, &[meta.clone(), result.clone()]);
        let output = ordinary_analysis(&[&path]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(parsed["matchups"][0][count], 1);
    }
    meta["source"] = json!("csa_client");
    write_rows(&path, &[meta.clone(), result.clone()]);
    assert!(!ordinary_analysis(&[&path]).status.success());
    meta.as_object_mut().unwrap().remove("source");
    meta["engine_cmd"]["label_white"] = json!("alice_test");
    result["winner"] = json!("alice@test");
    write_rows(&path, &[meta, result]);
    let output = ordinary_analysis(&[&path]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("先後ラベルが衝突"));
}

#[test]
fn malformed_csa_results_are_rejected_before_counting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.jsonl");
    let (meta, result) = csa_fixture();
    for rows in [
        vec![meta.clone()],
        vec![meta.clone(), result.clone(), result.clone()],
    ] {
        write_rows(&path, &rows);
        assert!(!ordinary_analysis(&[&path]).status.success());
    }
    for (field, value) in [
        ("pair_index", json!(0)),
        ("pair_slot", json!(0)),
        ("attempt", json!(1)),
        ("error", json!(true)),
        ("outcome", json!("interrupted")),
        ("winner", json!("test")),
    ] {
        let mut invalid = result.clone();
        invalid[field] = value;
        write_rows(&path, &[meta.clone(), invalid]);
        assert!(!ordinary_analysis(&[&path]).status.success(), "{field}");
    }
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
fn explicit_source_overrides_legacy_note_and_plain_single_game_stays_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("complete.jsonl");
    let single = dir.path().join("single.jsonl");
    write_log(&good, true, &[("black_win", "white_win")]);
    for explicit_source in [false, true] {
        let (mut meta, result) = csa_fixture();
        if explicit_source {
            meta["source"] = json!("tournament");
        } else {
            meta.as_object_mut().unwrap().remove("source");
            meta["engine_cmd"].as_object_mut().unwrap().remove("note");
        }
        write_rows(&single, &[meta, result]);
        let (success, parsed) = analyze(&[&good, &single], true);
        assert!(success);
        assert_eq!(parsed["progress"]["done"], 2);
        assert_eq!(parsed["extra"]["invalid"], true);
        assert_eq!(parsed["sprt"]["decision"], "invalid");
        assert_eq!(parsed["sprt"]["pairs"], 1);
    }
}

#[test]
fn malformed_csa_mixed_with_tournament_always_rejects_sprt() {
    let dir = tempfile::tempdir().unwrap();
    let tournament = dir.path().join("tournament.jsonl");
    let csa = dir.path().join("invalid.jsonl");
    write_log(&tournament, true, &[("black_win", "white_win")]);
    let (meta, result) = csa_fixture();
    for legacy in [false, true] {
        let mut meta = meta.clone();
        if legacy {
            meta.as_object_mut().unwrap().remove("source");
        }
        for rows in [
            vec![meta.clone()],
            vec![meta.clone(), result.clone(), result.clone()],
        ] {
            write_rows(&csa, &rows);
            for partial in [false, true] {
                let mut command = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"));
                command.args([&tournament, &csa]).args(["--json", "--sprt"]);
                if partial {
                    command.arg("--allow-partial");
                }
                let output = command.output().unwrap();
                assert!(!output.status.success());
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("CSA単局ログは独立した対局ペアではない")
                );
            }
            let (success, parsed) = {
                let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
                    .args([&tournament, &csa])
                    .args(["--json", "--allow-partial"])
                    .output()
                    .unwrap();
                (
                    output.status.success(),
                    serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                )
            };
            assert!(success);
            assert_eq!(parsed["progress"]["done"], 2);
            assert_eq!(parsed["extra"]["invalid"], true);
        }
    }
}

fn text_analysis(paths: &[&Path]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_analyze_selfplay"))
        .args(paths)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn csa_text_reports_actual_colors_including_draws_and_reversed_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.jsonl");
    for alice_black in [false, true] {
        for outcome in ["black_win", "white_win", "draw"] {
            let (mut meta, mut result) = csa_fixture();
            let (black, white) = if alice_black {
                ("alice", "bob")
            } else {
                ("bob", "alice")
            };
            meta["engine_cmd"]["label_black"] = json!(black);
            meta["engine_cmd"]["label_white"] = json!(white);
            result["outcome"] = json!(outcome);
            result["winner"] = if outcome == "draw" {
                Value::Null
            } else {
                json!(if outcome == "black_win" { black } else { white })
            };
            write_rows(&path, &[meta, result]);
            let text = text_analysis(&[&path]);
            let line = text.lines().find(|line| line.starts_with("    A(alice) ")).unwrap();
            let side = if alice_black { "先手" } else { "後手" };
            let other = if alice_black { "後手" } else { "先手" };
            assert!(line.contains(&format!("{other}決着局勝率:-（0決着局、全0局）")), "{line}");
            let expected = if outcome == "draw" {
                format!("{side}決着局勝率:-（0決着局、全1局）")
            } else if (outcome == "black_win") == alice_black {
                format!("{side}決着局勝率:100.0%(1/1決着局、全1局)")
            } else {
                format!("{side}決着局勝率:0.0%(0/1決着局、全1局)")
            };
            assert!(line.contains(&expected), "{line}");
        }
    }
}

#[test]
fn mixed_csa_text_preserves_decisive_denominators_and_summary_unknowns() {
    let dir = tempfile::tempdir().unwrap();
    let csa = dir.path().join("csa.jsonl");
    let tournament = dir.path().join("tournament.jsonl");
    let summary = dir.path().join("old.summary.jsonl");
    let (mut meta, mut result) = csa_fixture();
    meta["engine_cmd"]["label_black"] = json!("bob");
    meta["engine_cmd"]["label_white"] = json!("alice");
    result["outcome"] = json!("white_win");
    result["winner"] = json!("alice");
    write_rows(&csa, &[meta.clone(), result]);
    meta["source"] = json!("tournament");
    meta["settings"]["games"] = json!(2);
    write_rows(
        &tournament,
        &[
            meta,
            json!({"type":"result","outcome":"black_win","winner":"bob","pair_index":0,"pair_slot":0}),
            json!({"type":"result","outcome":"draw","pair_index":0,"pair_slot":1}),
        ],
    );
    let text = text_analysis(&[&csa, &tournament]);
    let line = text.lines().find(|line| line.starts_with("    A(alice) ")).unwrap();
    assert!(line.contains("先手決着局勝率:-（0決着局、全1局）"), "{line}");
    assert!(line.contains("後手決着局勝率:50.0%(1/2決着局、全2局)"), "{line}");
    write_rows(
        &summary,
        &[
            json!({"total_games":2,"black_wins":1,"white_wins":1,"draws":0,
        "engine_black":{"path":"bob"},"engine_white":{"path":"alice"}}),
        ],
    );
    let summary_text = text_analysis(&[&summary]);
    assert!(summary_text.contains("先後別集計:不明（先後情報のないsummaryを含む）"));
    assert!(!summary_text.contains("決着局勝率:"));
    let mixed_text = text_analysis(&[&csa, &tournament, &summary]);
    let mixed_line = mixed_text.lines().find(|line| line.starts_with("    A(alice) ")).unwrap();
    assert_eq!(mixed_line, line);
    assert!(!mixed_text.contains("先後別集計:不明"));
}

fn write_stop_meta(dir: &Path, run_status: &str, nelo1: f64) {
    let meta = json!({
        "run_status": run_status,
        "invalid": run_status != "completed",
        "incomplete_pairs": 0,
        "unreturned_games": 0,
        "sprt_stopped_at": {
            "base_label": "base", "test_label": "test",
            "nelo0": 0.0, "nelo1": nelo1, "alpha": 0.05, "beta": 0.05,
            "decision": "accept_h1", "pairs": 40, "llr": 3.0,
            "penta": {"ll": 0, "dl": 0, "dd": 0, "wl": 0, "wd": 0, "ww": 40}
        }
    });
    fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
}

#[test]
fn sprt_stop_is_shown_only_for_one_valid_run_with_same_hypothesis() {
    let run = |run_status: &str, nelo1: f64| {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pair.jsonl");
        write_log(&log, true, &vec![("white_win", "black_win"); 100]);
        write_stop_meta(dir.path(), run_status, nelo1);
        (dir, log)
    };

    let (_valid_dir, valid) = run("completed", 10.0);
    let (success, value) = analyze(&[&valid], false);
    assert!(success);
    assert_eq!(value["sprt"]["stopped_at"]["decision"], "accept_h1");
    assert_eq!(value["sprt"]["stopped_at"]["pairs"], 40);
    assert_eq!(value["sprt"]["pairs"], 100);

    let (_other_dir, other_hypothesis) = run("completed", 5.0);
    let (success, value) = analyze(&[&other_hypothesis], false);
    assert!(success);
    assert!(value["sprt"].get("stopped_at").is_none());

    let (_second_dir, second) = run("completed", 10.0);
    let (success, value) = analyze(&[&valid, &second], false);
    assert!(success);
    assert!(value["sprt"].get("stopped_at").is_none());

    let (_interrupted_dir, interrupted) = run("interrupted", 10.0);
    let (success, value) = analyze(&[&interrupted], true);
    assert!(success);
    assert_eq!(value["sprt"]["decision"], "invalid");
    assert!(value["sprt"].get("stopped_at").is_none());
}

#[test]
fn duplicate_slot_warnings_include_path_and_aggregation_state() {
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
    let stderr = String::from_utf8(output.stderr).unwrap();
    for (slot, state) in [(0, "が重複しています"), (1, "は既に集計済みです")] {
        assert!(stderr.contains(&format!(
            "警告: {} — 直接対決の pair_index=0, attempt=0, slot={slot} {state}。重複結果を除外します。",
            path.display()
        )), "{stderr}");
    }
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["progress"]["done"], 2);
}
