//! `run_game_session_with_events` / `run_resumed_session_with_record` の
//! end-to-end 進捗通知を mock CSA (TCP loopback) + 簡易 USI mock engine (bash 経由)
//! で確認する integration test。
//!
//! - 通常対局: `Connected → GameSummary → GameStarted → BestMoveSelected →
//!   MoveSent → MoveConfirmed → ... → GameEnded → Disconnected{GameOver}`
//! - resume: 切断前の棋譜の引き継ぎと、局面不一致時の断片としての保存
//! - shutdown で `Disconnected{Shutdown}` + `SessionError::Shutdown`
//!
//! 対象 OS: Unix (bash 必須)。Windows には現状 mock USI engine 経路がないため
//! `#[cfg(unix)]` でガードする。

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rshogi_csa_client::config::CsaClientConfig;
use rshogi_csa_client::engine::SpawnOptions;

use crate::common;
use rshogi_csa::{Color, Position, initial_position};
use rshogi_csa_client::events::{
    DisconnectReason, MovePlayer, SearchInfoEmitPolicy, SessionError, SessionEventSink,
    SessionProgress, SinkError,
};
use rshogi_csa_client::jsonl::LiveJsonlWriter;
use rshogi_csa_client::protocol::{CsaConnection, GameSummary, TimeConfig};
use rshogi_csa_client::record::{GameRecord, JsonlMoveExtra, RecordStatus};
use rshogi_csa_client::session::{run_game_session_with_events, run_resumed_session_with_record};

// ────────────────────────────────────────────
// 共通: mock CSA TCP server / mock USI engine 生成
// ────────────────────────────────────────────

fn spawn_mock_tcp_server<F>(handler: F) -> u16
where
    F: FnOnce(&mut BufReader<std::net::TcpStream>, &mut std::net::TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::Builder::new()
        .name("mock-csa-server".to_string())
        .spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
            stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
            let mut writer = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(stream);
            handler(&mut reader, &mut writer);
        })
        .expect("spawn");
    port
}

fn read_line(reader: &mut BufReader<std::net::TcpStream>) -> String {
    let mut buf = String::new();
    reader.read_line(&mut buf).expect("read line");
    buf.trim_end_matches(['\r', '\n']).to_owned()
}

fn write_lines(writer: &mut std::net::TcpStream, lines: &[&str]) {
    for line in lines {
        writeln!(writer, "{}", line).expect("write line");
    }
    writer.flush().expect("flush");
}

/// 1 局分の最小フローで bestmove を 1 度だけ返す USI mock engine スクリプトを
/// 一時ファイルに書き出して path を返す。エンジンは:
///   - `usi` -> `id name mock\nusiok`
///   - `isready` -> `info string ready\nreadyok`
///   - `position ...` + `go ...` -> `info depth 5 score cp 100 nodes 1234 pv 7g7f\nbestmove 7g7f`
///   - `gameover ...` -> 何もしない
///   - `quit` -> 終了
fn mock_usi_engine_script() -> PathBuf {
    let script = r#"#!/usr/bin/env bash
# mock USI engine for csa-client integration test
go_count=0
while IFS= read -r line; do
    case "$line" in
        usi)
            echo "id name mock"
            echo "usiok"
            ;;
        isready)
            echo "readyok"
            ;;
        usinewgame)
            ;;
        position*)
            ;;
        go*)
            # 2 回目以降の go には応答しない: 即 bestmove を返すと終局通知の
            # 処理とレースし、echo 待ち前の局面適用・record/live JSONL 追記が
            # 走り得る。client は終局検出で stop を送るので、bestmove は下の
            # stop への応答としてのみ返し、読み捨てさせる。
            go_count=$((go_count + 1))
            if [ "$go_count" -eq 1 ]; then
                echo "info depth 5 score cp 100 nodes 1234 nps 5000 time 200 pv 7g7f"
                echo "bestmove 7g7f"
            fi
            ;;
        ponderhit)
            echo "info depth 5 score cp 100 nodes 1234 nps 5000 time 200 pv 7g7f"
            echo "bestmove 7g7f"
            ;;
        stop)
            echo "bestmove 7g7f"
            ;;
        gameover*)
            ;;
        quit)
            exit 0
            ;;
    esac
done
"#;
    common::write_mock_script("mock_usi_engine", script)
}

/// ponder miss 後の次 go で info を出さず即 bestmove を返す mock。
/// stop への応答は stale info → bestmove の順で書く: client の読み捨ては
/// 「bestmove がその go の最終出力」という出力契約に依拠しており、bestmove の
/// 後に書くと読み捨てとレースする。
/// ponderhit はこのシナリオでは到達しない想定（到達したら exit 1 でテストを落とす）。
fn mock_usi_engine_stale_ponder_info_script() -> PathBuf {
    let script = r#"#!/usr/bin/env bash
go_count=0
while IFS= read -r line; do
    case "$line" in
        usi)
            echo "id name mock-stale-ponder-info"
            echo "usiok"
            ;;
        isready)
            echo "readyok"
            ;;
        usinewgame)
            ;;
        position*)
            ;;
        "go ponder"*)
            ;;
        gameover*)
            ;;
        go*)
            go_count=$((go_count + 1))
            if [ "$go_count" -eq 1 ]; then
                echo "info depth 5 score cp 100 nodes 1234 nps 5000 time 200 pv 7g7f"
                echo "bestmove 7g7f ponder 3c3d"
            else
                echo "bestmove 2g2f"
            fi
            ;;
        ponderhit)
            exit 1
            ;;
        stop)
            echo "info depth 1 score cp -32001 nodes 0 pv 1c1d"
            echo "bestmove 3c3d"
            ;;
        quit)
            exit 0
            ;;
    esac
done
"#;
    common::write_mock_script("mock_usi_engine_stale_ponder_info", script)
}

fn tempfile_root() -> PathBuf {
    std::env::temp_dir()
}

/// `CsaClientConfig` を mock 用に組み立てる。
fn mock_config(engine_path: PathBuf, search_info_emit: SearchInfoEmitPolicy) -> CsaClientConfig {
    let mut config = CsaClientConfig::default();
    config.server.id = "alice".to_owned();
    config.server.password = "pw".to_owned();
    config.server.floodgate = false;
    config.server.keepalive.ping_interval_sec = 0;
    config.engine.path = engine_path;
    config.game.ponder = false;
    config.game.search_info_emit = search_info_emit;
    config
}

/// 1 局分の `Game_Summary` 行群 (平手・自分先手)。`Reconnect_Token` 拡張あり。
fn game_summary_lines(game_id: &str) -> Vec<String> {
    game_summary_lines_for_position(game_id, &initial_position())
}

/// resume 用に、指定した現在局面を Position block に入れた `Game_Summary` を作る。
fn game_summary_lines_for_position(game_id: &str, position: &Position) -> Vec<String> {
    let turn = match position.side_to_move {
        Color::Black => "+",
        Color::White => "-",
    };
    let mut lines = vec![
        "BEGIN Game_Summary".to_owned(),
        "Protocol_Version:1.2".to_owned(),
        format!("Game_ID:{}", game_id),
        "Name+:alice".to_owned(),
        "Name-:bob".to_owned(),
        "Your_Turn:+".to_owned(),
        format!("To_Move:{turn}"),
        "Time_Unit:1sec".to_owned(),
        "Total_Time:600".to_owned(),
        "Byoyomi:10".to_owned(),
        "BEGIN Position".to_owned(),
    ];
    lines.extend(position.to_csa_board().lines().map(str::to_owned));
    lines.extend([
        "END Position".to_owned(),
        "Reconnect_Token:tok-xyz".to_owned(),
        "END Game_Summary".to_owned(),
    ]);
    lines
}

#[derive(Default)]
struct CapturingSink {
    events: Vec<&'static str>,
}

impl SessionEventSink for CapturingSink {
    fn on_event(&mut self, event: SessionProgress) -> Result<(), SinkError> {
        self.events.push(label_for(&event));
        Ok(())
    }
}

fn label_for(event: &SessionProgress) -> &'static str {
    match event {
        SessionProgress::Connected => "Connected",
        SessionProgress::GameSummary(_) => "GameSummary",
        SessionProgress::Resumed { .. } => "Resumed",
        SessionProgress::GameStarted => "GameStarted",
        SessionProgress::BestMoveSelected(_) => "BestMoveSelected",
        SessionProgress::MoveSent(_) => "MoveSent",
        SessionProgress::MoveConfirmed(e) => match e.player {
            MovePlayer::SelfPlayer => "MoveConfirmedSelf",
            MovePlayer::Opponent => "MoveConfirmedOpp",
        },
        SessionProgress::SearchInfo(_) => "SearchInfo",
        SessionProgress::GameEnded(_) => "GameEnded",
        SessionProgress::Disconnected { reason } => match reason {
            DisconnectReason::GameOver => "Disconnected:GameOver",
            DisconnectReason::Shutdown => "Disconnected:Shutdown",
            DisconnectReason::SinkAborted => "Disconnected:SinkAborted",
            DisconnectReason::TransportError(_) => "Disconnected:Transport",
            DisconnectReason::Unknown => "Disconnected:Unknown",
        },
    }
}

// ────────────────────────────────────────────
// 終局理由行が棋譜に残ること
// ────────────────────────────────────────────

/// 1 手指した直後にサーバーが `reason_line` + `result_line` を返す対局を走らせ、
/// 記録された棋譜を返す。
fn record_after_server_end(
    reason_line: &'static str,
    result_line: &'static str,
) -> rshogi_csa_client::GameRecord {
    let port = spawn_mock_tcp_server(move |reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let lines = game_summary_lines("g-end");
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        let agree = read_line(reader);
        assert!(agree.starts_with("AGREE"), "expected AGREE, got: {agree}");
        write_lines(writer, &["START:g-end"]);
        let mv = read_line(reader);
        assert!(mv.starts_with("+7776FU"), "expected client move +7776FU, got: {mv}");
        write_lines(writer, &["+7776FU,T2", reason_line, result_line]);
        let _ = read_line(reader);
    });

    let config = mock_config(mock_usi_engine_script(), SearchInfoEmitPolicy::Disabled);
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login("alice", "pw").expect("login");
    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");
    let mut sink = CapturingSink::default();
    let outcome = run_game_session_with_events(
        &config,
        &mut conn,
        &mut engine,
        Arc::clone(&shutdown),
        &mut sink,
    );
    engine.quit();
    outcome.expect("session ok").record
}

#[test]
fn server_end_reason_lines_reach_the_saved_record() {
    // (理由行, 結果行, record.result, 勝者, 指し手の後に続く最初の終局行)
    let cases = [
        ("#RESIGN", "#WIN", "resign", Some(Color::Black), "%TORYO"),
        // 連続王手の千日手は wdoor と同じく `%` コマンドなしで summary だけ。
        (
            "#OUTE_SENNICHITE",
            "#LOSE",
            "oute_sennichite",
            Some(Color::White),
            "'summary:oute_sennichite:",
        ),
    ];
    for (reason_line, result_line, expected, winner, first_end_line) in cases {
        let record = record_after_server_end(reason_line, result_line);
        assert_eq!(record.result, expected, "{reason_line} {result_line}");
        assert_eq!(record.winner, winner, "{reason_line} {result_line}");
        assert!(record.end_time.is_some());
        assert_eq!(record.moves.len(), 1, "エコーされた手は残る");
        assert_eq!(record.rejected_move, None);
        let csa = record.to_csa();
        let after_moves = csa.split_once("+7776FU\nT2\n").expect("move lines").1;
        let after_moves = after_moves
            .lines()
            .find(|line| !line.starts_with("'**"))
            .expect("terminal line");
        assert!(after_moves.starts_with(first_end_line), "{reason_line} {result_line}\n{csa}");
        assert!(csa.contains("'summary:"), "{csa}");
    }
}

// ────────────────────────────────────────────
// 通常対局フローの event 順テスト
// ────────────────────────────────────────────

#[test]
fn fresh_session_emits_expected_event_sequence() {
    // 1 手指して即 #WIN を返す mock CSA サーバ
    let port = spawn_mock_tcp_server(|reader, writer| {
        // LOGIN
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        // Game_Summary
        let lines = game_summary_lines("g-1");
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        // AGREE 受信
        let agree = read_line(reader);
        assert!(agree.starts_with("AGREE"), "expected AGREE, got: {agree}");
        write_lines(writer, &["START:g-1"]);
        // 自分の手 +7776FU を受信
        let mv = read_line(reader);
        assert!(mv.starts_with("+7776FU"), "expected client move +7776FU, got: {mv}");
        // server echo with time
        write_lines(writer, &["+7776FU,T2"]);
        // 終局を即送る (#WIN)
        write_lines(writer, &["#WIN"]);
        // LOGOUT を受け流す (best-effort)
        let _ = read_line(reader);
    });

    let engine_path = mock_usi_engine_script();
    let config = mock_config(engine_path, SearchInfoEmitPolicy::EveryLine);
    let shutdown = Arc::new(AtomicBool::new(false));

    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login("alice", "pw").expect("login");

    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");

    let mut sink = CapturingSink::default();
    let outcome = run_game_session_with_events(
        &config,
        &mut conn,
        &mut engine,
        Arc::clone(&shutdown),
        &mut sink,
    );

    engine.quit();

    let outcome = outcome.expect("session ok");

    // 必要な event がこの順番で全部出ていること (SearchInfo は EveryLine 設定で多発し得るので順番チェック時は除外)
    let filtered: Vec<&str> = sink.events.into_iter().filter(|e| *e != "SearchInfo").collect();
    let expected_prefix = vec![
        "Connected",
        "GameSummary",
        "GameStarted",
        "BestMoveSelected",
        "MoveSent",
        "MoveConfirmedSelf",
        "GameEnded",
        "Disconnected:GameOver",
    ];
    assert_eq!(filtered, expected_prefix, "event 順が不一致");
    assert_eq!(outcome.summary.as_ref().unwrap().game_id, "g-1");
}

#[test]
fn ponder_miss_stale_info_does_not_attach_to_next_instant_bestmove() {
    let second_move_line = Arc::new(Mutex::new(String::new()));
    let observed_second_move = Arc::clone(&second_move_line);
    let port = spawn_mock_tcp_server(move |reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let lines = game_summary_lines("g-stale-ponder-info");
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        let agree = read_line(reader);
        assert!(agree.starts_with("AGREE"), "expected AGREE, got: {agree}");
        write_lines(writer, &["START:g-stale-ponder-info"]);

        let first = read_line(reader);
        assert!(first.starts_with("+7776FU"), "expected first client move +7776FU, got: {first}");
        write_lines(writer, &["+7776FU,T1"]);

        // ponder 予測 (3c3d) と異なる手を指して ponder miss を起こす
        write_lines(writer, &["-8384FU,T1"]);
        let second = read_line(reader);
        *observed_second_move.lock().unwrap() = second.clone();
        assert!(
            second.starts_with("+2726FU"),
            "expected second client move +2726FU, got: {second}"
        );
        assert!(
            !second.contains(",'"),
            "book-like instant move must not include floodgate eval comment: {second}"
        );
        write_lines(writer, &["+2726FU,T1"]);
        write_lines(writer, &["#WIN"]);
        let _ = read_line(reader);
    });

    let engine_path = mock_usi_engine_stale_ponder_info_script();
    let mut config = mock_config(engine_path, SearchInfoEmitPolicy::EveryLine);
    config.game.ponder = true;
    config.server.floodgate = true;
    let shutdown = Arc::new(AtomicBool::new(false));

    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login("alice", "pw").expect("login");
    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");

    let mut sink = CapturingSink::default();
    let outcome = run_game_session_with_events(
        &config,
        &mut conn,
        &mut engine,
        Arc::clone(&shutdown),
        &mut sink,
    );
    engine.quit();
    let outcome = outcome.expect("session ok");

    let moves = &outcome.record.moves;
    assert_eq!(moves.len(), 3);
    assert_eq!(moves[2].csa_move, "+2726FU");
    assert_eq!(moves[2].eval_cp, None);
    assert_eq!(moves[2].eval_mate, None);
    assert_eq!(moves[2].depth, None);
    assert!(moves[2].pv.is_empty());
    assert!(!second_move_line.lock().unwrap().contains(",'"));
}

fn check_ponder_move_evaluation(
    name: &str,
    before_hit: &str,
    after_hit: &str,
    expected: Option<i32>,
) {
    let port = spawn_mock_tcp_server(move |reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let lines = game_summary_lines("g-ponder-info");
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(writer, &refs);
        assert!(read_line(reader).starts_with("AGREE"));
        write_lines(writer, &["START:g-ponder-info"]);
        assert_eq!(read_line(reader), "+7776FU,'* 41 +7776FU -3334FU");
        write_lines(writer, &["+7776FU,T1", "-3334FU,T1"]);
        let second = read_line(reader);
        let expected_line = match expected {
            Some(score) => format!("+2726FU,'* {score} +2726FU -8384FU"),
            None => "+2726FU".to_owned(),
        };
        assert_eq!(second, expected_line);
        write_lines(writer, &["+2726FU,T1", "#WIN"]);
        let _ = read_line(reader);
    });
    let script = format!(
        r#"#!/usr/bin/env bash
while IFS= read -r line; do
    case "$line" in
        usi) echo usiok ;;
        isready) echo readyok ;;
        'go ponder'*)
            {before_hit}
            ;;
        go*)
            echo 'info depth 4 score cp 41 pv 7g7f 3c3d'
            echo 'bestmove 7g7f ponder 3c3d'
            ;;
        ponderhit)
            {after_hit}
            echo 'bestmove 2g2f'
            ;;
        quit) exit 0 ;;
    esac
done
"#
    );
    let path = common::write_mock_script(name, &script);
    let mut config = mock_config(path, SearchInfoEmitPolicy::EveryLine);
    config.game.ponder = true;
    config.server.floodgate = true;
    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login("alice", "pw").expect("login");
    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: true,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");
    let mut events = Vec::new();
    let mut sink = |event| -> Result<(), SinkError> {
        events.push(event);
        Ok(())
    };
    let outcome = run_game_session_with_events(
        &config,
        &mut conn,
        &mut engine,
        Arc::new(AtomicBool::new(false)),
        &mut sink,
    );
    engine.quit();
    let record = outcome.expect("session ok").record;
    assert_eq!(record.moves.len(), 3);
    assert_eq!(record.moves[0].eval_cp, Some(41));
    assert_eq!(record.moves[0].effective_score(), Some(41));
    assert_eq!(record.moves[2].eval_cp, expected);
    assert_eq!(record.moves[2].eval_mate, None);
    assert_eq!(record.moves[2].effective_score(), expected);
    if expected.is_none() {
        assert!(record.moves[2].pv.is_empty());
        assert_eq!(record.moves[2].depth, None);
    }
    let mut selected = 0;
    let mut sent = 0;
    let mut confirmed = 0;
    for event in &events {
        let search = match event {
            SessionProgress::BestMoveSelected(e) if e.usi_move == "2g2f" => {
                selected += 1;
                &e.search
            }
            SessionProgress::MoveSent(e) if e.usi_move == "2g2f" => {
                sent += 1;
                &e.search
            }
            SessionProgress::MoveConfirmed(e) if e.usi_move == "2g2f" => {
                confirmed += 1;
                &e.search
            }
            _ => continue,
        };
        assert_eq!(search.as_ref().and_then(|s| s.score_cp), expected);
        if expected.is_none() {
            assert!(search.is_none());
        } else {
            assert_eq!(search.as_ref().unwrap().pv, ["2g2f", "8c8d"]);
        }
    }
    assert_eq!((selected, sent, confirmed), (1, 1, 1));
    let out_dir = tempfile_root().join(format!("csa_pv_match_{}_{name}", std::process::id()));
    let path = rshogi_csa_client::jsonl::write_game_jsonl(
        &out_dir,
        &record,
        &config,
        &rshogi_csa_client::GameResult::Win,
    )
    .expect("write JSONL");
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let row = rows.iter().find(|r| r["type"] == "move" && r["ply"] == 3).unwrap();
    match expected {
        Some(score) => assert_eq!(row["eval"]["score_cp"], score),
        None => assert!(row["eval"].is_null()),
    }
    std::fs::remove_dir_all(out_dir).unwrap();
}

#[test]
fn ponderhit_stale_info_has_no_comment_record_or_move_event_evaluation() {
    check_ponder_move_evaluation("stale_before_hit", "echo 'info score cp 81 pv 8c8d'", ":", None);
}

#[test]
fn ponderhit_fresh_info_keeps_comment_record_and_move_event_evaluation() {
    check_ponder_move_evaluation(
        "fresh_after_hit",
        "echo 'info score cp 81 pv 8c8d'",
        "echo 'info score cp 93 pv 2g2f 8c8d'",
        Some(93),
    );
}

// ────────────────────────────────────────────
// resume 経路の棋譜の引き継ぎ
// ────────────────────────────────────────────

#[test]
fn resumed_session_keeps_pre_disconnect_record_and_start_time() {
    let initial = initial_position();
    let retained_summary = GameSummary {
        game_id: "g-resume-record".to_owned(),
        my_color: Color::Black,
        sente_name: "alice".to_owned(),
        gote_name: "bob".to_owned(),
        position: initial.clone(),
        initial_moves: Vec::new(),
        black_time: TimeConfig {
            time_unit_ms: 1000,
            total_time_ms: 600_000,
            byoyomi_ms: 10_000,
            increment_ms: 0,
        },
        white_time: TimeConfig {
            time_unit_ms: 1000,
            total_time_ms: 600_000,
            byoyomi_ms: 10_000,
            increment_ms: 0,
        },
        reconnect_token: Some("tok-xyz".to_owned()),
        entering_king_rule: None,
    };
    let mut retained = GameRecord::new(&retained_summary);
    let original_start_time = retained.start_time;
    let mut current = initial;
    for (csa, usi, side) in [
        ("+2726FU", "2g2f", Color::Black),
        ("-8384FU", "8c8d", Color::White),
    ] {
        let sfen_before = current.to_sfen();
        retained.add_move(csa, 1, None, side);
        retained.add_jsonl_move(JsonlMoveExtra {
            sfen_before,
            move_usi: usi.to_owned(),
            engine_label: if side == Color::Black { "alice" } else { "bob" }.to_owned(),
            elapsed_ms: 10,
            think_limit_ms: 1000,
            seldepth: None,
            nodes: None,
            time_ms: None,
            nps: None,
        });
        current.apply_csa_move(csa).unwrap();
    }
    let resume_lines = game_summary_lines_for_position("g-resume-record", &current);

    let port = spawn_mock_tcp_server(move |reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let line_refs: Vec<&str> = resume_lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        write_lines(
            writer,
            &[
                "BEGIN Reconnect_State",
                "Current_Turn:+",
                "Black_Time_Remaining_Ms:599500",
                "White_Time_Remaining_Ms:599000",
                "END Reconnect_State",
            ],
        );
        let mv = read_line(reader);
        assert!(mv.starts_with("+7776FU"), "expected +7776FU, got: {mv}");
        write_lines(writer, &["+7776FU,T1", "#WIN"]);
        let _ = read_line(reader);
    });

    let engine_path = mock_usi_engine_script();
    let config = mock_config(engine_path, SearchInfoEmitPolicy::Disabled);
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login_reconnect("alice", "pw", "g-resume-record", "tok-xyz")
        .expect("login_reconnect");
    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");
    let outcome = run_resumed_session_with_record(
        &mut conn,
        &mut engine,
        &config,
        shutdown.as_ref(),
        retained,
    )
    .expect("resumed session");
    engine.quit();

    assert_eq!(outcome.outcome.record.start_time, original_start_time);
    assert_eq!(outcome.outcome.record.moves.len(), 3);
    assert_eq!(outcome.outcome.record.jsonl_moves.len(), 3);
    assert_eq!(outcome.outcome.record.moves[0].csa_move, "+2726FU");
    assert_eq!(outcome.outcome.record.moves[1].csa_move, "-8384FU");
    assert_eq!(outcome.outcome.record.moves[2].csa_move, "+7776FU");
    assert_eq!(outcome.status, RecordStatus::Complete);
}

#[test]
fn resumed_session_mismatch_keeps_start_time_and_removes_stale_live_jsonl() {
    let initial = initial_position();
    let retained_summary = GameSummary {
        game_id: "g-resume-fragment".to_owned(),
        my_color: Color::Black,
        sente_name: "alice".to_owned(),
        gote_name: "bob".to_owned(),
        position: initial.clone(),
        initial_moves: Vec::new(),
        black_time: TimeConfig::default(),
        white_time: TimeConfig::default(),
        reconnect_token: Some("tok-xyz".to_owned()),
        entering_king_rule: None,
    };
    let mut retained = GameRecord::new(&retained_summary);
    let original_start_time = retained.start_time;
    retained.add_move("+2726FU", 1, None, Color::Black);
    retained.add_jsonl_move(JsonlMoveExtra {
        sfen_before: initial.to_sfen(),
        move_usi: "2g2f".to_owned(),
        engine_label: "alice".to_owned(),
        elapsed_ms: 10,
        think_limit_ms: 1000,
        seldepth: None,
        nodes: None,
        time_ms: None,
        nps: None,
    });

    let port = spawn_mock_tcp_server(|reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let resume_lines = game_summary_lines("g-resume-fragment");
        let line_refs: Vec<&str> = resume_lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        write_lines(
            writer,
            &[
                "BEGIN Reconnect_State",
                "Current_Turn:+",
                "Black_Time_Remaining_Ms:599500",
                "White_Time_Remaining_Ms:599000",
                "END Reconnect_State",
            ],
        );
        let mv = read_line(reader);
        assert!(mv.starts_with("+7776FU"), "expected +7776FU, got: {mv}");
        write_lines(writer, &["+7776FU,T1", "#WIN"]);
        let _ = read_line(reader);
    });

    let engine_path = mock_usi_engine_script();
    let mut config = mock_config(engine_path, SearchInfoEmitPolicy::Disabled);
    let jsonl_dir =
        tempfile_root().join(format!("csa_resume_fragment_live_jsonl_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&jsonl_dir);
    config.record.jsonl_out = Some(jsonl_dir.clone());
    config.record.live_jsonl = true;
    // 切断前 session が残した通常名 live JSONL を再現する。
    let stale_writer = LiveJsonlWriter::create(&jsonl_dir, &retained, &config).unwrap();
    drop(stale_writer);
    assert_eq!(std::fs::read_dir(&jsonl_dir).unwrap().count(), 1);

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login_reconnect("alice", "pw", "g-resume-fragment", "tok-xyz")
        .expect("login_reconnect");
    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");
    let outcome = run_resumed_session_with_record(
        &mut conn,
        &mut engine,
        &config,
        shutdown.as_ref(),
        retained,
    )
    .expect("resumed session");
    engine.quit();

    assert_eq!(outcome.outcome.record.start_time, original_start_time);
    assert_eq!(outcome.outcome.record.moves.len(), 1);
    let RecordStatus::ReconnectFragment { reason } = &outcome.status else {
        panic!("局面不一致が fragment 扱いになっていません");
    };
    assert!(reason.contains("局面不一致"), "reason={reason}");
    let paths: Vec<_> = std::fs::read_dir(&jsonl_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(paths.len(), 1, "通常名 live JSONL が残っています: {paths:?}");
    let filename = paths[0].file_name().unwrap().to_string_lossy();
    assert!(filename.contains("_reconnect_fragment.jsonl"), "filename={filename}");
    assert!(
        filename.starts_with(&original_start_time.format("%Y%m%d_%H%M%S").to_string()),
        "filename={filename}"
    );
    let _ = std::fs::remove_dir_all(&jsonl_dir);
}

// ────────────────────────────────────────────
// shutdown -> SessionError::Shutdown + Disconnected{Shutdown}
// ────────────────────────────────────────────

#[test]
fn external_shutdown_emits_shutdown_disconnected_and_returns_shutdown_error() {
    let port = spawn_mock_tcp_server(|reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:alice OK"]);
        let lines = game_summary_lines("g-sd");
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(writer, &line_refs);
        let _ = read_line(reader); // AGREE
        write_lines(writer, &["START:g-sd"]);
        // 自分の手を待たずに何も送らない。client 側で shutdown が立つと
        // `%CHUDAN` / `LOGOUT` が来るはず。
        loop {
            let mut buf = String::new();
            match reader.read_line(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let trimmed = buf.trim_end_matches(['\r', '\n']);
                    if trimmed.contains("LOGOUT") {
                        return;
                    }
                }
            }
        }
    });

    let engine_path = mock_usi_engine_script();
    let config = mock_config(engine_path, SearchInfoEmitPolicy::Disabled);
    let shutdown = Arc::new(AtomicBool::new(false));

    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    conn.login("alice", "pw").expect("login");

    let mut engine = common::spawn_engine(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(5),
            stderr_passthrough: false,
        },
    )
    .expect("spawn engine");

    let shutdown_signal = Arc::clone(&shutdown);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        shutdown_signal.store(true, Ordering::SeqCst);
    });

    let mut sink = CapturingSink::default();
    let outcome = run_game_session_with_events(
        &config,
        &mut conn,
        &mut engine,
        Arc::clone(&shutdown),
        &mut sink,
    );

    engine.quit();

    match outcome {
        Err(SessionError::Shutdown) => {}
        other => panic!("expected SessionError::Shutdown, got {other:?}"),
    }
    assert!(sink.events.contains(&"Disconnected:Shutdown"), "events: {:?}", sink.events);
}
