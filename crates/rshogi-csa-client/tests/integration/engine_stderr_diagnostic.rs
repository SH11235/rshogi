//! USI engine の子プロセスが対局中に死んだときの error と、drop 時の子孫プロセスの後始末を
//! mock engine (bash) で検証する。

#![cfg(unix)]

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

use rshogi_csa_client::engine::SpawnOptions;
use rshogi_csa_client::event::Event;

use crate::common;
use common::{spawn_engine, write_mock_script};

fn spawn_opts() -> SpawnOptions {
    SpawnOptions {
        ponder: false,
        startup_timeout: Duration::from_secs(5),
        stderr_passthrough: false,
    }
}

#[test]
fn dying_engine_during_go_includes_stderr_tail() {
    // 行順固定でなくコマンド駆動で応答する (isready の回数や順序に依存しない)。
    let script = r#"#!/usr/bin/env bash
while IFS= read -r line; do
    case "$line" in
        usi)
            echo "id name mock"
            echo "usiok"
            ;;
        isready)
            echo "readyok"
            ;;
        go*)
            printf 'info string about to die\n' >&2
            exec 2>&-
            exit 1
            ;;
    esac
done
"#;
    let path = write_mock_script("dying_during_go", script);
    let opts: HashMap<String, toml::Value> = HashMap::new();
    let mut engine = spawn_engine(&path, &opts, spawn_opts()).expect("初回 handshake は成功");
    engine.new_game().expect("new_game は成功");
    let shutdown = AtomicBool::new(false);
    let (_tx, server_rx) = mpsc::channel::<Event>();
    let err = match engine.go(
        "position startpos",
        "go btime 1000 wtime 1000 byoyomi 100",
        &shutdown,
        &server_rx,
    ) {
        Ok(_) => panic!("go の応答前に engine が死亡 → error が期待される"),
        Err(e) => e,
    };
    let msg = format!("{err:#}");
    assert!(msg.contains("エンジンプロセスが終了しました"), "{msg}");
    assert!(
        msg.contains("info string about to die"),
        "stderr 末尾の `info string about to die` が含まれるはず: {msg}"
    );
}

/// engine だけを kill すると、孫が継承した stderr fd が残って stderr reader thread が EOF を
/// 観測できない。drop がプロセスグループごと kill することを `/proc` で確かめる。
#[cfg(target_os = "linux")]
#[test]
fn descendant_process_killed_via_killpg_on_drop() {
    use std::time::Instant;

    // tmpfile に孫 pid を書く同期チャネル。test 側は read で「孫が起動したか」を待つ。
    static PID_FILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid_file = std::env::temp_dir().join(format!(
        "csa_client_grandchild_pid_{}_{}.txt",
        std::process::id(),
        PID_FILE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
    ));
    // 既存 file が残っていれば除去 (sequence 衝突の hedge)。
    let _ = std::fs::remove_file(&pid_file);

    // mock USI engine: fork して sleep の孫を background 起動。
    // - 孫は stderr を継承 (`exec 2>&-` を孫側で呼ばない)。
    // - 孫 pid を pid_file へ書き出し、親側 handshake を完了させた上で `read` で待機。
    // - 親 (engine) が SIGKILL されたら孫は孤児化、killpg なら孫も SIGKILL。
    let script = format!(
        r#"#!/usr/bin/env bash
# 孫プロセスを background で fork。stderr は継承 (close しない)。
( exec sleep 60 ) &
GRANDCHILD_PID=$!
printf '%s\n' "$GRANDCHILD_PID" > {pid_file}
read line  # usi
echo "id name mock_grandchild"
echo "usiok"
read line  # isready
echo "readyok"
# 親はこのまま read で待機。Drop で SIGKILL されるのを待つ。
read line
"#,
        pid_file = pid_file.display(),
    );
    let path = write_mock_script("grandchild_killpg", &script);
    let opts: HashMap<String, toml::Value> = HashMap::new();
    let engine = spawn_engine(&path, &opts, spawn_opts()).expect("初回 handshake は成功する想定");
    let parent_pid = engine.child_pid_for_test();

    // 孫 pid が pid_file に書かれるまで待つ (最大 2 秒)。
    let grandchild_pid = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(s) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = s.trim().parse::<i32>()
            {
                break pid;
            }
            if Instant::now() >= deadline {
                panic!("孫プロセス pid が {pid_file:?} に書かれませんでした");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    // 孫の pgid が parent_pid と一致することを /proc/<pid>/stat から確認。
    // /proc/<pid>/stat の format: pid (comm) state ppid pgrp ...
    // comm にはスペースが含まれ得るため、最後の `)` で分割してから token 化する。
    let stat = std::fs::read_to_string(format!("/proc/{grandchild_pid}/stat"))
        .expect("/proc/<pid>/stat 読み取りに失敗");
    let after_comm =
        stat.rsplit_once(')').expect("stat に ')' がない (format 不正)").1.trim_start();
    let mut tokens = after_comm.split_whitespace();
    let _state = tokens.next().expect("state token");
    let _ppid = tokens.next().expect("ppid token");
    let pgrp: i32 = tokens.next().expect("pgrp token").parse().expect("pgrp parse");
    assert_eq!(
        pgrp, parent_pid as i32,
        "孫 pgid は parent (engine) pid と一致しているはず (setpgid 検証)"
    );

    // drop でプロセスツリー kill。
    drop(engine);

    // 孫 pid が消滅または zombie 状態 (Z) になるのを 2 秒 polling で確認。
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut ok = false;
    while Instant::now() < deadline {
        match std::fs::read_to_string(format!("/proc/{grandchild_pid}/stat")) {
            Err(_) => {
                ok = true;
                break;
            }
            Ok(stat) => {
                let after_comm = stat.rsplit_once(')').map(|s| s.1.trim_start()).unwrap_or("");
                let state = after_comm.split_whitespace().next().unwrap_or("");
                if state == "Z" {
                    ok = true;
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ok, "孫プロセス {grandchild_pid} は drop 後 2 秒以内に kill されるはず");

    // tmp file 掃除 (best-effort)。
    let _ = std::fs::remove_file(&pid_file);
}
