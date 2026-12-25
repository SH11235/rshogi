use super::super::master_table::{format_master, test_row};
use super::*;
use clap::Parser;
use tempfile::TempDir;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: ExitReportArgs,
}

fn key_after(moves: &[&str]) -> String {
    moves.iter().fold(HIRATE_KEY.to_owned(), |key, mv| child(&key, mv).unwrap())
}

fn master_row(
    moves: &[&str],
    mv: &str,
    evals: &str,
    kind: &str,
) -> super::super::master_table::Row {
    test_row(&[
        ("key", key_after(moves)),
        ("move", mv.into()),
        ("role", "main".into()),
        ("evals", evals.into()),
        ("value_kind", kind.into()),
    ])
}

const WALK_HEADER: &str = "side\tstop\tply\tweight\tgames\tbook_moves\tcont_plies\tcont_end_black\tkey\tmoves\tcont\tentry_move\tentry_value_black\tentry_value_kind\tentry_source";

fn walk_line(side: &str, stop: &str, weight: f64, moves: &[&str]) -> String {
    format!(
        "{side}\t{stop}\t{}\t{weight}\t\t\t\t\t{}\t{}\t\t\t\t\t",
        moves.len(),
        key_after(moves),
        moves.join(" ")
    )
}

fn run_report(d: &TempDir, walk: &[String], extra: &[&str]) -> (String, String, String) {
    let rows = [
        master_row(&[], "7g7f", "60", "tree:3"),
        master_row(&["7g7f", "3c3d"], "2g2f", "40", "tree:2"),
        master_row(&["7g7f", "3c3d", "2g2f"], "8c8d", "-90", "single"),
        master_row(&["2g2f"], "8c8d", "10", "single"),
    ];
    run_report_with_rows(d, walk, extra, &rows)
}

fn run_report_with_rows(
    d: &TempDir,
    walk: &[String],
    extra: &[&str],
    rows: &[super::super::master_table::Row],
) -> (String, String, String) {
    let master = d.path().join("moves.tsv");
    std::fs::write(&master, format_master(rows)).unwrap();
    let walk_path = d.path().join("walk.tsv");
    std::fs::write(&walk_path, format!("{WALK_HEADER}\n{}\n", walk.join("\n"))).unwrap();
    let table = d.path().join("report.tsv");
    let md = d.path().join("report.md");
    let mut argv: Vec<String> = [
        "test",
        "--master",
        master.to_str().unwrap(),
        "--walk",
        walk_path.to_str().unwrap(),
        "--table",
        table.to_str().unwrap(),
        "--markdown",
        md.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    argv.extend(extra.iter().map(|s| s.to_string()));
    let mut stdout = Vec::new();
    run_to(Cli::try_parse_from(argv).unwrap().args, &mut stdout).unwrap();
    (
        String::from_utf8(stdout).unwrap(),
        std::fs::read_to_string(table).unwrap(),
        std::fs::read_to_string(md).unwrap(),
    )
}

#[test]
fn walk_stops_are_classified_by_last_own_value_and_kind() {
    let d = TempDir::new().unwrap();
    let walk = [
        // 先手の最後の手は 2g2f (tree:2, +40)。目標 50 に届かない。
        walk_line("b", "out", 0.02, &["7g7f", "3c3d", "2g2f", "8c8d"]),
        // 先手の最後の手は 7g7f (tree:3, +60)。届く。
        walk_line("b", "rare", 0.03, &["7g7f"]),
        walk_line("b", "own", 0.05, &["7g7f", "8c8d"]),
        // 後手の最後の手は 8c8d (single、後手から +10 は先手から -10)。値の出所が弱い。
        walk_line("w", "max", 0.01, &["2g2f", "8c8d", "7g7f"]),
        walk_line("b", "out", 0.001, &["7g7f", "4c4d", "2g2f"]),
        walk_line("b", "stop", 0.5, &["7g7f"]),
    ];
    let (stdout, table, md) = run_report(&d, &walk, &[]);
    assert_eq!(stdout.trim(), "good=0 unsettled=1 bad=1 gap=0 rejoin=0 shallow=1 weak=1");
    let rows: Vec<Vec<_>> = table.lines().skip(1).map(|l| l.split('\t').collect()).collect();
    let summary: Vec<_> = rows.iter().map(|r| (r[0], r[1], r[4], r[5], r[6], r[7])).collect();
    assert_eq!(
        summary,
        [
            ("unsettled", "b", "0.03", "+60", "tree:3", "届く"),
            ("bad", "b", "0.02", "+40", "tree:2", "届かない"),
            ("shallow", "b", "0.05", "+60", "tree:3", "届く"),
            ("weak", "w", "0.01", "-10", "single", "届く"),
        ]
    );
    // turn は出口の局面の手番、move_number はそこで次に指す手の番号 (手順の手数 + 1)。
    let numbers: Vec<_> = rows.iter().map(|r| (r[1], r[2], r[3])).collect();
    assert_eq!(
        numbers,
        [
            ("b", "w", "2"),
            ("b", "b", "5"),
            ("b", "b", "3"),
            ("w", "w", "4")
        ]
    );
    for line in [
        "| 先手 5 手目 (RAMU) | 0.020 | +40 | tree:2 | 届かない | なし | ▲７六歩 △３四歩 ▲２六歩 △８四歩 |",
        "| 後手 2 手目 (相手) | 0.030 | +60 | tree:3 | 届く | なし | ▲７六歩 |",
        "| 後手 4 手目 (RAMU) | 0.010 | -10 | single | 届く | なし | ▲２六歩 △８四歩 ▲７六歩 |",
    ] {
        assert!(md.contains(line), "{line}\n{md}");
    }
    assert_eq!(rows[0][11], "stop=rare;settle_plies=0;settle_black=+60;settle_end=missing");
    assert_eq!(rows[1][11], "stop=out;settle_plies=0;settle_black=+40;settle_end=missing");
    assert_eq!(rows[2][11], "stop=own");
    assert_eq!(rows[3][11], "stop=max;settle_plies=0;settle_black=-10;settle_end=missing");
    assert!(md.contains("▲７六歩 △３四歩 ▲２六歩 △８四歩 | 0 手 / +40 / missing |"));
    assert!(md.contains("▲２六歩 △８四歩 ▲７六歩 | 0 手 / -10 / missing |"));
    assert!(md.contains("## 1b. 決着していない出口"));
    assert!(md.contains("一本道が ±300 まで通っていない"));
}

const REJOIN_HEADER: &str = "side\tkey\tply\tmove\trole\texpected\tdig\trejoin_move\trejoin\trejoin_main\trejoin_value\tdrop\texpected_black\trejoin_value_black\tweight\tdig_games\trejoin_games";

#[test]
fn bridge_gaps_and_rejoins_use_walk_weight_and_targets() {
    let d = TempDir::new().unwrap();
    let walk = [
        walk_line("b", "out", 0.02, &["7g7f", "3c3d", "2g2f", "8c8d"]),
        walk_line("b", "out", 0.0005, &["2g2f", "8c8d"]),
    ];
    let gap_key = key_after(&["7g7f", "3c3d"]);
    let light_key = key_after(&["2g2f"]);
    let bridge = d.path().join("bridge.tsv");
    std::fs::write(
        &bridge,
        format!(
            "key\tply\tside\tmain\tplain\tbridged\tdrop\tbest\tbest_value\tplain_black\tbridged_black\tweight\n\
             {gap_key}\t3\tb\t2g2f\t40\t10\t30\t\t\t40\t10\t\n\
             {light_key}\t2\tw\t8c8d\t10\t-200\t210\t\t\t-10\t200\t\n"
        ),
    )
    .unwrap();
    let audit = d.path().join("audit.tsv");
    std::fs::write(
        &audit,
        format!(
            "key\tply\tside\tsource\tmain\tmain_value\tmain_from\tmain_eval\tbest\tbest_value\tbest_from\tbest_eval\tgap\tmain_value_black\tbest_value_black\n\
             {gap_key}\t3\tb\tread\t2g2f\t10\t\t\t6g6f\t60\t\t\t50\t10\t60\n"
        ),
    )
    .unwrap();
    let rejoin = d.path().join("rejoin.tsv");
    std::fs::write(
        &rejoin,
        format!(
            "side\tkey\tply\tmove\trole\texpected\tdig\trejoin_move\trejoin\trejoin_main\trejoin_value\tdrop\texpected_black\trejoin_value_black\tweight\tdig_games\trejoin_games\n\
             w\t{light_key}\t2\t8c8d\tmain\t0\t\t7g7f\t\t3c3d\t\t\t0\t120\t0.1\t10\t2\n\
             w\t{light_key}\t2\t8c8d\tmain\t0\t\t2f2e\t\t\t\t\t0\t30\t0.1\t10\t2\n\
             b\t{gap_key}\t3\t2g2f\tmain\t0\t\t9c9d\t\t\t\t\t0\t10\t0.004\t10\t1\n"
        ),
    )
    .unwrap();
    let args = [
        "--bridge",
        bridge.to_str().unwrap(),
        "--bridge-audit",
        audit.to_str().unwrap(),
        "--rejoin",
        rejoin.to_str().unwrap(),
    ];
    let (stdout, table, md) = run_report(&d, &walk, &args);
    // 軽い局面 (重み 0.0005) の切れ目は落とし、rejoin は来る割合 0.02 の目標割れだけ残す。
    assert!(stdout.contains("gap=1 rejoin=1"), "{stdout}");
    assert!(table.contains("gap\tb\tb\t3\t0.02\t+10\t\t届かない\tなし\t"), "{table}");
    assert!(
        table.contains("main=2g2f;plain_black=40;best=6g6f;best_value_black=60"),
        "{table}"
    );
    assert!(table.contains("rejoin\tw\tw\t2\t0.02\t+120\t\t届かない"), "{table}");
    assert!(
        md.contains(
            "| RAMU が先手 / 先手 3 手目 | 0.020 | ▲２六歩 | +40 → +10 | ▲６六歩 +60 | なし | ▲７六歩 △３四歩 |"
        ),
        "{md}"
    );
    assert!(
        md.contains(
            "| 後手 2 手目 | 0.0200 | △８四歩 (0) | ▲７六歩 → △３四歩 (+120) | なし | ▲２六歩 |"
        ),
        "{md}"
    );
}

#[test]
fn short_kif_writes_same_square_promotion_drop_and_promoted_pieces() {
    let moves = [
        "7g7f", "3c3d", "8h2b+", "3a2b", "B*4e", "2b3c", "4e3d", "4a3b", "3d2c+", "3c2d", "2c1b",
    ];
    assert_eq!(
        usi_moves_to_short_kif(&moves).unwrap(),
        "▲７六歩 △３四歩 ▲２二角成 △同銀 ▲４五角打 △３三銀 ▲３四角 △３二金 ▲２三角成 △２四銀 ▲１二馬"
    );
}

#[test]
fn bridge_from_audit_uses_the_turn_side_graph_with_opponent_records() {
    use super::super::audit::{AuditArgs, Fill, evaluate_for_side, opponent_replies, run};
    use super::super::master_table::parse_master_rows;
    use crate::book_backprop::DrawValues;

    #[derive(Parser)]
    struct AuditCli {
        #[command(flatten)]
        args: AuditArgs,
    }

    let d = TempDir::new().unwrap();
    let path = ["7g7f"];
    let key = key_after(&path);
    let mut record = master_row(&["7g7f", "3c3d", "2g2f"], "3a4b", "200", "single");
    record.set("role", "record".into());
    let rows = [
        master_row(&path, "3c3d", "50", "single"),
        master_row(&["7g7f", "3c3d", "2g2f"], "8c8d", "-100", "single"),
        record,
    ];
    let (positions, _) = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
    let records = opponent_replies(&rows, &["record"]).unwrap();
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    let position = positions.keys().position(|k| k == &key).unwrap();
    let black = evaluate_for_side(&positions, &records, draws, Fill::Bridge, "b").unwrap();
    let white = evaluate_for_side(&positions, &records, draws, Fill::Bridge, "w").unwrap();
    assert_eq!(black.values[position][0], Some(50));
    assert_eq!(white.values[position][0], Some(-100));
    let master = d.path().join("moves.tsv");
    let audit = d.path().join("audit.tsv");
    let bridge = d.path().join("bridge.tsv");
    std::fs::write(&master, format_master(&rows)).unwrap();
    let args = AuditCli::try_parse_from([
        "test",
        "--master",
        master.to_str().unwrap(),
        "--table",
        audit.to_str().unwrap(),
        "--bridge-table",
        bridge.to_str().unwrap(),
        "--bridge-replies",
        "--opp-records",
        "--threads",
        "2",
    ])
    .unwrap()
    .args;
    run(args).unwrap();
    let text = std::fs::read_to_string(&bridge).unwrap();
    assert!(text.contains(&format!("{key}\t\tw\t3c3d\t50\t-100\t150")), "{text}");
    let walk = [
        walk_line("b", "stop", 0.02, &path),
        walk_line("w", "stop", 0.003, &path),
    ];
    for (target, expected_count) in [("80", 1), ("101", 0)] {
        let (_, table, _) = run_report_with_rows(
            &d,
            &walk,
            &[
                "--bridge",
                bridge.to_str().unwrap(),
                "--bridge-audit",
                audit.to_str().unwrap(),
                "--target-black",
                "150",
                "--target-white",
                target,
            ],
            &rows,
        );
        let gaps: Vec<_> = table.lines().filter(|l| l.starts_with("gap\t")).collect();
        assert_eq!(gaps.len(), expected_count, "{table}");
        if expected_count == 1 {
            assert!(gaps[0].starts_with("gap\tw\tw\t2\t0.003\t+100\t\t届かない"), "{table}");
        }
    }
}

fn read_queue(path: &Path) -> Vec<Line> {
    let mut lines = Vec::new();
    super::super::targets::read_checked_lines(path, |line, _, _| {
        lines.push(line);
        Ok(())
    })
    .unwrap();
    lines
}

#[test]
fn own_alts_start_after_each_alternative_and_ignore_weight() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    let root = ["7g7f", "3c3d"];
    let reply = ["7g7f"];
    let stop = ["7g7f", "3c3d", "2g2f", "8c8d"];
    let row = |path: &[&str], mv, value, role: &str| {
        let mut row = master_row(path, mv, value, "tree:2");
        row.set("role", role.to_owned());
        row
    };
    let mut averaged_alt = master_row(&root, "6g6f", "98,100", "mean:2");
    averaged_alt.set("role", "alt".to_owned());
    let rows = [
        master_row(&[], "7g7f", "100", "tree:3"),
        row(&[], "2g2f", "40", "alt"),
        master_row(&reply, "3c3d", "10", "single"),
        row(&reply, "4c4d", "9", "alt"),
        master_row(&root, "2g2f", "100", "tree:3"),
        row(&root, "5g5f", "86", "alt"),
        averaged_alt,
        row(&root, "4g4f", "100", "bench"),
        row(&root, "3g3f", "100", "record"),
        master_row(&stop, "2f2e", "100", "tree:3"),
        row(&stop, "6g6f", "100", "alt"),
    ];
    let walk = [
        walk_line("b", "max", 0.0, &stop),
        walk_line("b", "max", 0.0, &stop[..3]),
    ];
    let enqueue = ["--enqueue-out", out.to_str().unwrap()];
    let (stdout, table, md) = run_report_with_rows(&d, &walk, &enqueue, &rows);
    assert_eq!(
        stdout.lines().next().unwrap(),
        "good=0 unsettled=0 bad=0 gap=0 rejoin=0 shallow=0 weak=0"
    );
    assert_eq!(table.lines().count(), 1);
    assert!(!md.contains("(alt)"));
    assert!(read_queue(&out).is_empty());

    let (stdout, table, md) = run_report_with_rows(
        &d,
        &walk,
        &[
            enqueue[0],
            enqueue[1],
            "--own-alts",
            "--enqueue-heavy-weight",
            "0",
            "--enqueue-priority-alt",
            "13",
        ],
        &rows,
    );
    assert!(stdout.lines().next().unwrap().ends_with(" alt=4"), "{stdout}");
    let report: Vec<Vec<_>> =
        table.lines().skip(1).map(|line| line.split('\t').collect()).collect();
    assert_eq!(report.len(), 4);
    assert_eq!(&report[0][..7], &["alt", "b", "w", "2", "0", "+40", "tree:2"]);
    assert_eq!(&report[1][..7], &["alt", "b", "w", "4", "0", "+99", "mean:2"]);
    assert_eq!(report[1][9], key_after(&["7g7f", "3c3d", "6g6f"]));
    assert_eq!(&report[1][10..13], &["7g7f 3c3d 6g6f", "alt=6g6f;main=2g2f", "ok"]);
    assert_eq!(report[2][11], "alt=5g5f;main=2g2f");
    assert_eq!(&report[3][..7], &["alt", "b", "w", "6", "0", "+100", "tree:2"]);
    assert_eq!(report[3][9], child(&key_after(&stop), "6g6f").unwrap());
    assert!(md.contains("| alt の直後 (相手の手番) |"));
    assert!(md.contains("| 後手 4 手目 | ▲６六歩 | ▲２六歩 | +99 | mean:2 |"));
    assert!(md.contains("▲７六歩 △３四歩 ▲６六歩"));
    let lines = read_queue(&out);
    assert_eq!(lines.len(), 4);
    for (line, row) in lines.iter().zip(report) {
        assert_eq!(line.root, format!("sfen {} {}", row[9], row[3]));
        assert_eq!(line.own, "b");
        assert!(line.game.is_empty());
        assert_eq!(line.priority, 13);
        assert_eq!(line.opts.stop, None);
    }
}

#[test]
fn own_alts_deduplicate_transpositions_and_prefer_an_unexcluded_path() {
    let d = TempDir::new().unwrap();
    let first = ["7g7f", "3c3d"];
    let second = ["2g2f", "3c3d"];
    let alt = |path: &[&str], mv, value| {
        let mut row = master_row(path, mv, value, "single");
        row.set("role", "alt".into());
        row
    };
    let rows = [
        master_row(&first, "5g5f", "100", "single"),
        master_row(&second, "5g5f", "100", "single"),
        alt(&first, "2g2f", "80"),
        alt(&second, "7g7f", "90"),
    ];
    let walk = [first, second].map(|path| walk_line("b", "tiny", 0.0, &path));
    let out = d.path().join("plan.jsonl");
    let through = d.path().join("through.txt");
    let args = ["--own-alts", "--enqueue-out", out.to_str().unwrap()];
    let root = key_after(&["7g7f", "3c3d", "2g2f"]);
    for (excluded, expected_path, expected_value) in [
        (None, "7g7f 3c3d 2g2f", "+90"),
        (Some(key_after(&first)), "2g2f 3c3d 7g7f", "+90"),
        (Some(root.clone()), "7g7f 3c3d 2g2f", "+90"),
    ] {
        let mut args = args.to_vec();
        if let Some(key) = &excluded {
            std::fs::write(&through, format!("{key}\n")).unwrap();
            args.extend(["--exclude-through", through.to_str().unwrap()]);
        }
        let (stdout, table, _) = run_report_with_rows(&d, &walk, &args, &rows);
        assert!(stdout.lines().next().unwrap().ends_with(" alt=1"), "{stdout}");
        let report: Vec<_> = table.lines().nth(1).unwrap().split('\t').collect();
        assert_eq!(
            (report[5], report[9], report[10]),
            (expected_value, root.as_str(), expected_path)
        );
        let lines = read_queue(&out);
        if excluded.as_ref() == Some(&root) {
            assert_eq!(report[13], "excluded-through");
            assert!(lines.is_empty());
        } else {
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].root, format!("sfen {root} 4"));
            assert!(lines[0].game.is_empty());
        }
    }
}

#[test]
fn enqueue_bad_continuation_moves_to_missing_root_only_when_unsettled() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    let exit = ["7g7f"];
    let terminal = ["7g7f", "3c3d", "2g2f"];
    let exit_key = key_after(&exit);
    let terminal_key = key_after(&terminal);
    let walk = [walk_line("b", "out", 0.02, &exit)];
    for (value, has_record, moved) in [
        ("299", false, true),
        ("300", false, false),
        ("-300", false, false),
        ("299", true, false),
    ] {
        let mut rows = vec![
            master_row(&[], "7g7f", "40", "tree:3"),
            master_row(&exit, "3c3d", "20", "single"),
            master_row(&["7g7f", "3c3d"], "2g2f", value, "single"),
        ];
        if has_record {
            let mut record = master_row(&terminal, "8c8d", "10", "single");
            record.set("role", "record".into());
            rows.push(record);
        }
        let (stdout, table, md) =
            run_report_with_rows(&d, &walk, &["--enqueue-out", out.to_str().unwrap()], &rows);
        let (key, number) = if moved {
            (&terminal_key, 4)
        } else {
            (&exit_key, 2)
        };
        let lines = read_queue(&out);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].root, format!("sfen {key} {number}"));
        assert_eq!(lines[0].id, queue_id("exit-report", number, key, "b"));
        assert_eq!(lines[0].own, "b");
        assert_eq!(lines[0].priority, 4);
        assert_eq!(lines[0].memo.as_ref().unwrap().contains("元データの続き 2 手の先"), moved);
        assert!(stdout.contains(&format!("続きへ移した行={}", usize::from(moved))), "{stdout}");
        let row: Vec<_> = table.lines().nth(1).unwrap().split('\t').collect();
        assert_eq!(&row[12..], ["ok", &lines[0].id]);
        let black = fmt_value(Some(value.parse().unwrap()));
        assert_eq!((row[0], row[3], row[9], row[10]), ("bad", "2", exit_key.as_str(), "7g7f"));
        assert_eq!(
            row[11],
            format!("stop=out;settle_plies=2;settle_black={black};settle_end=missing")
        );
        assert!(md.contains(&format!("▲７六歩 | 2 手 / {black} / missing |")), "{md}");
    }
}

#[test]
fn enqueue_continuations_merge_and_match_receipts_at_the_new_root() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    let exclude = d.path().join("existing.jsonl");
    let walk = [
        walk_line("b", "out", 0.03, &["7g7f"]),
        walk_line("b", "rare", 0.02, &["2g2f"]),
    ];
    let rows = [
        master_row(&[], "7g7f", "20", "tree:2"),
        master_row(&[], "2g2f", "20", "tree:2"),
        master_row(&["7g7f"], "3c3d", "20", "single"),
        master_row(&["2g2f"], "3c3d", "20", "single"),
        master_row(&["7g7f", "3c3d"], "2g2f", "20", "single"),
        master_row(&["2g2f", "3c3d"], "7g7f", "20", "single"),
    ];
    let root = format!("sfen {} 4", key_after(&["7g7f", "3c3d", "2g2f"]));
    for (existing_root, own, expected_excluded) in [
        (format!("sfen {} 2", key_after(&["7g7f"])), "b", 1),
        (root.clone(), "w", 0),
        (root.clone(), "b", 2),
    ] {
        let existing = serde_json::json!({
            "id": "existing", "root": existing_root, "own": own, "depth": 2
        });
        std::fs::write(&exclude, format!("{existing}\n")).unwrap();
        let (stdout, table, _) = run_report_with_rows(
            &d,
            &walk,
            &[
                "--enqueue-out",
                out.to_str().unwrap(),
                "--exclude-queue",
                exclude.to_str().unwrap(),
            ],
            &rows,
        );
        let lines = read_queue(&out);
        assert_eq!(lines.len(), usize::from(expected_excluded < 2));
        assert!(stdout.contains(&format!("照合除外={expected_excluded} ")), "{stdout}");
        assert!(stdout.contains("続きへ移した行=2"), "{stdout}");
        if let [line] = lines.as_slice() {
            assert_eq!(line.root, root);
            assert!(
                line.memo
                    .as_ref()
                    .unwrap()
                    .contains("元データの続き 2 手の先 (2 手目の出口から)")
            );
            assert!(stdout.contains(&format!("まとめた行={}", 1 - expected_excluded)), "{stdout}");
        }
        assert_eq!(table.matches("existing (exclude-queue)").count(), expected_excluded);
        assert_eq!(
            table.matches("existing (exclude-queue) (続きの先)").count(),
            if expected_excluded == 2 { 2 } else { 0 }
        );
        if expected_excluded == 1 {
            let (_, table, _) = run_report_with_rows(
                &d,
                &walk[..1],
                &[
                    "--enqueue-out",
                    out.to_str().unwrap(),
                    "--exclude-queue",
                    exclude.to_str().unwrap(),
                ],
                &rows,
            );
            assert!(read_queue(&out).is_empty());
            assert!(table.contains("\texisting (exclude-queue)\t"));
        }
    }
}

#[test]
fn enqueue_walk_classes_use_exit_roots_and_three_priority_levels() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    let paths: [&[&str]; 4] = [
        &["7g7f", "3c3d", "2g2f", "8c8d"],
        &["7g7f", "8c8d"],
        &["2g2f", "8c8d", "7g7f"],
        &["7g7f"],
    ];
    let walk = [
        walk_line("b", "out", 0.02, paths[0]),
        walk_line("b", "own", 0.05, paths[1]),
        walk_line("w", "max", 0.01, paths[2]),
        walk_line("b", "rare", 0.1, paths[3]),
    ];
    let (stdout, _, _) = run_report(
        &d,
        &walk,
        &[
            "--enqueue-out",
            out.to_str().unwrap(),
            "--tag",
            "edition",
            "--depth",
            "4",
            "--opp-n",
            "3",
            "--settle-cp",
            "60",
            "--stop",
            "150",
            "--rounds",
            "2",
            "--draw-black",
            "-70",
            "--draw-white",
            "70",
        ],
    );
    assert!(stdout.starts_with("good=1 unsettled=0 "), "{stdout}");
    assert!(stdout.contains("出力=3 照合除外=0 手数なし=0 まとめた行=0"), "{stdout}");
    let lines = read_queue(&out);
    assert_eq!(lines.len(), 3);
    for (i, line) in lines.iter().enumerate() {
        let own = if i == 2 { "w" } else { "b" };
        let key = key_after(paths[i]);
        let number = paths[i].len() + 1;
        assert_eq!(line.root, format!("sfen {key} {number}"));
        assert_eq!(line.id, queue_id("edition", number, &key, own));
        assert_eq!(line.own, own);
        assert!(line.game.is_empty());
        assert_eq!(line.depth, 4);
        assert_eq!(line.opts.opp_n, Some(3));
        assert_eq!(line.opts.stop, Some(150));
        assert_eq!(line.opts.rounds, Some(2));
        assert_eq!(line.opts.draw_black, Some(-70));
        assert_eq!(line.opts.draw_white, Some(70));
    }
    assert_eq!(lines.iter().map(|l| l.priority).collect::<Vec<_>>(), [4, 1, 7]);
    assert!(lines[1].memo.as_ref().unwrap().contains("先手値=+60"));
}

fn write_rejoins(d: &TempDir) -> PathBuf {
    let path = d.path().join("rejoin.tsv");
    let start = key_after(&["7g7f", "3c3d"]);
    let missing = key_after(&["5g5f"]);
    std::fs::write(
        &path,
        format!(
            "{REJOIN_HEADER}\n\
         b\t{start}\t3\t2g2f\tmain\t0\t\t8c8d\t\t2f2e\t\t\t0\t10\t0.1\t10\t2\n\
         b\t{start}\t3\t2g2f\tmain\t0\t\t4c4d\t\t2f2e\t\t\t0\t10\t0.1\t10\t1\n\
         w\t{missing}\t\t8c8d\tmain\t0\t\t2g2f\t\t3c3d\t\t\t0\t150\t0.1\t10\t1\n"
        ),
    )
    .unwrap();
    path
}

fn enqueue_args(out: &Path) -> ExitReportArgs {
    Cli::try_parse_from([
        "test",
        "--master",
        "master.tsv",
        "--walk",
        "walk.tsv",
        "--enqueue-out",
        out.to_str().unwrap(),
    ])
    .unwrap()
    .args
}

#[test]
fn enqueue_rejects_input_output_collisions() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("out");
    for name in [
        "master",
        "walk",
        "rejoin",
        "bridge",
        "bridge-audit",
        "exclude-queue",
        "exclude-through",
        "table",
        "markdown",
    ] {
        let mut args = enqueue_args(&out);
        match name {
            "master" => args.master = out.clone(),
            "walk" => args.walk = out.clone(),
            "rejoin" => args.rejoin = Some(out.clone()),
            "bridge" => args.bridge = Some(out.clone()),
            "bridge-audit" => args.bridge_audit = Some(out.clone()),
            "exclude-queue" => args.exclude_queue.push(out.clone()),
            "exclude-through" => args.exclude_through.push(out.clone()),
            "table" => args.table = Some(out.clone()),
            "markdown" => args.markdown = Some(out.clone()),
            _ => unreachable!(),
        }
        assert!(args.check().is_err(), "{name}");
    }
    let mut args = enqueue_args(&out);
    args.table = Some(d.path().join("same"));
    args.markdown = args.table.clone();
    assert!(args.check().is_err());
}

#[test]
fn enqueue_validates_all_lines_before_changing_outputs() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    std::fs::write(&out, "keep").unwrap();
    let rejoin = write_rejoins(&d);
    let text = std::fs::read_to_string(&rejoin).unwrap().replace("\t4c4d\t", "\t7g7f\t");
    std::fs::write(&rejoin, text).unwrap();
    let master = d.path().join("moves.tsv");
    std::fs::write(&master, format_master(&[])).unwrap();
    let walk = d.path().join("walk.tsv");
    std::fs::write(&walk, format!("{WALK_HEADER}\n")).unwrap();
    let table = d.path().join("report.tsv");
    std::fs::write(&table, "keep table").unwrap();
    let mut args = enqueue_args(&out);
    args.master = master;
    args.walk = walk;
    args.rejoin = Some(rejoin);
    args.table = Some(table.clone());
    assert!(run_to(args, &mut Vec::new()).is_err());
    assert_eq!(std::fs::read_to_string(out).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(table).unwrap(), "keep table");
}

#[test]
fn enqueue_only_counts_coverage_from_known_eligible_states() {
    let d = TempDir::new().unwrap();
    let out = d.path().join("plan.jsonl");
    let exclude = d.path().join("exclude.jsonl");
    let box_dir = d.path().join("box");
    std::fs::create_dir_all(box_dir.join("enqueue")).unwrap();
    std::fs::create_dir_all(box_dir.join("fetch")).unwrap();
    let box_spec = format!("A={}", box_dir.display());
    let walk = [walk_line("b", "own", 0.02, &["7g7f"])];
    let root = format!("sfen {} 2", key_after(&["7g7f"]));
    let queue_row =
        |id, hold| serde_json::json!({"id":id, "root":root, "own":"b", "depth":2, "hold":hold});
    let text = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n",
        queue_row("held", true),
        queue_row("rejected", false),
        queue_row("failed", false),
        queue_row("unknown", false),
        queue_row("running", false),
        queue_row("terminal", false)
    );
    std::fs::write(box_dir.join("enqueue/a.jsonl"), &text).unwrap();
    std::fs::write(
        box_dir.join("enqueue/a.jsonl.receipt"),
        serde_json::json!({"start":0,"end":text.len(),"lines":6}).to_string(),
    )
    .unwrap();
    let progress_row = |id, hold, failed, finished| {
        serde_json::json!({
            "id":id, "own":"b", "priority":100, "hold":hold, "failed":failed,
            "finished":finished, "read":10, "requested":20
        })
    };
    let progress = box_dir.join("fetch/progress.json");
    std::fs::write(
        &progress,
        serde_json::json!({
            "trees":[progress_row("held", true, false, true), progress_row("failed", false, true, true),
                     progress_row("running", false, false, false), progress_row("terminal", false, false, true)],
            "workers":[]
        })
        .to_string(),
    )
    .unwrap();
    let rejected_start = text.find('\n').unwrap() + 1;
    let status = box_dir.join("fetch/targets.status.json");
    let mut snapshot = serde_json::json!({
        "targets":[{"id":"terminal","own":"b","state":"NOT_READY"}],
        "rejected":[{

            "start": rejected_start, "end": rejected_start + text[rejected_start..].find('\n').unwrap() + 1,
            "id":"rejected", "reason":"test"
        }]
    });
    std::fs::write(&status, snapshot.to_string()).unwrap();
    std::fs::write(&exclude, format!("{}\n", queue_row("manual", true))).unwrap();
    let (_, table, _) = run_report(
        &d,
        &walk,
        &[
            "--enqueue-out",
            out.to_str().unwrap(),
            "--box",
            &box_spec,
            "--exclude-queue",
            exclude.to_str().unwrap(),
        ],
    );
    assert_eq!(read_queue(&out).len(), 1);
    for shown in [
        "held (A, hold)",
        "rejected (A, rejected)",
        "failed (A, failed)",
        "unknown (A, unknown)",
        "running (A, 10/20)",
        "terminal (A, NOT_READY)",
        "manual (exclude-queue)",
    ] {
        assert!(table.contains(shown), "{table}");
    }

    snapshot["targets"][0]["state"] = serde_json::json!("DONE");
    std::fs::write(&status, snapshot.to_string()).unwrap();
    let (_, table, _) =
        run_report(&d, &walk, &["--enqueue-out", out.to_str().unwrap(), "--box", &box_spec]);
    assert!(read_queue(&out).is_empty());
    assert!(table.ends_with("\tok\tcovered:terminal(A,DONE)\n"), "{table}");

    std::fs::remove_file(progress).unwrap();
    std::fs::remove_file(status).unwrap();
    let text = format!("{}\n{}\n", queue_row("held", true), queue_row("waiting", false));
    std::fs::write(box_dir.join("enqueue/a.jsonl"), &text).unwrap();
    std::fs::write(
        box_dir.join("enqueue/a.jsonl.receipt"),
        serde_json::json!({"start":0,"end":text.len(),"lines":2}).to_string(),
    )
    .unwrap();
    for (arg, expected, shown) in [
        ("--box", 1, "waiting (A, unknown)"),
        ("--queue-box", 0, "covered:waiting(A,waiting)"),
    ] {
        let (_, table, _) =
            run_report(&d, &walk, &["--enqueue-out", out.to_str().unwrap(), arg, &box_spec]);
        assert_eq!(read_queue(&out).len(), expected);
        assert!(table.contains(shown), "{table}");
    }
}

#[test]
fn missing_requires_a_same_sign_suffix_from_the_exit() {
    let d = TempDir::new().unwrap();
    let walk = [walk_line("b", "out", 0.1, &["7g7f"])];
    for (first, second, run, expected) in [
        ("-200", Some("201"), "2", "good"),
        ("200", Some("-200"), "2", "good"),
        ("-199", Some("200"), "2", "unsettled"),
        ("200", Some("200"), "2", "unsettled"),
        ("-200", None, "2", "unsettled"),
        ("-200", None, "1", "good"),
        ("-200", Some("199"), "1", "unsettled"),
    ] {
        let mut rows = vec![
            master_row(&[], "7g7f", "250", "tree:3"),
            master_row(&["7g7f"], "3c3d", first, "single"),
        ];
        if let Some(value) = second {
            rows.push(master_row(&["7g7f", "3c3d"], "2g2f", value, "single"));
        }
        let args = ["--settle-cp", "200", "--settle-run", run];
        let (_, table, md) = run_report_with_rows(&d, &walk, &args, &rows);
        assert_eq!(table.lines().nth(1).unwrap().split('\t').next(), Some(expected), "{table}");
        if run == "1" {
            assert!(md.contains("一本道の末端の値が ±200 に達するか"));
        } else {
            assert!(md.contains(&format!("末尾 {run} 局面")));
        }
    }
}
