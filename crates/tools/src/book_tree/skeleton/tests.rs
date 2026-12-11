use super::*;
use crate::book_tree::master_table::test_row;
use crate::book_tree::reply_graph::fixture::after;

fn row(key: &str, mv: &str, role: &str, evals: &str) -> Row {
    test_row(&[
        ("key", key.into()),
        ("ply", "1".into()),
        ("move", mv.into()),
        ("role", role.into()),
        ("source", "read".into()),
        ("evals", evals.into()),
        ("tier", "wide".into()),
        ("since", "t0".into()),
    ])
}

fn args(dir: &Path, out: &str) -> SkeletonArgs {
    SkeletonArgs {
        master: dir.join("moves.tsv"),
        schema: None,
        lines: dir.join("lines.jsonl"),
        out: dir.join(out),
        threshold: 150,
        settled: 300,
        path_book: vec![],
        path_max_positions: 1000,
        reply_book: vec![],
        skip_replies: vec![],
        since: "t1".into(),
        note: String::new(),
        apply: true,
    }
}

fn setup(dir: &Path, root_eval: &str) -> String {
    let root = after(HIRATE_KEY, &["7g7f", "3c3d"]);
    let rows = [
        row(HIRATE_KEY, "2g2f", "main", "30"),
        row(&root, "2g2f", "main", root_eval),
    ];
    std::fs::write(dir.join("moves.tsv"), master_table::format_master(&rows)).unwrap();
    std::fs::write(
        dir.join("lines.jsonl"),
        r#"{"id":"L1","own":"b","root":"startpos moves 7g7f 3c3d"}"#,
    )
    .unwrap();
    root
}

fn master_rows(dir: &Path) -> Vec<Row> {
    super::super::add::read_table(&dir.join("moves.tsv")).unwrap().0
}

fn find<'a>(rows: &'a [Row], key: &str, mv: &str) -> Option<&'a Row> {
    rows.iter().find(|r| r.get("key") == key && r.get("move") == mv)
}

#[test]
fn partial_line_adds_held_skeleton_and_export_withholds_it() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "200");
    let mut out = Vec::new();
    run_to(args(d.path(), "s1"), &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("lines partial: 1"), "{text}");
    let rows = master_rows(d.path());
    let first = find(&rows, HIRATE_KEY, "7g7f").unwrap();
    assert_eq!(first.get("role"), "bench");
    assert_eq!(first.get("evals"), "");
    assert_eq!(first.get("lineage"), "skeleton:L1,hold:L1");
    let second = find(&rows, &after(HIRATE_KEY, &["7g7f"]), "3c3d").unwrap();
    assert_eq!((second.get("role"), second.get("ply")), ("main", "2"));
    assert!(is_held(second));
    let table = std::fs::read_to_string(d.path().join("s1/lines.tsv")).unwrap();
    assert!(table.lines().nth(1).unwrap().contains("\tpartial\t"), "{table}");

    let mut rows = rows;
    let withheld = withhold(&mut rows).unwrap();
    assert_eq!((withheld.moves, withheld.positions, withheld.promoted), (1, 1, 0));
    assert!(rows.iter().filter(|r| is_held(r)).all(|r| r.get("role") == "bench"));
}

#[test]
fn line_below_threshold_adds_nothing() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "100");
    let before = std::fs::read_to_string(d.path().join("moves.tsv")).unwrap();
    let mut out = Vec::new();
    run_to(args(d.path(), "s1"), &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("lines below: 1"));
    assert_eq!(std::fs::read_to_string(d.path().join("moves.tsv")).unwrap(), before);
}

#[test]
fn open_replies_hold_until_skipped_then_release() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "400");
    let after1 = after(HIRATE_KEY, &["7g7f"]);
    std::fs::write(
        d.path().join("ext.db"),
        format!("#YANEURAOU-DB2016 1.00\nsfen {after1} 2\n3c3d none 10 0 5\n8c8d none 0 0 3\n"),
    )
    .unwrap();
    let mut a = args(d.path(), "s1");
    a.reply_book = vec![d.path().join("ext.db")];
    run_to(a, &mut Vec::new()).unwrap();
    let replies = std::fs::read_to_string(d.path().join("s1/replies.tsv")).unwrap();
    assert_eq!(replies.lines().count(), 2, "{replies}");
    assert!(replies.contains("\t8c8d\t"));
    assert!(master_rows(d.path()).iter().filter(|r| is_skeleton(r)).all(is_held));

    std::fs::write(d.path().join("skip.tsv"), format!("key\tmove\n{after1}\t8c8d\n")).unwrap();
    let mut a = args(d.path(), "s2");
    a.reply_book = vec![d.path().join("ext.db")];
    a.skip_replies = vec![d.path().join("skip.tsv")];
    let mut out = Vec::new();
    run_to(a, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("added moves: 0") && text.contains("hold changes: 2"), "{text}");
    let rows = master_rows(d.path());
    assert_eq!(rows.iter().filter(|r| is_skeleton(r)).count(), 2);
    assert!(!rows.iter().any(is_held));
}

#[test]
fn path_is_found_in_master_before_books() {
    let after1 = after(HIRATE_KEY, &["7g7f"]);
    let root = after(HIRATE_KEY, &["7g7f", "3c3d"]);
    let master = Master::new(vec![
        row(HIRATE_KEY, "2g2f", "main", "30"),
        row(HIRATE_KEY, "7g7f", "bench", ""),
        row(&after1, "3c3d", "main", ""),
    ]);
    let found = find_path(&master, &mut [], &root, 2, 100).unwrap().unwrap();
    assert_eq!((found.moves.join(" "), found.source.as_str()), ("7g7f 3c3d".into(), "master"));
    assert!(find_path(&master, &mut [], &root, 1, 100).unwrap().is_none());
}

#[test]
fn withheld_main_promotes_best_alt() {
    let key = HIRATE_KEY;
    let mut held = row(key, "7g7f", "main", "50");
    held.set("lineage", "skeleton:L1,hold:L1".into());
    let mut rows = vec![
        held,
        row(key, "2g2f", "alt", "5"),
        row(key, "5g5f", "alt", "8"),
        row(key, "1g1f", "alt", ""),
    ];
    let w = withhold(&mut rows).unwrap();
    assert_eq!((w.moves, w.positions, w.promoted), (1, 1, 1));
    assert_eq!(rows[2].get("role"), "main");
    assert_eq!(rows[0].get("role"), "bench");
}
