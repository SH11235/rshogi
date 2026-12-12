use super::super::reply_graph::HIRATE_KEY;
use super::*;
fn select(master: &[Row], groups: &Groups, since: &str) -> Result<Selection> {
    super::select(master, groups, since, &Schema::load(None)?, 40)
}
fn roles(selection: &Selection) -> BTreeMap<&str, &str> {
    selection.rows.iter().map(|r| (r.get("move"), r.get("role"))).collect()
}
fn reading(nodes: i64, ply: i64, scores: &[(&str, i64)]) -> Reading {
    Reading {
        nodes: BigRational::from_integer(nodes.into()),
        ply: ply.into(),
        scores: scores
            .iter()
            .map(|(m, v)| (m.to_string(), BigRational::from_integer((*v).into())))
            .collect(),
    }
}
fn group(readings: Vec<Reading>) -> Groups {
    BTreeMap::from([(HIRATE_KEY.into(), readings)])
}
fn row(mv: &str, role: &str) -> Row {
    crate::book_tree::master_table::test_row(&[
        ("key", HIRATE_KEY.into()),
        ("ply", "1".into()),
        ("move", mv.into()),
        ("role", role.into()),
        ("tier", "wide".into()),
        ("source", "read".into()),
        ("since", "test".into()),
    ])
}
#[test]
fn single_shallow_minimum_ply_and_illegal_report() {
    let g = group(vec![
        reading(900_000_000, 1, &[("2g2f", 80)]),
        reading(2_700_000_000, 9, &[("7g7f", 100), ("2g2f", 95), ("bad", 94)]),
    ]);
    let s = select(&[], &g, "cmp").unwrap();
    assert_eq!(roles(&s), BTreeMap::from([("7g7f", "main"), ("2g2f", "alt")]));
    assert_eq!(s.rows[0].get("ply"), "1");
    assert_eq!(
        s.rows[0].get("note"),
        "約 27 億ノードの読み 1 回。1 位 1 回、1 位からの差の平均 0"
    );
    assert_eq!(s.rows[0].get("nodes"), "2.7e9");
    assert!(s.report.iter().all(|r| r[8] == "single" && r[2] == "1" && r[14] == "True"));
    assert_eq!(s.report.iter().find(|r| r[3] == "bad").unwrap()[7], "illegal");
    assert_eq!(s.report.iter().find(|r| r[3] == "2g2f").unwrap()[7], "add");
}
#[test]
fn consensus_uses_worst_listed_gap_for_missing_moves() {
    let g = group(vec![
        reading(
            1_000_000_000,
            3,
            &[
                ("7g7f", 100),
                ("2g2f", 99),
                ("3g3f", 98),
                ("4g4f", 97),
                ("5g5f", 96),
                ("6g6f", 70),
            ],
        ),
        reading(
            1_000_000_001,
            5,
            &[
                ("2g2f", 100),
                ("7g7f", 99),
                ("3g3f", 98),
                ("6g6f", 70),
                ("5g5f", 56),
            ],
        ),
    ]);
    let s = select(&[], &g, "cmp").unwrap();
    assert_eq!(s.rows[0].get("move"), "2g2f");
    assert_eq!(s.rows[0].get("role"), "main");
    assert_eq!(s.rows.iter().find(|r| r.get("move") == "7g7f").unwrap().get("role"), "alt");
    assert_eq!(
        roles(&s),
        BTreeMap::from([
            ("2g2f", "main"),
            ("7g7f", "alt"),
            ("3g3f", "alt"),
            ("4g4f", "alt"),
            ("5g5f", "alt"),
            ("6g6f", "alt"),
        ])
    );
    assert!(s.report.iter().all(|r| r[8] == "consensus"));
    let missing = s.report.iter().find(|r| r[3] == "4g4f").unwrap();
    assert_eq!((&*missing[5], &*missing[13]), ("23.5", "3,NA"));
}

#[test]
fn a_move_read_twice_wins_a_tie_in_mean_gap() {
    let g = group(vec![
        reading(100, 1, &[("2g2f", 100), ("7g7f", 90)]),
        reading(100, 1, &[("7g7f", 120), ("3g3f", 110)]),
    ]);
    let s = select(&[], &g, "cmp").unwrap();
    assert_eq!(roles(&s), BTreeMap::from([("2g2f", "alt"), ("7g7f", "main"), ("3g3f", "alt")]));
    let main = s.rows.iter().find(|r| r.get("role") == "main").unwrap();
    assert_eq!((main.get("evals"), main.get("value_kind")), ("90,120", "mean:2"));

    let mut incumbent = row("4g4f", "main");
    incumbent.set("evals", "105".into());
    incumbent.set("cond", "unknown".into());
    incumbent.set("value_kind", "single".into());
    let s = super::select(&[incumbent], &g, "cmp", &Schema::default(), 5).unwrap();
    assert_eq!(roles(&s), BTreeMap::from([("2g2f", "alt"), ("7g7f", "alt"), ("3g3f", "bench")]));
}

#[test]
fn updating_a_read_refreshes_provenance_and_appends_to_note() {
    let mut original = row("7g7f", "main");
    for (field, value) in [
        ("source", "ext"),
        ("lineage", "book:external.db@00000000"),
        ("evals", "10"),
        ("nodes", "1.0e9"),
        ("cond", "known"),
        ("note", "外部定跡"),
    ] {
        original.set(field, value.into());
    }
    let g = group(vec![reading(1_000_000_000, 1, &[("7g7f", 100)])]);
    let s = select(&[original], &g, "cmp").unwrap();
    assert_eq!(s.rows.len(), 1);
    let updated = &s.rows[0];
    for (field, expected) in [
        ("source", "read"),
        ("lineage", ""),
        ("since", "cmp"),
        ("evals", "100"),
        ("nodes", "1.0e9"),
        ("value_kind", "single"),
        ("cond", "unknown"),
        ("note", "外部定跡。約 10 億ノードの読み 1 回。1 位 1 回、1 位からの差の平均 0"),
    ] {
        assert_eq!(updated.get(field), expected, "{field}");
    }
}

#[test]
fn updating_a_read_keeps_known_condition_only_with_same_evals_nodes_and_value_kind() {
    let g = group(vec![
        reading(1_000_000_000, 1, &[("7g7f", 90), ("2g2f", 80)]),
        reading(1_000_000_000, 1, &[("7g7f", 110), ("2g2f", 100)]),
    ]);
    for (evals, nodes, expected) in [
        ("+90,110", "1.0e9", "known"),
        ("80,120", "1.0e9", "unknown"),
        ("90,110", "9.0e8", "unknown"),
    ] {
        let mut original = row("7g7f", "alt");
        original.set("evals", evals.into());
        original.set("nodes", nodes.into());
        original.set("value_kind", "mean:2".into());
        original.set("cond", "known".into());
        let selection = select(&[row("2g2f", "main"), original], &g, "cmp").unwrap();
        assert_eq!(selection.rows[0].get("move"), "7g7f");
        assert_eq!(selection.rows[0].get("cond"), expected, "{evals}, {nodes}");
    }
}

#[test]
fn changing_only_value_kind_resets_condition_without_repeating_the_note() {
    let g = group(vec![reading(1_000_000_000, 1, &[("7g7f", 100)])]);
    let mut original = select(&[], &g, "cmp").unwrap().rows.remove(0);
    original.set("value_kind", "tree:2".into());
    original.set("cond", "known".into());
    let note = format!("外部定跡。{}", original.get("note"));
    original.set("note", note.clone());

    let selection = select(&[original], &g, "cmp").unwrap();
    assert_eq!(selection.rows.len(), 1);
    assert_eq!(selection.rows[0].get("value_kind"), "single");
    assert_eq!(selection.rows[0].get("cond"), "unknown");
    assert_eq!(selection.rows[0].get("note"), note);
}

#[test]
fn disagreement_ranks_by_mean_and_uses_a_strict_alt_gap() {
    let g = group(vec![
        reading(101, 1, &[("7g7f", 160), ("2g2f", 100), ("3g3f", 70)]),
        reading(100, 2, &[("2g2f", 140), ("7g7f", 60), ("3g3f", 90)]),
    ]);
    let s = select(&[], &g, "cmp").unwrap();
    assert_eq!(
        roles(&s),
        BTreeMap::from([("2g2f", "main"), ("7g7f", "alt"), ("3g3f", "bench"),])
    );
    assert!(s.report.iter().all(|r| r[8] == "fallback"));
}

#[test]
fn existing_main_is_compared_by_value_and_owner_main_and_record_are_protected() {
    let g = group(vec![reading(100, 1, &[("2g2f", 80), ("3g3f", 60), ("4g4f", 15)])]);
    let mut main = row("7g7f", "main");
    main.set("evals", "100,100".into());
    main.set("cond", "known".into());
    main.set("value_kind", "mean:2".into());
    let blocked = row("3g3f", "record");
    let master = [main.clone(), blocked.clone()];
    let s = select(&master, &g, "cmp").unwrap();
    assert_eq!(roles(&s), BTreeMap::from([("2g2f", "alt"), ("4g4f", "bench")]));
    assert_eq!(s.report.iter().find(|r| r[3] == "3g3f").unwrap()[7], "existing");

    main.set("evals", "20,20".into());
    let s = select(&[main.clone(), blocked.clone()], &g, "cmp").unwrap();
    assert_eq!(
        roles(&s),
        BTreeMap::from([("2g2f", "main"), ("7g7f", "alt"), ("4g4f", "bench")])
    );
    let demoted = s.rows.iter().find(|r| r.get("move") == "7g7f").unwrap();
    assert_eq!((demoted.get("evals"), demoted.get("cond")), ("20,20", "known"));

    main.set("source", "team".into());
    let s = select(&[main, blocked], &g, "cmp").unwrap();
    assert_eq!(roles(&s), BTreeMap::from([("2g2f", "alt"), ("4g4f", "bench")]));
}
#[test]
fn numeric_formats_and_quoted_report_fields() {
    for (value, expected) in [
        ("1.234567890125", "1.23456789012"),
        ("0.00001", "1e-05"),
        ("1000000000000", "1e+12"),
        ("999999999999.9", "1e+12"),
        ("0.0001", "0.0001"),
        ("1.5", "1.5"),
        ("-0.0000001", "-1e-07"),
    ] {
        assert_eq!(numbers::display(&numbers::decimal(value).unwrap()).unwrap(), expected);
    }
    assert_eq!(
        numbers::display(&BigRational::new(1.into(), 3.into())).unwrap(),
        "0.333333333333"
    );
    assert_eq!(numbers::node_note(&numbers::decimal("1250000000").unwrap()).unwrap(), "12");
    assert_eq!(numbers::node_note(&numbers::decimal("1350000000").unwrap()).unwrap(), "14");
    let g = group(vec![reading(100, 1, &[("7g7f", 100), ("bad\t\"move", 90)])]);
    let s = select(&[], &g, "cmp").unwrap();
    let bytes = report_bytes(&s.report);
    assert!(String::from_utf8(bytes).unwrap().contains("\"bad\t\"\"move\""));
}
#[test]
fn report_carriage_return_is_quoted_like_python_3_11_and_later_csv() {
    let mut row = std::array::from_fn(|_| String::new());
    row[0] = "a\rb".into();
    let bytes = report_bytes(&[row]);
    assert!(String::from_utf8(bytes).unwrap().contains("\n\"a\rb\"\t"));
}

fn args(dir: &std::path::Path) -> AddReadsArgs {
    AddReadsArgs {
        schema: None,
        master: dir.join("master.tsv"),
        out: dir.join("out.tsv"),
        since: "cmp".into(),
        min_nodes: 0.into(),
        draw_pin: 3.into(),
        alt_gap: 40,
        logs: vec![dir.join("reads.jsonl")],
    }
}
#[test]
fn writes_both_outputs_and_guards_existing_input_and_invalid_tags() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let original = master_table::format_master(&[row("7g7f", "main")]);
    std::fs::write(&a.master, &original).unwrap();
    std::fs::write(&a.logs[0], format!(r#"{{"key":"{HIRATE_KEY}","nodes":100,"ply":1,"multipv":[{{"move":"2g2f","cp":10.0}}]}}"#)).unwrap();
    for tag in ["", " ", "x\t", "x\n", "x\r"] {
        let mut a = args(dir.path());
        a.since = tag.into();
        assert!(run_to(a, &mut Vec::new()).is_err());
        assert!(!dir.path().join("out.tsv").exists());
    }
    let report = dir.path().join("out.tsv.report.tsv");
    std::fs::write(&report, "protected").unwrap();
    assert!(run_to(args(dir.path()), &mut Vec::new()).is_err());
    assert!(!dir.path().join("out.tsv").exists());
    assert_eq!(std::fs::read_to_string(&report).unwrap(), "protected");
    std::fs::remove_file(&report).unwrap();
    for input in [&a.master, &a.logs[0]] {
        let mut a = args(dir.path());
        a.out = input.clone();
        assert!(run_to(a, &mut Vec::new()).is_err());
    }
    let mut out = Vec::new();
    run_to(args(dir.path()), &mut out).unwrap();
    let written = std::fs::read(&a.out).unwrap();
    assert!(String::from_utf8(written.clone()).unwrap().contains("\t10\t"));
    assert!(report.is_file());
    assert!(run_to(args(dir.path()), &mut Vec::new()).is_err());
    assert_eq!(std::fs::read(&a.out).unwrap(), written);
    assert_eq!(std::fs::read_to_string(&a.master).unwrap(), original);
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("target positions: 1; added moves: 1; updated moves: 1")
    );

    apply_diff(&a.master, &a.out);
    let merged = master_table::parse_master(&std::fs::read_to_string(&a.master).unwrap()).unwrap();
    assert_eq!(
        merged
            .iter()
            .map(|row| (row.get("move"), row.get("role")))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([("2g2f", "main"), ("7g7f", "alt")])
    );
}

fn apply_diff(master: &std::path::Path, diff: &std::path::Path) {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        add: super::super::add::AddArgs,
    }
    let apply = Cli::parse_from([
        "add",
        "--master",
        master.to_str().unwrap(),
        "--add",
        diff.to_str().unwrap(),
        "--replace",
        "--apply",
    ]);
    super::super::add::run(apply.add).unwrap();
}

#[test]
fn applying_the_same_reads_twice_leaves_the_master_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let mut unchanged = row("2g2f", "alt");
    for (field, value) in [
        ("evals", "+90"),
        ("nodes", "1.0e9"),
        ("value_kind", "single"),
        ("cond", "known"),
        ("source", "ext"),
        ("lineage", "book:external.db@00000000"),
        ("note", "元の注記"),
    ] {
        unchanged.set(field, value.into());
    }
    let master = [row("7g7f", "main"), unchanged.clone()];
    std::fs::write(&a.master, master_table::format_master(&master)).unwrap();
    std::fs::write(
        &a.logs[0],
        format!(
            r#"{{"key":"{HIRATE_KEY}","nodes":1000000000,"ply":1,"multipv":[{{"move":"7g7f","cp":100}},{{"move":"2g2f","cp":90}},{{"move":"3g3f","cp":50}}]}}"#
        ),
    )
    .unwrap();

    run_to(args(dir.path()), &mut Vec::new()).unwrap();
    apply_diff(&a.master, &a.out);
    let first = std::fs::read_to_string(&a.master).unwrap();
    let rows = master_table::parse_master(&first).unwrap();
    assert_eq!(rows.len(), 3);
    // 値は同じでも読みの記録が無かったので、note に書き足して出所を読みに揃える。cond は値が同じなので残す。
    let refreshed = rows.iter().find(|r| r.get("move") == "2g2f").unwrap();
    assert_eq!(refreshed.get("evals"), "90");
    assert_eq!(refreshed.get("cond"), "known");
    assert_eq!(refreshed.get("source"), "read");
    assert!(refreshed.get("note").starts_with("元の注記。約 "));
    assert_eq!(rows.iter().find(|r| r.get("role") == "main").unwrap().get("evals"), "100");

    let second = dir.path().join("second.tsv");
    let mut stdout = Vec::new();
    run_to(
        AddReadsArgs {
            out: second.clone(),
            ..args(dir.path())
        },
        &mut stdout,
    )
    .unwrap();
    let diff = std::fs::read_to_string(&second).unwrap();
    assert!(master_table::parse_master(&diff).unwrap().is_empty());
    assert!(String::from_utf8(stdout).unwrap().contains("added moves: 0; updated moves: 0"));
    apply_diff(&a.master, &second);
    assert_eq!(std::fs::read_to_string(&a.master).unwrap(), first);
}

#[test]
fn a_gap_of_forty_is_bench() {
    let g = group(vec![
        reading(100, 1, &[("7g7f", 100), ("2g2f", 100), ("3g3f", 60)]),
        reading(101, 1, &[("7g7f", 100), ("2g2f", 61), ("3g3f", 60)]),
    ]);
    let s = select(&[], &g, "cmp").unwrap();
    assert_eq!(
        roles(&s),
        BTreeMap::from([("7g7f", "main"), ("2g2f", "alt"), ("3g3f", "bench"),])
    );
    let s = super::select(&[], &g, "cmp", &Schema::default(), 41).unwrap();
    assert_eq!(roles(&s)["3g3f"], "alt");
}
#[test]
fn invalid_master_leaves_both_outputs_absent() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let mut bad = row("7g7e", "main");
    bad.set("since", String::new());
    std::fs::write(&a.master, master_table::format_master(&[bad])).unwrap();
    std::fs::write(&a.logs[0], "").unwrap();
    let error = run_to(a, &mut Vec::new()).unwrap_err().to_string();
    assert!(error.contains("since") && error.contains("合法手"));
    assert!(!dir.path().join("out.tsv").exists());
    assert!(!dir.path().join("out.tsv.report.tsv").exists());
}

#[test]
fn fractional_cp_errors_without_writing_and_integral_notation_round_trips() {
    for (cp, expected) in [
        ("1.5", None),
        ("15e-1", None),
        ("2e1", Some("20")),
        ("20.0", Some("20")),
        ("1000000000000", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let a = args(dir.path());
        let original = master_table::format_master(&[row("2g2f", "main")]);
        std::fs::write(&a.master, &original).unwrap();
        std::fs::write(&a.logs[0], format!(r#"{{"key":"{HIRATE_KEY}","nodes":100,"ply":1,"draw":{{"b":0}},"multipv":[{{"move":"7g7f","cp":{cp}}}]}}"#)).unwrap();
        let mut out = Vec::new();
        let result = run_to(args(dir.path()), &mut out);
        if let Some(expected) = expected {
            result.unwrap();
            let text = std::fs::read_to_string(&a.out).unwrap();
            let rows = master_table::parse_master(&text).unwrap();
            assert_eq!(rows[0].get("evals"), expected);
            master_table::read_master(&a.out).unwrap();
        } else {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(HIRATE_KEY) && error.contains("7g7f"), "{error}");
            assert!(out.is_empty());
            assert!(!a.out.exists());
            assert!(!dir.path().join("out.tsv.report.tsv").exists());
        }
        assert_eq!(std::fs::read_to_string(&a.master).unwrap(), original);
    }
}

#[test]
fn value_kind_counts_each_moves_actual_readings() {
    let g = group(vec![
        reading(1_000_000_000, 1, &[("7g7f", 10), ("2g2f", 0)]),
        reading(1_000_000_000, 2, &[("7g7f", 10)]),
    ]);
    let selected = select(&[], &g, "test").unwrap();
    let main = selected.rows.iter().find(|r| r.get("move") == "7g7f").unwrap();
    let other = selected.rows.iter().find(|r| r.get("move") == "2g2f").unwrap();
    assert_eq!(main.get("value_kind"), "mean:2");
    assert_eq!(other.get("value_kind"), "single");
    for row in selected.rows {
        assert_eq!(row.get("cond"), "unknown");
        assert_eq!(row.get("lineage"), "");
    }
}

#[test]
fn a_new_read_with_the_same_value_refreshes_the_note() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    std::fs::write(&a.master, master_table::format_master(&[row("7g7f", "main")])).unwrap();
    let line = |second: &str, cp: i32| {
        format!(
            r#"{{"key":"{HIRATE_KEY}","nodes":1000000000,"ply":1,"multipv":[{{"move":"7g7f","cp":100}},{{"move":"{second}","cp":{cp}}},{{"move":"3g3f","cp":50}}]}}"#
        )
    };
    std::fs::write(&a.logs[0], line("2g2f", 90)).unwrap();
    run_to(args(dir.path()), &mut Vec::new()).unwrap();
    apply_diff(&a.master, &a.out);
    let row_of = |text: &str| {
        master_table::parse_master(text)
            .unwrap()
            .into_iter()
            .find(|r| r.get("move") == "2g2f")
            .unwrap()
    };
    let before = row_of(&std::fs::read_to_string(&a.master).unwrap());

    // 2 回目の読みには 2g2f が無いので、2g2f の evals・value_kind は同じまま、読みの回数だけが替わる。
    std::fs::write(&a.logs[0], format!("{}\n{}", line("2g2f", 90), line("5g5f", 80))).unwrap();
    let second = dir.path().join("second.tsv");
    run_to(
        AddReadsArgs {
            out: second.clone(),
            since: "next".into(),
            ..args(dir.path())
        },
        &mut Vec::new(),
    )
    .unwrap();
    apply_diff(&a.master, &second);
    let after = row_of(&std::fs::read_to_string(&a.master).unwrap());
    assert_eq!(after.get("evals"), before.get("evals"));
    assert_eq!(after.get("value_kind"), "single");
    assert_eq!(after.get("since"), "next");
    assert_ne!(after.get("note"), before.get("note"));
    assert!(after.get("note").contains("読み 2 回"));
}

#[test]
fn an_unread_join_main_competes_without_its_value() {
    let g = group(vec![reading(100, 1, &[("7g7f", 100), ("2g2f", 95)])]);
    let master = |evals: &str| {
        let mut main = row("4g4f", "main");
        if !evals.is_empty() {
            main.set("evals", evals.into());
            main.set("cond", "unknown".into());
            main.set("value_kind", "tree:1".into());
        }
        main.set("note", format!("t: {} alt", crate::book_tree::master_table::JOIN_NOTE));
        vec![main]
    };
    let valued = select(&master("500"), &g, "cmp").unwrap();
    let empty = select(&master(""), &g, "cmp").unwrap();
    assert_eq!(roles(&valued), roles(&empty));
    assert_eq!(roles(&valued)["7g7f"], "main");
}
