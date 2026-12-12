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
fn frequency_weights_rank_positions_and_preserve_the_arrival_move() {
    let dir = tempfile::tempdir().unwrap();
    let preferred = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let common = walk::advance(HIRATE_KEY, "2g2f").unwrap();
    let missing = walk::advance(HIRATE_KEY, "5g5f").unwrap();
    write_master(
        &dir,
        &[
            row(HIRATE_KEY, 1, "7g7f", "main", "100", "tree:1"),
            row(HIRATE_KEY, 1, "2g2f", "alt", "99", "single"),
            row(HIRATE_KEY, 1, "5g5f", "alt", "0", "single"),
            row(&preferred, 2, "3c3d", "main", "0", "tree:2"),
            row(&preferred, 2, "8c8d", "alt", "-20", "single"),
            row(&common, 2, "8c8d", "main", "0", "tree:1"),
            row(&common, 2, "3c3d", "bench", "-10", "single"),
            row(&missing, 2, "3c3d", "main", "0", "tree:1"),
            row(&missing, 2, "8c8d", "alt", "-40", "single"),
            row(&missing, 2, "4c4d", "alt", "0", "single"),
        ],
    );
    let freq = dir.path().join("freq.db");
    fs::write(
        &freq,
        format!(
            "{}\nsfen {HIRATE_KEY} 1\n7g7f none 0 1 3\n2g2f none 0 1 9\n5g5f none 0 1 2\n",
            crate::book_db::BOOK_HEADER
        ),
    )
    .unwrap();
    let freq = freq.to_str().unwrap();
    run(args(&dir, &["--opp-freq", freq, "--weight-floor", "0"])).unwrap();
    let path = dir.path().join("table.tsv");
    let rows = table(&path);
    assert_eq!(rows.len(), 4);
    assert_eq!((&*rows[0][0], &*rows[0][3], &*rows[0][13]), (HIRATE_KEY, "1", ""));
    assert_eq!(&rows[0][14..], ["b", "ramu"]);
    let preferred_row = rows.iter().find(|r| r[0] == preferred).unwrap();
    assert_eq!((&*preferred_row[3], &*preferred_row[13]), ("1", "7g7f"));
    assert_eq!(&preferred_row[14..], ["b", "opponent"]);
    assert_eq!(
        (&*rows[2][0], &*rows[2][3], &*rows[2][13]),
        (&*common, &(9.0_f64 / 14.0).to_string()[..], "2g2f")
    );
    assert_eq!(&rows[2][14..], ["w", "ramu"]);
    assert_eq!(rows[3][0], missing);
    assert!((rows[3][3].parse::<f64>().unwrap() - 2.0 / 14.0).abs() < 1e-12);
    assert_eq!(&rows[3][4..6], ["inherited", "1"]);

    run(args(&dir, &["--opp-freq", freq, "--ramu", "w", "--side", "w"])).unwrap();
    let rows = table(&path);
    assert_eq!(rows.len(), 3);
    let preferred_row = rows.iter().find(|r| r[0] == preferred).unwrap();
    assert_eq!(
        &preferred_row[3..6],
        [
            (3.0_f64 / 14.0).to_string(),
            "walk".to_owned(),
            "2".to_owned()
        ]
    );

    run(args(&dir, &["--opp-freq", freq, "--side", "w", "--mover", "ramu"])).unwrap();
    let rows = table(&path);
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r[14..] == ["w", "ramu"]));
    assert!(rows.iter().any(|r| r[0] == common));
    assert!(rows.iter().any(|r| r[0] == preferred));

    run(args(&dir, &["--opp-freq", freq, "--mover", "opponent"])).unwrap();
    let rows = table(&path);
    assert_eq!(rows.len(), 2);
    let root = rows.iter().find(|r| r[0] == HIRATE_KEY).unwrap();
    assert_eq!(&root[14..], ["w", "opponent"]);
    let preferred_row = rows.iter().find(|r| r[0] == preferred).unwrap();
    assert_eq!(&preferred_row[14..], ["b", "opponent"]);
}

#[test]
fn mover_filters_each_ramu_side_before_equal_weight_selection() {
    let dir = tempfile::tempdir().unwrap();
    let white = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    write_master(
        &dir,
        &[
            row(HIRATE_KEY, 1, "7g7f", "main", "0", "single"),
            row(&white, 2, "3c3d", "main", "0", "tree:1"),
            row(&white, 2, "8c8d", "alt", "0", "single"),
        ],
    );
    let freq = dir.path().join("freq.db");
    fs::write(
        &freq,
        format!("{}\nsfen {HIRATE_KEY} 1\n7g7f none 0 1 3\n", crate::book_db::BOOK_HEADER),
    )
    .unwrap();
    for source in [vec![], vec!["--opp-freq", freq.to_str().unwrap()]] {
        for (mover, expected) in [
            ("both", ["b", "opponent"]),
            ("ramu", ["w", "ramu"]),
            ("opponent", ["b", "opponent"]),
        ] {
            let mut extra = source.clone();
            extra.extend(["--mover", mover]);
            run(args(&dir, &extra)).unwrap();
            let rows = table(&dir.path().join("table.tsv"));
            assert_eq!(rows.len(), 1);
            assert_eq!(&rows[0][14..], expected);
            if !source.is_empty() {
                assert_eq!(&rows[0][3..6], ["1", "walk", "2"]);
                assert_eq!(rows[0][13], "7g7f");
            }
        }
    }
}

#[test]
fn unfollowed_opponent_main_and_alt_inherit_from_a_partial_walk() {
    let dir = tempfile::tempdir().unwrap();
    let parent = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let replies = [("3c3d", "main"), ("8c8d", "alt"), ("4c4d", "alt")];
    let mut rows = vec![row(HIRATE_KEY, 1, "7g7f", "main", "0", "single")];
    let mut ends = Vec::new();
    for (reply, role) in replies {
        rows.push(row(&parent, 2, reply, role, "0", "single"));
        let child = walk::advance(&parent, reply).unwrap();
        rows.push(row(&child, 3, "2g2f", "main", "0", "single"));
        let end = walk::advance(&child, "2g2f").unwrap();
        rows.push(row(&end, 4, "5c5d", "main", "0", "tree:1"));
        rows.push(row(&end, 4, "1c1d", "bench", "0", "single"));
        ends.push(end);
    }
    let below_followed_reply = walk::advance(&ends[2], "5c5d").unwrap();
    rows.push(row(&below_followed_reply, 5, "2f2e", "main", "0", "tree:1"));
    rows.push(row(&below_followed_reply, 5, "1g1f", "bench", "0", "single"));
    write_master(&dir, &rows);
    let freq = dir.path().join("freq.db");
    fs::write(
        &freq,
        format!(
            "{}\nsfen {parent} 2\n3c3d none 0 1 2\n8c8d none 0 1 1\n4c4d none 0 1 9\n",
            crate::book_db::BOOK_HEADER
        ),
    )
    .unwrap();
    run(args(&dir, &["--opp-freq", freq.to_str().unwrap(), "--ramu", "b"])).unwrap();
    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][0], ends[2]);
    for ((reply, _), end) in replies.into_iter().zip(ends) {
        let row = rows.iter().find(|r| r[0] == end).unwrap();
        if reply == "4c4d" {
            assert_eq!(&row[3..6], ["0.75", "walk", "4"]);
        } else {
            assert_eq!(&row[3..6], ["0.25", "inherited", "2"]);
        }
        assert_eq!(row[13], format!("7g7f {reply} 2g2f"));
    }
    let row = rows.iter().find(|r| r[0] == below_followed_reply).unwrap();
    assert_eq!(&row[3..6], ["0.75", "inherited", "4"]);
    assert_eq!(row[13], "7g7f 4c4d 2g2f 5c5d");
}

#[test]
fn alt_outside_frequency_db_only_inherits_the_rare_weight() {
    let dir = tempfile::tempdir().unwrap();
    let white = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let parent = walk::advance(&white, "3c3d").unwrap();
    let replies = [("2g2f", "main"), ("5g5f", "alt"), ("4g4f", "alt")];
    let mut master = vec![row(&white, 2, "3c3d", "main", "0", "single")];
    let children = replies.map(|(reply, role)| {
        master.push(row(&parent, 3, reply, role, "0", "single"));
        let child = walk::advance(&parent, reply).unwrap();
        master.push(row(&child, 4, "8c8d", "main", "0", "tree:1"));
        master.push(row(&child, 4, "1c1d", "alt", "0", "single"));
        child
    });
    write_master(&dir, &master);
    let freq = dir.path().join("freq.db");
    let table_path = dir.path().join("table.tsv");
    let extra = [
        "--opp-freq",
        freq.to_str().unwrap(),
        "--ramu",
        "w",
        "--weight-floor",
        "0",
    ];
    let write_freq = |rare_move: &str| {
        let mut blocks = [
            (HIRATE_KEY, format!("sfen {HIRATE_KEY} 1\n7g7f none 0 1 50\n2g2f none 0 1 50\n")),
            (
                parent.as_str(),
                format!("sfen {parent} 3\n2g2f none 0 1 60\n5g5f none 0 1 39\n{rare_move}"),
            ),
        ];
        blocks.sort_unstable_by_key(|(key, _)| *key);
        fs::write(
            &freq,
            format!("{}\n{}{}", crate::book_db::BOOK_HEADER, blocks[0].1, blocks[1].1),
        )
        .unwrap();
    };

    write_freq("1g1f none 0 1 1\n");
    run(args(&dir, &extra)).unwrap();
    let rows = table(&table_path);
    assert_eq!(
        rows.iter().map(|row| &row[0]).collect::<Vec<_>>(),
        children.iter().collect::<Vec<_>>()
    );
    assert_eq!(&rows[0][3..6], ["0.3", "walk", "4"]);
    assert_eq!(&rows[1][3..6], ["0.195", "walk", "4"]);
    assert!((rows[2][3].parse::<f64>().unwrap() - 0.005).abs() < 1e-12);
    assert_eq!(&rows[2][4..6], ["inherited", "3"]);

    write_freq("");
    run(args(&dir, &extra)).unwrap();
    let rows = table(&table_path);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], children[0]);
    assert_eq!(rows[1][0], children[1]);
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

#[test]
fn inherited_cycle_terminates_and_only_truncation_reports_to_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows = vec![row(HIRATE_KEY, 1, "7g7f", "main", "0", "single")];
    let first = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let mut key = first.clone();
    for (ply, mv) in (2..).zip(["5a5b", "5i5h", "5b5a", "5h5i"]) {
        rows.push(row(&key, ply, mv, "main", "0", "single"));
        key = walk::advance(&key, mv).unwrap();
    }
    assert_eq!(key, first);
    write_master(&dir, &rows);
    let args = args(&dir, &[]);
    assert_eq!(args.max_visits, 10_000_000);
    let schema = Schema::load(None).unwrap();
    let mut master = MasterIndex::open(&args.master, &schema).unwrap();
    for limit in [4, 5] {
        let mut sources = walk::Sources {
            freq: None,
            book: None,
        };
        let mut budget = VisitBudget {
            remaining: limit,
            truncated: false,
        };
        let mut reach =
            ReachIndex::build(&mut master, &args, &mut sources, "w", &mut budget).unwrap();
        assert_eq!(budget.remaining, 0);
        let (ply, weight) = reach.get(&first, None).unwrap().unwrap();
        assert_eq!(reach.path(&first, ply, weight).unwrap(), "7g7f");
        let mut stderr = Vec::new();
        budget.report(&mut stderr).unwrap();
        if limit == 4 {
            assert_eq!(
                String::from_utf8(stderr).unwrap(),
                "close-alternatives: --max-visits の上限で打ち切りました\n"
            );
        } else {
            assert!(stderr.is_empty());
        }
    }
}

#[test]
fn filters_promotion_twins_and_shallow_positions() {
    let dir = tempfile::tempdir().unwrap();
    let white = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let white = walk::advance(&walk::advance(&white, "3c3d").unwrap(), "2g2f").unwrap();
    write_master(
        &dir,
        &[
            row(HIRATE_KEY, 1, "7g7f", "main", "0", "tree:1"),
            row(HIRATE_KEY, 1, "2g2f", "alt", "0", "single"),
            row(&white, 4, "2b7g+", "main", "0", "tree:1"),
            row(&white, 4, "2b7g", "alt", "0", "single"),
            row(&white, 4, "8c8d", "bench", "0", "single"),
        ],
    );
    let path = dir.path().join("table.tsv");
    run(args(&dir, &[])).unwrap();
    let rows = table(&path);
    assert_eq!(rows.len(), 2);
    assert_eq!(&rows[1][9], "8c8d");

    run(args(&dir, &["--min-ply", "4"])).unwrap();
    let rows = table(&path);
    assert_eq!(rows.len(), 1);
    assert_eq!(&rows[0][1], "4");
    run(args(&dir, &["--min-ply", "5"])).unwrap();
    assert!(table(&path).is_empty());
}

#[test]
fn drops_only_the_unpromoted_bishop_rook_and_pawn_twins() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows = Vec::new();
    for (ranks, usi) in [
        ("4B4/9", "5d6c"),
        ("4R4/9", "5d5c"),
        ("4P4/9", "5d5c"),
        ("4S4/9", "5d6c"),
        ("9/4N4", "5e6c"),
        ("4L4/9", "5d5c"),
    ] {
        let key = format!("k8/9/9/{ranks}/9/9/9/4K4 b -");
        rows.push(row(&key, 5, &format!("{usi}+"), "main", "0", "tree:1"));
        rows.push(row(&key, 5, usi, "alt", "0", "single"));
    }
    let key = "k8/9/9/5R3/9/9/9/9/4K4 b -";
    rows.push(row(key, 5, "4d4c", "main", "0", "tree:1"));
    rows.push(row(key, 5, "4d4c+", "alt", "0", "single"));
    write_master(&dir, &rows);
    run(args(&dir, &[])).unwrap();
    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 4);
    for (piece, usi) in [('S', "5d6c"), ('N', "5e6c"), ('L', "5d5c"), ('R', "4d4c+")] {
        assert!(rows.iter().any(|r| r[0].contains(piece) && r[9] == usi));
    }
}

#[test]
fn own_alternatives_are_not_inherited_from_an_opponent_frontier() {
    let dir = tempfile::tempdir().unwrap();
    let anchor = walk::advance(HIRATE_KEY, "7g7f").unwrap();
    let own_turn = walk::advance(&anchor, "3c3d").unwrap();
    let main_child = walk::advance(&own_turn, "2g2f").unwrap();
    let alt_child = walk::advance(&own_turn, "5g5f").unwrap();
    let mut rows = vec![
        row(HIRATE_KEY, 1, "7g7f", "main", "0", "single"),
        row(&anchor, 2, "3c3d", "alt", "0", "single"),
        row(&own_turn, 3, "2g2f", "main", "0", "single"),
        row(&own_turn, 3, "5g5f", "alt", "0", "single"),
    ];
    for key in [&main_child, &alt_child] {
        rows.push(row(key, 4, "8c8d", "main", "0", "tree:1"));
        rows.push(row(key, 4, "4c4d", "alt", "0", "single"));
    }
    write_master(&dir, &rows);
    let freq = dir.path().join("freq.db");
    fs::write(&freq, format!("{}\n", crate::book_db::BOOK_HEADER)).unwrap();
    run(args(&dir, &["--opp-freq", freq.to_str().unwrap(), "--ramu", "b"])).unwrap();
    let rows = table(&dir.path().join("table.tsv"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], main_child);
    assert_eq!(&rows[0][3..6], ["1", "inherited", "2"]);
}

#[test]
fn queue_extra_keeps_eight_legal_alternatives_by_gap_then_usi() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows = vec![row(HIRATE_KEY, 1, "7g7f", "main", "0", "tree:1")];
    let alternatives = [
        ("1a1b", "40"),
        ("1g1f", "-30"),
        ("2g2f", "0"),
        ("3g3f", "0"),
        ("4g4f", "0"),
        ("5g5f", "0"),
        ("6g6f", "0"),
        ("8g8f", "0"),
        ("9g9f", "10"),
        ("2h1h", "0"),
    ];
    rows.extend(alternatives.map(|(mv, value)| row(HIRATE_KEY, 1, mv, "alt", value, "single")));
    write_master(&dir, &rows);
    let queue = dir.path().join("queue.jsonl");
    for ramu in ["b", "w"] {
        run(args(
            &dir,
            &[
                "--enqueue-out",
                queue.to_str().unwrap(),
                "--ramu",
                ramu,
                "--opp-n",
                "1",
            ],
        ))
        .unwrap();
        let line: Line = serde_json::from_str(&fs::read_to_string(&queue).unwrap()).unwrap();
        line.check().unwrap();
        assert_eq!(line.own, ramu);
        assert_eq!(line.opts.opp_n, Some(1));
        assert_eq!(
            line.opts.extra.unwrap(),
            [
                "9g9f", "2g2f", "2h1h", "3g3f", "4g4f", "5g5f", "6g6f", "8g8f"
            ]
        );
    }
    assert_eq!(table(&dir.path().join("table.tsv")).len(), 10);
}

#[test]
fn an_unread_join_main_is_not_a_tree_main() {
    let dir = tempfile::tempdir().unwrap();
    let mut main = row(HIRATE_KEY, 1, "7g7f", "main", "100", "tree:1");
    main.set("note", format!("t: {} alt", crate::book_tree::master_table::JOIN_NOTE));
    let alt = row(HIRATE_KEY, 1, "2g2f", "alt", "70", "single");
    write_master(&dir, &[main.clone(), alt.clone()]);
    run(args(&dir, &[])).unwrap();
    assert!(table(&dir.path().join("table.tsv")).is_empty());
    main.set("nodes", "1e9".into());
    write_master(&dir, &[main, alt]);
    run(args(&dir, &[])).unwrap();
    assert_eq!(table(&dir.path().join("table.tsv")).len(), 1);
}
