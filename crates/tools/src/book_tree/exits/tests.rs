use super::super::reply_graph::fixture::{ROOT, after, master_text};
use super::*;
use clap::Parser;
use std::path::Path;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: ExitsArgs,
}

fn args(dir: &Path, own: &str) -> ExitsArgs {
    Cli::try_parse_from([
        "test",
        "--master",
        dir.join("moves.tsv").to_str().unwrap(),
        "--table",
        dir.join("exits.tsv").to_str().unwrap(),
        "--side",
        own,
    ])
    .unwrap()
    .args
}

fn walk(args: &ExitsArgs, initial: &str) -> (usize, Vec<Exit>) {
    let mut index = MasterIndex::open(&args.master, &Schema::load(None).unwrap()).unwrap();
    let mut traversal = traverse(&mut index, args, initial).unwrap();
    let covered = coverage(args).unwrap();
    let mut exits = Vec::new();
    while let Some(mut exit) = traversal.next_exit().unwrap() {
        cover(&mut exit, &covered);
        let mut entries = BTreeMap::new();
        traversal
            .entries(&exit, |entry| {
                entries.insert((entry.key.clone(), entry.mv.clone()), entry.clone());
                Ok(())
            })
            .unwrap();
        exit.entries = entries;
        exits.push(exit);
    }
    (traversal.visited, exits)
}

fn write_master(args: &ExitsArgs, rows: &[(&str, &str, &str, &str)]) {
    std::fs::write(&args.master, master_text(rows)).unwrap();
}

#[test]
fn own_main_opponent_main_and_alt_and_value_sign() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "b");
    let w = after(ROOT, &["5i4h"]);
    let record = after(&w, &["5a6b"]);
    write_master(
        &a,
        &[
            (ROOT, "5i4h", "main", "100"),
            (ROOT, "5i6h", "alt", "200"),
            (&w, "5a5b", "main", "100,200"),
            (&w, "5a4b", "alt", "-50"),
            (&w, "5a6b", "record", "0"),
            (&w, "5a6a", "bench", "0"),
            (&record, "4h3h", "main", "0"),
        ],
    );
    let (visited, exits) = walk(&a, ROOT);
    assert_eq!((visited, exits.len()), (4, 2));
    let main = exits.iter().find(|e| e.entry.mv == "5a5b").unwrap();
    assert_eq!(
        (main.ply, main.entry.value, main.entry.key.as_str()),
        (2, Some(-150), w.as_str())
    );
    assert_eq!(main.entry.source, "read");
    assert_eq!(exits.iter().find(|e| e.entry.mv == "5a4b").unwrap().entry.value, Some(50));
    a.side = Own::W;
    let (_, exits) = walk(&a, ROOT);
    assert_eq!(exits.len(), 2);
    assert!(
        exits
            .iter()
            .any(|e| e.key == after(ROOT, &["5i6h"]) && e.entry.value == Some(200))
    );
    assert!(!exits.iter().any(|e| e.entry.mv == "5a4b"));
}

#[test]
fn breadth_first_shortest_route_and_all_incoming_entries() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "w");
    let long1 = after(ROOT, &["5i6h"]);
    let long2 = after(&long1, &["5a4b"]);
    let long3 = after(&long2, &["6h5h"]);
    let third1 = after(ROOT, &["5i4h"]);
    let third2 = after(&third1, &["5a5b"]);
    let third3 = after(&third2, &["4h4i"]);
    let third4 = after(&third3, &["5b5c"]);
    let third5 = after(&third4, &["4i5h"]);
    let short = after(ROOT, &["5i5h"]);
    let end = after(&short, &["5a5b"]);
    write_master(
        &a,
        &[
            (ROOT, "5i6h", "main", ""),
            (ROOT, "5i5h", "alt", ""),
            (ROOT, "5i4h", "alt", ""),
            (&long1, "5a4b", "main", ""),
            (&long2, "6h5h", "main", "10"),
            (&long3, "4b5b", "main", "40"),
            (&short, "5a5b", "main", "20"),
            (&third1, "5a5b", "main", ""),
            (&third2, "4h4i", "main", ""),
            (&third3, "5b5c", "main", ""),
            (&third4, "4i5h", "main", ""),
            (&third5, "5c5b", "main", "30"),
        ],
    );
    let (_, exits) = walk(&a, ROOT);
    assert_eq!(exits.len(), 1);
    assert_eq!((exits[0].key.as_str(), exits[0].ply), (end.as_str(), 2));
    assert_eq!(exits[0].entry.value, Some(-20));
    assert_eq!(exits[0].entries.len(), 3);
    assert!(table(&exits, "w").contains("4b5b:-40"));
    a.max_ply = 1;
    assert_eq!(walk(&a, ROOT).1.len(), 0);
    a.max_ply = 2;
    assert_eq!(walk(&a, ROOT).1[0].ply, 2);
}

#[test]
fn classification_boundaries_and_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "b");
    a.target_black = Some(100);
    let mut e = Entry {
        value: Some(99),
        kind: "single".into(),
        ..Entry::default()
    };
    assert_eq!(classify(&e, 21, &a), Class::Short);
    e.value = Some(100);
    assert_eq!(classify(&e, 20, &a), Class::WeakShallow);
    assert_eq!(classify(&e, 21, &a), Class::Other);
    e.value = None;
    assert_eq!(classify(&e, 20, &a), Class::NovalueShallow);
    assert_eq!(classify(&e, 21, &a), Class::Other);
    e.value = Some(101);
    for kind in ["single", "unknown", "", "mean:2", "tree:5", "tree:0005"] {
        e.kind = kind.into();
        assert_eq!(classify(&e, 20, &a), Class::WeakShallow, "{kind}");
    }
    for kind in [
        "tree:6",
        "tree:10",
        "tree:0006",
        "tree:9999999999999999999999999",
    ] {
        e.kind = kind.into();
        assert_eq!(classify(&e, 20, &a), Class::Other, "{kind}");
    }
    a.side = Own::W;
    a.target_white = Some(100);
    assert_eq!(classify(&e, 100, &a), Class::Short);
    e.value = Some(100);
    assert_eq!(classify(&e, 100, &a), Class::Short);
    e.value = Some(99);
    assert_eq!(classify(&e, 100, &a), Class::Other);
    a.target_white = None;
    e.value = Some(1000);
    assert_eq!(classify(&e, 100, &a), Class::Other);
}

fn line(id: &str, key: &str, own: &str, depth: usize, hold: bool) -> Line {
    Line {
        group: None,
        id: id.into(),
        root: format!("sfen {key} 1"),
        roots: Vec::new(),
        own: own.into(),
        depth,
        hold,
        priority: 100,
        game: Vec::new(),
        opts: Opts::default(),
        memo: None,
    }
}

#[test]
fn exclusion_last_row_depth_hold_both_roots_and_no_game() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "b");
    write_master(&a, &[(ROOT, "5i4h", "main", "")]);
    let exit = after(ROOT, &["5i4h"]);
    let p1 = dir.path().join("q1.jsonl");
    let p2 = dir.path().join("q2.jsonl");
    let mut game = line("game", ROOT, "b", 6, false);
    game.game = vec![vec!["5i4h".into()]];
    let initial = vec![
        line("held", &exit, "b", 6, true),
        line("shallow", &exit, "b", 5, false),
        line("opposite", &exit, "w", 6, false),
        game,
    ];
    std::fs::write(&p1, format_queue(&initial).unwrap()).unwrap();
    a.exclude_queue = vec![p1.clone()];
    let (_, exits) = walk(&a, ROOT);
    assert!(exits[0].covered_by.is_empty());
    assert_eq!(exits[0].covered_hold, BTreeSet::from(["held".into()]));
    assert_eq!(queue(&exits, &a).unwrap().len(), 1);
    a.skip_covered_hold = true;
    assert!(queue(&exits, &a).unwrap().is_empty());
    let mut both = line("both", &after(ROOT, &["5i6h"]), "bw", 6, false);
    both.roots = vec![format!("sfen {exit} 10")];
    std::fs::write(&p2, format_queue(&[line("held", &exit, "b", 6, false), both]).unwrap())
        .unwrap();
    a.exclude_queue.push(p2.clone());
    let (_, exits) = walk(&a, ROOT);
    assert_eq!(exits[0].covered_by, BTreeSet::from(["both".into(), "held".into()]));
    assert!(exits[0].covered_hold.is_empty());
    assert!(queue(&exits, &a).unwrap().is_empty());
    a.side = Own::W;
    assert!(coverage(&a).unwrap()[&exit].active.contains("both"));
    a.side = Own::B;
    a.exclude_queue = vec![p2.clone(), p1.clone()];
    assert_eq!(walk(&a, ROOT).1[0].covered_by, BTreeSet::from(["both".into()]));
    std::fs::write(
        &p2,
        format_queue(&[
            line("held", &exit, "b", 6, false),
            line("held", &exit, "b", 6, true),
        ])
        .unwrap(),
    )
    .unwrap();
    a.exclude_queue = vec![p2];
    assert_eq!(walk(&a, ROOT).1[0].covered_hold, BTreeSet::from(["held".into()]));
    a.exclude_min_depth = 7;
    let (_, exits) = walk(&a, ROOT);
    assert!(exits[0].covered_by.is_empty());
    assert!(exits[0].covered_hold.is_empty());
}

#[test]
fn rejects_output_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "b");
    write_master(&a, &[]);
    a.table = a.master.clone();
    assert!(a.check().is_err());
    a.table = dir.path().join("out.tsv");
    a.enqueue_out = Some(dir.path().join(".").join("out.tsv"));
    assert!(a.check().is_err());
    a.enqueue_out = None;
    a.exclude_queue = vec![a.table.clone()];
    assert!(a.check().is_err());
}

#[test]
fn external_sort_spills_merges_and_preserves_equal_key_order() {
    fn sorted() -> Vec<(Vec<String>, String)> {
        let mut sorter = Sorter::new();
        for i in (0..20_000).rev() {
            sorter.push(vec![format!("{:05}", i % 3000)], i.to_string()).unwrap();
        }
        let mut reader = sorter.finish().unwrap();
        let mut result = Vec::new();
        while let Some(record) = read_record(&mut reader).unwrap() {
            result.push((record.key, record.value));
        }
        result
    }
    let mut expected: Vec<_> = (0..20_000)
        .rev()
        .map(|i| (vec![format!("{:05}", i % 3000)], i.to_string()))
        .collect();
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(sorted(), expected);
    assert_eq!(sorted(), expected);
}

#[test]
fn seen_merges_each_layer_with_linear_reads_and_first_discovery_order() {
    let size = 6_000;
    let mut seen = Seen::new("position-00000000").unwrap();
    for layer in 0..3 {
        let mut candidates = Sorter::new();
        for i in (0..size).rev() {
            let key = format!("position-{:08}", layer * size / 2 + i);
            for duplicate in 0..2 {
                candidates
                    .push(
                        vec![key.clone(), format!("{:020}", (size - i) * 2 + duplicate)],
                        format!("{i}:{duplicate}"),
                    )
                    .unwrap();
            }
        }
        let before = seen.reads;
        let (mut next, added) = seen.advance(candidates).unwrap();
        let old_count = if layer == 0 {
            1
        } else {
            size + (layer - 1) * size / 2
        };
        assert_eq!(seen.reads - before, old_count + 2 * size);
        assert_eq!(seen.merges, layer + 1);
        assert_eq!(added, if layer == 0 { size - 1 } else { size / 2 });
        let mut count = 0;
        let mut previous = None;
        while let Some(record) = read_record(&mut next).unwrap() {
            assert!(previous.as_ref().is_none_or(|p| p < &record.key));
            assert!(record.value.ends_with(":0"));
            previous = Some(record.key);
            count += 1;
        }
        assert_eq!(count, added);
    }
}

#[test]
fn streamed_outputs_match_collected_order_and_validation_failure_preserves_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path(), "w");
    let one = after(HIRATE_KEY, &["7g7f"]);
    let two = after(HIRATE_KEY, &["2g2f"]);
    write_master(
        &a,
        &[
            (HIRATE_KEY, "7g7f", "main", ""),
            (HIRATE_KEY, "2g2f", "alt", ""),
            (HIRATE_KEY, "5g5f", "alt", ""),
            (&one, "3c3d", "main", "-90"),
            (&two, "8c8d", "main", "-100"),
        ],
    );
    a.target_white = Some(80);
    a.enqueue_class = vec![Class::NovalueShallow, Class::Short];
    let (_, exits) = walk(&a, HIRATE_KEY);
    let expected_table = table(&exits, "w");
    let expected_queue = format_queue(&queue(&exits, &a).unwrap()).unwrap();
    let table_path = a.table.clone();
    let queue_path = dir.path().join("out.jsonl");
    a.enqueue_out = Some(queue_path.clone());
    run(a).unwrap();
    assert_eq!(std::fs::read_to_string(&table_path).unwrap(), expected_table);
    assert_eq!(std::fs::read_to_string(&queue_path).unwrap(), expected_queue);
    let mut a = args(dir.path(), "w");
    a.target_white = Some(80);
    a.priority = MAX_PRIORITY;
    a.enqueue_out = Some(queue_path.clone());
    assert!(run(a).is_err());
    assert_eq!(std::fs::read_to_string(table_path).unwrap(), expected_table);
    assert_eq!(std::fs::read_to_string(queue_path).unwrap(), expected_queue);
}
