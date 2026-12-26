use super::*;
use crate::book_tree::master_table::{format_master, test_row};
use crate::book_tree::reply_graph::HIRATE_KEY;
use clap::Parser;
use std::{fs, path::Path};
use tempfile::TempDir;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: CloseAlternativesArgs,
}

fn args(dir: &TempDir, extra: &[&str]) -> CloseAlternativesArgs {
    Cli::try_parse_from(
        [
            "close-alternatives",
            "--master",
            dir.path().join("moves.tsv").to_str().unwrap(),
            "--table",
            dir.path().join("table.tsv").to_str().unwrap(),
        ]
        .into_iter()
        .chain(extra.iter().copied()),
    )
    .unwrap()
    .args
}

fn row(key: &str, ply: usize, usi: &str, role: &str, evals: &str, kind: &str) -> Row {
    test_row(&[
        ("key", key.to_owned()),
        ("ply", ply.to_string()),
        ("move", usi.to_owned()),
        ("role", role.to_owned()),
        ("source", "read".to_owned()),
        ("evals", evals.to_owned()),
        ("value_kind", kind.to_owned()),
        ("tier", "wide".to_owned()),
        ("since", "test".to_owned()),
    ])
}

fn write_master(dir: &TempDir, rows: &[Row]) {
    fs::write(dir.path().join("moves.tsv"), format_master(rows)).unwrap();
}

fn table(path: &Path) -> Vec<Vec<String>> {
    let text = fs::read_to_string(path).unwrap();
    assert_eq!(text.lines().next(), Some(HEADER));
    text.lines()
        .skip(1)
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect()
}

#[test]
fn selects_tree_mains_and_close_single_or_unknown_alternatives() {
    let dir = tempfile::tempdir().unwrap();
    let white = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let other = walk::advance(HIRATE_KEY, "2g2f").unwrap();
    write_master(
        &dir,
        &[
            row(HIRATE_KEY, 1, "7g7f", "main", "100", "tree:1"),
            row(HIRATE_KEY, 1, "2g2f", "alt", "70", "single"),
            row(HIRATE_KEY, 1, "5g5f", "alt", "69", "single"),
            row(HIRATE_KEY, 1, "6g6f", "alt", "200", "tree:2"),
            row(HIRATE_KEY, 1, "4g4f", "alt", "100,102", "mean:2"),
            row(HIRATE_KEY, 1, "3g3f", "record", "100", "single"),
            row(HIRATE_KEY, 1, "9g9f", "bench", "", ""),
            row(&white, 2, "3c3d", "main", "-10", "tree:17"),
            row(&white, 2, "8c8d", "bench", "-41,-40", "unknown"),
            row(&white, 2, "4c4d", "alt", "5", "single"),
            row(&other, 2, "3c3d", "main", "100", "single"),
            row(&other, 2, "8c8d", "alt", "100", "single"),
        ],
    );
    run(args(&dir, &[])).unwrap();
    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 3);
    assert_eq!(
        &rows[0][1..],
        [
            "1", "b", "", "", "", "7g7f", "100", "tree:1", "2g2f", "70", "single", "30", "", "b",
            "ramu"
        ]
    );
    assert_eq!(
        &rows[1][1..],
        [
            "2", "w", "", "", "", "3c3d", "10", "tree:17", "4c4d", "-5", "single", "-15", "", "b",
            "opponent"
        ]
    );
    assert_eq!(&rows[2][9..], ["8c8d", "40", "unknown", "30", "", "b", "opponent"]);

    run(args(&dir, &["--side", "w", "--gap", "0"])).unwrap();
    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 1);
    assert_eq!((&*rows[0][2], &*rows[0][9]), ("w", "4c4d"));
}

#[test]
fn table_and_queue_are_deterministic_and_queue_limits_positions() {
    let dir = tempfile::tempdir().unwrap();
    let white = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let other = walk::advance(HIRATE_KEY, "2g2f").unwrap();
    let mut rows = vec![
        row(&white, 2, "3c3d", "main", "0", "tree:1"),
        row(&white, 2, "8c8d", "alt", "0", "single"),
        row(&other, 2, "3c3d", "main", "0", "tree:1"),
        row(&other, 2, "8c8d", "alt", "0", "single"),
        row(HIRATE_KEY, 1, "7g7f", "main", "100", "tree:1"),
        row(HIRATE_KEY, 1, "5g5f", "alt", "80", "single"),
        row(HIRATE_KEY, 1, "2g2f", "alt", "70", "single"),
    ];
    let queue = dir.path().join("queue.jsonl");
    let args_for = |max| args(&dir, &["--enqueue-out", queue.to_str().unwrap(), "--max-rows", max]);
    write_master(&dir, &rows);
    run(args_for("1")).unwrap();
    let initial = fs::read_to_string(&queue).unwrap();
    let tsv = fs::read_to_string(dir.path().join("table.tsv")).unwrap();
    assert_eq!(tsv.lines().count(), 5);
    let ordered = table(&dir.path().join("table.tsv"));
    assert_eq!(ordered[2][0], white.min(other.clone()));
    assert_ne!(ordered[2][0], ordered[3][0]);
    assert_eq!(initial.lines().count(), 1);
    let line: Line = serde_json::from_str(&initial).unwrap();
    assert_eq!(line.id, "ca_1_eb5bc2ef917ec96f_b");
    assert_eq!(line.root, format!("sfen {HIRATE_KEY} 1"));
    assert_eq!(line.own, "b");
    assert_eq!((line.depth, line.priority), (3, 50));
    assert_eq!(
        serde_json::to_value(&line.opts).unwrap(),
        serde_json::json!({"opp_n": 3, "extra": ["5g5f", "2g2f"]})
    );
    let memo = line.memo.unwrap();
    assert!(memo.contains("ramu=b、mover=ramu"));
    assert!(memo.contains("2g2f +70 (差 +30 cp)") && memo.contains("5g5f +80 (差 +20 cp)"));

    rows.reverse();
    write_master(&dir, &rows);
    run(args_for("1")).unwrap();
    assert_eq!(fs::read_to_string(&queue).unwrap(), initial);
    assert_eq!(fs::read_to_string(dir.path().join("table.tsv")).unwrap(), tsv);
    run(args_for("2")).unwrap();
    let queue = fs::read_to_string(&queue).unwrap();
    assert!(queue.starts_with(&initial));
    let second: Line = serde_json::from_str(queue.lines().nth(1).unwrap()).unwrap();
    assert_eq!(second.own, "b");
    assert_eq!(second.opts.extra.unwrap(), ["8c8d"]);
    assert!(second.memo.unwrap().contains("ramu=b、mover=opponent"));
}

#[test]
fn rejects_paths_that_alias_inputs_or_each_other() {
    let dir = tempfile::tempdir().unwrap();
    write_master(&dir, &[]);
    for path in ["moves.tsv", "table.tsv"] {
        let path = dir.path().join(path);
        let result = run(args(&dir, &["--enqueue-out", path.to_str().unwrap()]));
        assert!(result.unwrap_err().to_string().contains("同じです"));
    }
}

#[test]
fn inherits_through_main_and_alt_and_keeps_the_largest_anchor_weight() {
    let dir = tempfile::tempdir().unwrap();
    let low = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let high = walk::advance(HIRATE_KEY, "2g2f").unwrap();
    let low_out = walk::advance(&low, "3c3d").unwrap();
    let high_out = walk::advance(&high, "3c3d").unwrap();
    let merged = walk::advance(&high_out, "7g7f").unwrap();
    assert_eq!(walk::advance(&low_out, "2g2f").unwrap(), merged);
    let main_child = walk::advance(&high_out, "5g5f").unwrap();
    let bench_child = walk::advance(&high_out, "6g6f").unwrap();
    let record_child = walk::advance(&high_out, "4g4f").unwrap();
    let mut rows = vec![
        row(HIRATE_KEY, 1, "7g7f", "main", "0", "single"),
        row(HIRATE_KEY, 1, "2g2f", "alt", "0", "single"),
        row(&low, 2, "3c3d", "main", "0", "tree:1"),
        row(&low, 2, "8c8d", "alt", "0", "single"),
        row(&high, 2, "3c3d", "main", "0", "single"),
        row(&low_out, 3, "2g2f", "main", "0", "single"),
        row(&high_out, 3, "5g5f", "main", "0", "single"),
        row(&high_out, 3, "7g7f", "alt", "0", "single"),
        row(&high_out, 3, "6g6f", "bench", "0", "single"),
        row(&high_out, 3, "4g4f", "record", "0", "single"),
    ];
    for key in [&merged, &main_child, &bench_child, &record_child] {
        rows.push(row(key, 4, "8c8d", "main", "0", "tree:1"));
        rows.push(row(key, 4, "4c4d", "alt", "0", "single"));
    }
    write_master(&dir, &rows);
    let freq = dir.path().join("freq.db");
    fs::write(
        &freq,
        format!(
            "{}\nsfen {HIRATE_KEY} 1\n7g7f none 0 1 3\n2g2f none 0 1 9\n",
            crate::book_db::BOOK_HEADER
        ),
    )
    .unwrap();
    let queue = dir.path().join("queue.jsonl");
    run(args(
        &dir,
        &[
            "--opp-freq",
            freq.to_str().unwrap(),
            "--side",
            "w",
            "--ramu",
            "w",
            "--enqueue-out",
            queue.to_str().unwrap(),
        ],
    ))
    .unwrap();

    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 3);
    let find = |key: &str| rows.iter().find(|r| r[0] == key).unwrap();
    assert_eq!(&find(&low)[3..6], ["0.25", "walk", "2"]);
    assert_eq!(&find(&merged)[3..6], ["0.75", "inherited", "3"]);
    assert_eq!(find(&merged)[13], "2g2f 3c3d 7g7f");
    assert_eq!(&find(&main_child)[3..6], ["0.75", "inherited", "3"]);
    assert_eq!(find(&main_child)[13], "2g2f 3c3d 5g5f");
    let queue = fs::read_to_string(queue).unwrap();
    assert!(queue.contains("weight_source=inherited, anchor_ply=3"));
    assert!(queue.contains("weight_source=walk, anchor_ply=2"));
}
