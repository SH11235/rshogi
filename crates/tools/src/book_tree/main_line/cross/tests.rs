use super::super::super::master_table::{Row, format_master};
use super::*;
use std::os::unix::fs::PermissionsExt as _;

const AFTER_7G7F: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w -";

/// `go` に `reply` の行を返す USI エンジン。`marker` があれば、その名前のファイルを作る最初の 1 回だけ異常終了する。
fn engine_with(dir: &Path, name: &str, reply: &str, crash_once: bool) -> PathBuf {
    let path = dir.join(name);
    let marker = dir.join(format!("{name}.crashed"));
    let crash = if crash_once {
        format!(
            "if [ ! -e '{}' ]; then touch '{}'; exit 1; fi; ",
            marker.display(),
            marker.display()
        )
    } else {
        String::new()
    };
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in\n    usi) echo 'id name fake'; echo usiok;;\n    isready) echo readyok;;\n    go*) {crash}printf '%s\\n' {reply}; echo 'bestmove 1g1f';;\n    quit) exit 0;;\n  esac\ndone\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// どの局面でも手番の側から見て -300 と答える USI エンジン。
fn fake_engine(dir: &Path) -> PathBuf {
    engine_with(dir, "engine.sh", "'info depth 7 nodes 1234 score cp -300 pv 1g1f'", false)
}

fn row(key: &str, ply: u32, mv: &str, evals: &str) -> Row {
    Row::from_fields(&[
        ("key", key.into()),
        ("ply", ply.to_string()),
        ("move", mv.into()),
        ("role", "main".into()),
        ("evals", evals.into()),
        ("cond", "unknown".into()),
        ("value_kind", "single".into()),
    ])
}

fn args(dir: &Path) -> CrossReadArgs {
    CrossReadArgs {
        master: dir.join("moves.tsv"),
        schema: None,
        positions: dir.join("positions.tsv"),
        engine: fake_engine(dir),
        engine_options: vec![],
        along_moves: false,
        go: "nodes 1000".into(),
        hash: 16,
        parallel: 2,
        timeout_secs: 60,
        gap: 150,
        table: dir.join("table.tsv"),
        enqueue_out: Some(dir.join("queue.jsonl")),
        tag: Some("cross".into()),
        priority: Some(40),
        depth: 6,
        opp_n: None,
        stop: None,
        rounds: None,
        draw_black: None,
        draw_white: None,
    }
}

#[test]
fn flags_positions_where_the_other_engine_reads_the_mover_much_worse() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("moves.tsv"),
        format_master(&[
            row(HIRATE_KEY, 1, "7g7f", "50"),
            row(AFTER_7G7F, 2, "3c3d", "-400"),
        ]),
    )
    .unwrap();
    let missing = "4k4/9/9/9/9/9/9/9/4K4 b -";
    std::fs::write(
        dir.path().join("positions.tsv"),
        format!("ply\tkey\tmove\n0\t{HIRATE_KEY}\t7g7f\n1\t{AFTER_7G7F}\t3c3d\n2\t{missing}\t\n0\t{HIRATE_KEY}\t7g7f\n"),
    )
    .unwrap();
    run(args(dir.path())).unwrap();
    let table = std::fs::read_to_string(dir.path().join("table.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = table.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 3);
    // 先手番: main +50 に対して -300 なので 350 低い。後手番: 手番の側から見て -400 と -300 で 100 高い。
    assert_eq!(
        rows[1][..],
        [
            HIRATE_KEY, "1", "b", "7g7f", "50", "single", "-300", "1g1f", "7", "1234", "350", "1",
            ""
        ]
    );
    assert_eq!(
        rows[2][..],
        [
            AFTER_7G7F, "2", "w", "3c3d", "400", "single", "300", "1g1f", "7", "1234", "-100", "",
            ""
        ]
    );
    let queue: Vec<Line> = std::fs::read_to_string(dir.path().join("queue.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(queue.len(), 1);
    assert_eq!((queue[0].own.as_str(), queue[0].priority, queue[0].depth), ("b", 40, 6));
    assert_eq!(queue[0].root, format!("sfen {HIRATE_KEY} 1"));
}

#[test]
fn gap_must_be_positive_and_the_key_column_is_required() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("moves.tsv"),
        format_master(&[row(HIRATE_KEY, 1, "7g7f", "50")]),
    )
    .unwrap();
    std::fs::write(dir.path().join("positions.tsv"), format!("sfen\n{HIRATE_KEY}\n")).unwrap();
    assert!(run(args(dir.path())).is_err());
    let mut bad = args(dir.path());
    bad.gap = 0;
    assert!(run(bad).is_err());
}

#[test]
fn along_moves_reads_every_position_on_the_walked_line() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("moves.tsv"),
        format_master(&[
            row(HIRATE_KEY, 1, "7g7f", "50"),
            row(AFTER_7G7F, 2, "3c3d", "-400"),
        ]),
    )
    .unwrap();
    let end = "lnsgkgsnl/1r5b1/pppppp1pp/6p2/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL b -";
    std::fs::write(
        dir.path().join("positions.tsv"),
        format!("side\tkey\tmoves\nb\t{end}\t7g7f 3c3d\n"),
    )
    .unwrap();
    let mut a = args(dir.path());
    a.along_moves = true;
    a.enqueue_out = None;
    run(a).unwrap();
    let table = std::fs::read_to_string(dir.path().join("table.tsv")).unwrap();
    let keys: Vec<&str> = table.lines().skip(1).map(|l| l.split('\t').next().unwrap()).collect();
    assert_eq!(keys, [HIRATE_KEY, AFTER_7G7F]);
}

fn two_positions(dir: &Path) {
    std::fs::write(
        dir.join("moves.tsv"),
        format_master(&[
            row(HIRATE_KEY, 1, "7g7f", "50"),
            row(AFTER_7G7F, 2, "3c3d", "-400"),
        ]),
    )
    .unwrap();
    std::fs::write(dir.join("positions.tsv"), format!("key\n{HIRATE_KEY}\n{AFTER_7G7F}\n"))
        .unwrap();
}

fn table_rows(dir: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(dir.join("table.tsv"))
        .unwrap()
        .lines()
        .skip(1)
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect()
}

#[test]
fn a_bound_value_falls_back_to_the_last_exact_value_and_mates_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    two_positions(dir.path());
    let mut a = args(dir.path());
    a.engine = engine_with(
        dir.path(),
        "bound.sh",
        "'info depth 6 nodes 10 score cp 120 pv 1g1f' 'info depth 7 nodes 20 score cp 900 lowerbound pv 1g1f'",
        false,
    );
    a.enqueue_out = None;
    run(a).unwrap();
    assert_eq!(table_rows(dir.path())[0][6], "120");

    let mut b = args(dir.path());
    b.engine =
        engine_with(dir.path(), "mate.sh", "'info depth 9 nodes 30 score mate 5 pv 1g1f'", false);
    b.enqueue_out = None;
    run(b).unwrap();
    let rows = table_rows(dir.path());
    assert_eq!((rows[0][6].as_str(), rows[1][6].as_str()), ("29995", "-29995"));
}

#[test]
fn a_failed_read_is_kept_as_an_error_row_and_the_engine_is_restarted() {
    let dir = tempfile::tempdir().unwrap();
    two_positions(dir.path());
    let mut a = args(dir.path());
    a.parallel = 1;
    a.engine = engine_with(
        dir.path(),
        "crash.sh",
        "'info depth 7 nodes 1234 score cp -300 pv 1g1f'",
        true,
    );
    a.enqueue_out = None;
    run(a).unwrap();
    let rows = table_rows(dir.path());
    assert_eq!(rows.len(), 2);
    assert!(!rows[0][12].is_empty());
    assert_eq!((rows[0][6].as_str(), rows[0][11].as_str()), ("", ""));
    assert_eq!((rows[1][6].as_str(), rows[1][12].as_str()), ("300", ""));
}

#[test]
fn rows_without_ply_are_skipped_and_thread_options_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut no_ply = row(HIRATE_KEY, 1, "7g7f", "50");
    no_ply.set("ply", String::new());
    std::fs::write(
        dir.path().join("moves.tsv"),
        format_master(&[no_ply, row(AFTER_7G7F, 2, "3c3d", "-400")]),
    )
    .unwrap();
    std::fs::write(dir.path().join("positions.tsv"), format!("key\n{HIRATE_KEY}\n{AFTER_7G7F}\n"))
        .unwrap();
    let mut a = args(dir.path());
    a.enqueue_out = None;
    run(a).unwrap();
    let rows = table_rows(dir.path());
    assert_eq!((rows.len(), rows[0][0].as_str()), (1, AFTER_7G7F));
    let mut bad = args(dir.path());
    bad.engine_options = vec!["Threads=4".into()];
    assert!(run(bad).is_err());
}
