use super::*;
use serde_json::json;
use tempfile::TempDir;

fn args(dir: &Path) -> QueueReviewArgs {
    let master = dir.join("master.tsv");
    std::fs::write(&master, super::super::master_table::COLUMNS.join("\t") + "\n").unwrap();
    QueueReviewArgs {
        not_ready_out: None,
        not_ready_table: None,
        not_ready_sent: vec![],
        band_per_tree: false,
        box_specs: vec![],
        rate: vec![],
        default_rate: 1.44,
        box_rate: vec![],
        cutoff: "2026-11-08T12:00:00+09:00".parse().unwrap(),
        tree_size: 92,
        walk_table: vec![],
        start_moves: None,
        value_floor: 0.001,
        table: Some(dir.join("review.tsv")),
        boxes: Some(dir.join("boxes.tsv")),
        hold_out: Some(dir.join("hold")),
        prefix: "qrhold".into(),
        hold_class: vec![],
        plan_out: None,
        max_ratio: 0.95,
        box_deadlines: false,
        condition: vec![],
        add: vec![],
        update: vec![],
        update_size: 30,
        bands: vec![9, 26, 60, 120],
        balance_priority: None,
        balance_hours: None,
        move_max_ratio: 1.0,
        move_band_factor: 1.0,
        master: Some(master),
        rerank_table: None,
        rerank_out: None,
        rerank_keep_below: 10,
        rerank_tiers: None,
        group_table: None,
        boost_queue: vec![],
        target_black: 50,
        target_white: 80,
    }
}
use std::path::Path;
fn now() -> DateTime<Utc> {
    "2026-11-08T10:00:00+09:00".parse().unwrap()
}
fn root(moves: &str) -> String {
    format!(
        "sfen {} 1",
        path_keys(&moves.split_whitespace().collect::<Vec<_>>())
            .unwrap()
            .last()
            .unwrap()
    )
}
fn row(id: &str, moves: &str) -> Value {
    json!({"id":id,"root":root(moves),"own":"b","depth":0,"priority":42,"hold":false,
        "memo":format!("walk weight=0.1 moves={moves}; origin=walk"),"opts":{"draw":-70},"game":[]})
}
fn progress(row: &Value, read: u64, requested: u64) -> Value {
    json!({"id":row["id"],"own":row["own"],"priority":row["priority"],"hold":row["hold"],"finished":false,"read":read,"requested":requested})
}
fn fixture_box(dir: &Path, trees: Vec<Value>, workers: Vec<Value>) {
    std::fs::create_dir_all(dir.join("enqueue")).unwrap();
    std::fs::create_dir_all(dir.join("fetch")).unwrap();
    std::fs::write(
        dir.join("fetch/progress.json"),
        json!({"trees":trees,"workers":workers}).to_string(),
    )
    .unwrap();
}
fn enqueue(dir: &Path, file: &str, start: u64, rows: &[Value]) -> u64 {
    let text = rows.iter().map(|r| format!("{r}\n")).collect::<String>();
    std::fs::write(dir.join("enqueue").join(format!("{file}.jsonl")), &text).unwrap();
    let end = start + text.len() as u64;
    std::fs::write(
        dir.join("enqueue").join(format!("{file}.jsonl.receipt")),
        json!({"start":start,"end":end,"lines":rows.len()}).to_string(),
    )
    .unwrap();
    end
}
fn walk(dir: &Path, rows: &str) -> PathBuf {
    let path = dir.join("walk.tsv");
    std::fs::write(&path, format!("side\tstop\tweight\tmoves\n{rows}")).unwrap();
    path
}
fn queued(row: Value) -> Queued {
    let line: Line = serde_json::from_value(row.clone()).unwrap();
    let roots = std::iter::once(&line.root)
        .chain(&line.roots)
        .map(|r| parse_root(r).unwrap().key)
        .collect();
    let primary_root = parse_root(&line.root).unwrap().key;
    Queued {
        primary_root,
        line,
        raw: row,
        roots,
    }
}
fn class(q: &Queued, walk: &Walk) -> (Class, Option<f64>) {
    classify(q, q.roots.first().unwrap(), "b", walk, 0.001, &memo_path(q, &[]))
}

#[test]
fn reach_sums_intermediate_positions_and_out_inherits() {
    let dir = TempDir::new().unwrap();
    let path = walk(
        dir.path(),
        "b\tout\t0.0002\t7g7f 3c3d\nb\town\t0.0003\t7g7f 8c8d\nw\town\t0.9\t7g7f\n",
    );
    let mut a = args(dir.path());
    a.walk_table = vec![format!("b={}", path.display())];
    let w = load_walk(&a, &mut vec![]).unwrap();
    assert_eq!(class(&queued(row("middle", "7g7f")), &w), (Class::ReachPartial, Some(0.0005)));
    assert_eq!(
        class(&queued(row("after", "7g7f 3c3d 2g2f")), &w),
        (Class::BeyondOut, Some(0.0002))
    );
    assert_eq!(class(&queued(row("at", "7g7f 3c3d")), &w), (Class::BeyondOut, Some(0.0002)));
    assert_eq!(class(&queued(row("other", "2g2f")), &w), (Class::NotReached, None));
    a.value_floor = 0.0005;
    let q = queued(row("equal", "7g7f"));
    assert_eq!(
        classify(&q, q.roots.first().unwrap(), "b", &w, a.value_floor, &memo_path(&q, &[])).0,
        Class::ReachHigh
    );
}

#[test]
fn receipt_order_latest_row_duplicates_remaining_and_hold_preservation() {
    let d = TempDir::new().unwrap();
    let a_dir = d.path().join("a");
    let b_dir = d.path().join("b");
    let mut old = row("low", "7g7f");
    old["priority"] = json!(999);
    let low = row("low", "7g7f");
    let seed = {
        let mut r = row("seed", "2g2f");
        r["memo"] = Value::Null;
        r
    };
    let running = row("busy", "7g7f 3c3d");
    let held = {
        let mut r = row("held", "9g9f");
        r["hold"] = json!(true);
        r
    };
    let done = row("done", "1g1f");
    let other = row("other", "7g7f");
    let read = row("read", "2g2f 8c8d");
    let mut done_p = progress(&done, 1, 500);
    done_p["finished"] = json!(true);
    fixture_box(
        &a_dir,
        vec![
            progress(&low, 0, 0),
            progress(&seed, 0, 100),
            progress(&running, 0, 5),
            progress(&held, 0, 1000),
            done_p,
            progress(&other, 0, 0),
            progress(&read, 120, 110),
        ],
        vec![
            json!({"key":parse_root(running["root"].as_str().unwrap()).unwrap().key}),
            json!({"key":null}),
        ],
    );
    let end = enqueue(&a_dir, "z_old", 0, &[old, seed, running, held, done, read]);
    enqueue(&a_dir, "a_new", end, &[low.clone(), other]);
    std::fs::write(a_dir.join("enqueue/unaccepted.jsonl"), "invalid JSON\n").unwrap();
    let dup = row("duplicate", "7g7f");
    fixture_box(&b_dir, vec![progress(&dup, 0, 0)], vec![json!({"key":null})]);
    enqueue(&b_dir, "only", 0, &[dup]);
    let path = walk(d.path(), "b\town\t0.0005\t7g7f\n");
    let mut a = args(d.path());
    a.box_specs = vec![
        format!("A={}", a_dir.display()),
        format!("B={}", b_dir.display()),
    ];
    a.walk_table = vec![format!("b={}", path.display())];
    a.rate = vec!["A=2".into()];
    a.box_rate = vec!["B=10".into()];
    let before = std::fs::read(a_dir.join("enqueue/a_new.jsonl")).unwrap();
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    let table = std::fs::read_to_string(d.path().join("review.tsv")).unwrap();
    let line = table.lines().find(|l| l.starts_with("A\tlow\t")).unwrap();
    assert!(line.contains("\tb\t42\t"));
    assert!(line.ends_with("A:other,B:duplicate;total=2"));
    assert!(!table.contains("\tbusy\t"));
    assert!(!table.contains("\tread\t"));
    let boxes = std::fs::read_to_string(d.path().join("boxes.tsv")).unwrap();
    assert!(boxes.contains("A\t2\t4\t2\t8\t376\t47\t3\n"), "{boxes}");
    assert!(boxes.contains("B\t1\t10\t2\t20\t92\t4.6\t1\n"));
    let holds = std::fs::read_to_string(d.path().join("hold/qrhold_A.jsonl")).unwrap();
    let rows: Vec<Value> = holds.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2);
    let mut expected = low;
    expected["hold"] = json!(true);
    assert_eq!(rows.iter().find(|r| r["id"] == "low").unwrap(), &expected);
    assert_eq!(std::fs::read(a_dir.join("enqueue/a_new.jsonl")).unwrap(), before);
    assert!(String::from_utf8(stdout).unwrap().contains("reach-low: 2"));
}

#[test]
fn bw_hold_is_emitted_once_only_when_both_sides_are_unstarted_and_low() {
    for read in [0, 1] {
        let d = TempDir::new().unwrap();
        let b = d.path().join("b");
        let mut r = row("both", "7g7f");
        r["own"] = json!("bw");
        let mut black = progress(&r, 0, 0);
        black["own"] = json!("b");
        let mut white = progress(&r, read, 0);
        white["own"] = json!("w");
        fixture_box(&b, vec![black, white], vec![]);
        enqueue(&b, "only", 0, std::slice::from_ref(&r));
        let path = walk(d.path(), "b\town\t0.0002\t7g7f\nw\town\t0.0003\t7g7f\n");
        let mut a = args(d.path());
        a.box_specs = vec![format!("B={}", b.display())];
        a.walk_table = vec![
            format!("b={}", path.display()),
            format!("w={}", path.display()),
        ];
        run_at(a, now(), &mut vec![]).unwrap();
        let holds = std::fs::read_to_string(d.path().join("hold/qrhold_B.jsonl")).unwrap();
        if read == 0 {
            assert_eq!(holds.lines().count(), 1);
            let actual: Value = serde_json::from_str(holds.trim()).unwrap();
            r["hold"] = json!(true);
            assert_eq!(actual, r);
        } else {
            assert!(holds.is_empty());
        }
    }
}

#[test]
fn inconsistent_snapshots_and_overlapping_receipts_fail_without_output() {
    for overlap in [false, true] {
        let d = TempDir::new().unwrap();
        let b = d.path().join("b");
        let r = row("id", "7g7f");
        let mut p = progress(&r, 0, 0);
        if !overlap {
            p["priority"] = json!(123);
        }
        fixture_box(&b, vec![p], vec![]);
        enqueue(&b, "first", 0, std::slice::from_ref(&r));
        if overlap {
            enqueue(&b, "second", 0, &[r]);
        }
        let mut a = args(d.path());
        a.box_specs = vec![format!("B={}", b.display())];
        assert!(run_at(a, now(), &mut vec![]).is_err());
        assert!(!d.path().join("review.tsv").exists());
    }
}

fn plan_args(dir: &Path, rows: &[(&str, Vec<Value>)]) -> QueueReviewArgs {
    let mut a = args(dir);
    a.plan_out = Some(dir.join("plan"));
    a.tree_size = 10;
    for (name, rows) in rows {
        let b = dir.join(name);
        fixture_box(
            &b,
            rows.iter()
                .flat_map(|r| {
                    r["own"].as_str().unwrap().chars().map(|own| {
                        let mut tree = progress(r, 0, 0);
                        tree["own"] = json!(own.to_string());
                        tree
                    })
                })
                .collect(),
            vec![],
        );
        enqueue(&b, "only", 0, rows);
        a.box_specs.push(format!("{name}={}", b.display()));
        a.box_rate.push(format!("{name}=10"));
    }
    a
}
fn cargo_rows(dir: &Path, name: &str) -> Vec<Value> {
    let path = dir.join(format!("plan/qrhold_{name}.jsonl"));
    if !path.exists() {
        return vec![];
    }
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
fn input_rows(dir: &Path, name: &str, rows: &[Value]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    path
}
fn plan_table(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("plan/qrhold_plan.tsv")).unwrap()
}

#[test]
fn plan_moves_in_priority_order_and_merges_update_without_changing_definition() {
    let d = TempDir::new().unwrap();
    let mut urgent = row("urgent", "7g7f");
    urgent["priority"] = json!(1);
    let mut later = row("later", "2g2f");
    later["priority"] = json!(200);
    let mut a = plan_args(d.path(), &[("B", vec![]), ("A", vec![urgent.clone(), later.clone()])]);
    a.update_size = 2;
    let mut update = later.clone();
    update["memo"] = json!("new memo");
    update["game"] = json!([["8c8d", "7g7f"]]);
    update["priority"] = json!(999);
    a.update = vec![input_rows(d.path(), "update.jsonl", &[update.clone()])];
    let before = std::fs::read(d.path().join("A/enqueue/only.jsonl")).unwrap();
    run_at(a, now(), &mut vec![]).unwrap();
    let source = cargo_rows(d.path(), "A");
    assert_eq!(source.len(), 1);
    assert_eq!(source[0]["hold"], true);
    let destination = cargo_rows(d.path(), "B");
    assert_eq!(destination.len(), 1);
    later["game"] = update["game"].clone();
    later["memo"] = update["memo"].clone();
    assert_eq!(destination[0], later);
    assert!(plan_table(d.path()).contains("move\tlater\tb\t200\tA\tB\t"));
    assert_eq!(std::fs::read(d.path().join("A/enqueue/only.jsonl")).unwrap(), before);
}

#[test]
fn plan_move_preserves_same_id_in_destination_receipts() {
    let d = TempDir::new().unwrap();
    let moving = row("same", "7g7f");
    let mut existing = row("same", "2g2f");
    existing["hold"] = json!(true);
    let mut a = plan_args(
        d.path(),
        &[
            ("A", vec![moving.clone()]),
            ("B", vec![existing]),
            ("C", vec![]),
        ],
    );
    a.box_rate = vec!["A=1".into(), "B=100".into(), "C=50".into()];
    run_at(a, now(), &mut vec![]).unwrap();
    assert!(cargo_rows(d.path(), "B").is_empty());
    assert_eq!(cargo_rows(d.path(), "C"), [moving]);
    assert!(plan_table(d.path()).contains("move\tsame\tb\t42\tA\tC\t"));
}

#[test]
fn plan_move_preserves_same_id_already_in_plan() {
    let d = TempDir::new().unwrap();
    let first = row("same", "7g7f");
    let mut second = row("same", "2g2f");
    second["priority"] = json!(200);
    let mut a = plan_args(
        d.path(),
        &[
            ("A", vec![first.clone()]),
            ("B", vec![]),
            ("C", vec![second.clone()]),
        ],
    );
    a.box_rate = vec!["A=1".into(), "B=100".into(), "C=1".into()];
    run_at(a, now(), &mut vec![]).unwrap();
    assert_eq!(cargo_rows(d.path(), "B"), [first]);
    second["hold"] = json!(true);
    assert_eq!(cargo_rows(d.path(), "C"), [second]);
}

#[test]
fn plan_holds_low_before_high_priority_and_keeps_important_overflow() {
    let d = TempDir::new().unwrap();
    let low = row("low", "7g7f");
    let mut high = row("high", "2g2f");
    high["priority"] = json!(200);
    let important = row("important", "9g9f");
    let mut a = plan_args(d.path(), &[("A", vec![low, high, important])]);
    a.box_rate = vec!["A=1".into()];
    let w = walk(d.path(), "b\town\t0.0002\t7g7f\n");
    a.walk_table = vec![format!("b={}", w.display())];
    run_at(a, now(), &mut vec![]).unwrap();
    let table = plan_table(d.path());
    let actions: Vec<_> = table.lines().skip(1).map(|l| l.split('\t').next().unwrap()).collect();
    assert_eq!(actions, ["hold-low", "hold-over", "keep-over"]);
    assert_eq!(cargo_rows(d.path(), "A").len(), 2);
}

#[test]
fn plan_shared_extra_root_blocks_other_condition_but_unique_root_can_move() {
    for shared in [false, true] {
        let d = TempDir::new().unwrap();
        let moving = row("moving", "7g7f");
        let mut peer = row("peer", "2g2f");
        peer["hold"] = json!(true);
        if shared {
            peer["roots"] = json!([root("7g7f")]);
        }
        let mut a = plan_args(d.path(), &[("A", vec![moving, peer]), ("B", vec![])]);
        a.box_rate = vec!["A=1".into(), "B=10".into()];
        a.condition = vec!["A=one".into(), "B=two".into()];
        run_at(a, now(), &mut vec![]).unwrap();
        assert_eq!(cargo_rows(d.path(), "B").len(), usize::from(!shared));
        assert_eq!(plan_table(d.path()).contains("keep-over"), shared);
    }
}

#[test]
fn plan_update_uses_live_owner_or_all_held_copies_and_drops_missing() {
    let d = TempDir::new().unwrap();
    let live = row("live", "7g7f");
    let mut copy = live.clone();
    copy["hold"] = json!(true);
    copy["priority"] = json!(777);
    let mut held = row("held", "2g2f");
    held["hold"] = json!(true);
    let mut a = plan_args(
        d.path(),
        &[
            ("A", vec![live.clone(), held.clone()]),
            ("B", vec![copy, held.clone()]),
        ],
    );
    a.box_rate = vec!["A=100".into(), "B=100".into()];
    let mut update = live;
    update["memo"] = json!("new");
    update["priority"] = json!(123);
    a.update = vec![input_rows(
        d.path(),
        "updates",
        &[update, held, row("missing", "9g9f")],
    )];
    run_at(a, now(), &mut vec![]).unwrap();
    let a_rows = cargo_rows(d.path(), "A");
    assert_eq!(a_rows.len(), 2);
    assert_eq!(a_rows[0]["priority"], 42);
    assert_eq!(a_rows[0]["memo"], "new");
    assert_eq!(cargo_rows(d.path(), "B").len(), 1);
    let table = plan_table(d.path());
    assert_eq!(table.matches("update-held\t").count(), 2);
    assert!(table.contains("drop-update\tmissing"));
}

#[test]
fn plan_adds_by_priority_groups_roots_and_holds_when_full() {
    let d = TempDir::new().unwrap();
    let mut a = plan_args(d.path(), &[("B", vec![]), ("A", vec![])]);
    a.condition = vec!["A=one".into(), "B=two".into()];
    let mut first = row("first", "7g7f");
    first["priority"] = json!(1);
    let second = row("second", "7g7f");
    let third = row("third", "2g2f");
    a.add = vec![input_rows(d.path(), "adds", &[second, third, first])];
    run_at(a, now(), &mut vec![]).unwrap();
    let rows = cargo_rows(d.path(), "A");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "first");
    assert_eq!(rows[0]["hold"], false);
    assert_eq!(rows[1]["id"], "second");
    assert_eq!(rows[1]["hold"], true);
    assert_eq!(cargo_rows(d.path(), "B")[0]["id"], "third");
    assert!(plan_table(d.path()).contains("add-hold\tsecond"));
}

#[test]
fn plan_is_deterministic_rejects_existing_cargo_and_duplicate_add_ids() {
    let d = TempDir::new().unwrap();
    let r = row("existing", "7g7f");
    let mut a = plan_args(d.path(), &[("B", vec![]), ("A", vec![r.clone()])]);
    let input = input_rows(d.path(), "adds", &[row("new", "2g2f")]);
    a.add = vec![input.clone()];
    run_at(a, now(), &mut vec![]).unwrap();
    let table = plan_table(d.path());
    let b_bytes = std::fs::read(d.path().join("plan/qrhold_B.jsonl")).unwrap();
    let mut a = args(d.path());
    a.box_specs = vec![
        format!("A={}", d.path().join("A").display()),
        format!("B={}", d.path().join("B").display()),
    ];
    a.plan_out = Some(d.path().join("plan"));
    a.tree_size = 10;
    a.box_rate = vec!["A=10".into(), "B=10".into()];
    a.add = vec![input];
    assert!(run_at(a, now(), &mut vec![]).is_err());
    assert_eq!(plan_table(d.path()), table);
    std::fs::remove_dir_all(d.path().join("plan")).unwrap();
    let mut a = args(d.path());
    a.box_specs = vec![
        format!("A={}", d.path().join("A").display()),
        format!("B={}", d.path().join("B").display()),
    ];
    a.plan_out = Some(d.path().join("plan"));
    a.tree_size = 10;
    a.box_rate = vec!["A=10".into(), "B=10".into()];
    a.add = vec![d.path().join("adds")];
    run_at(a, now(), &mut vec![]).unwrap();
    assert_eq!(plan_table(d.path()), table);
    assert_eq!(std::fs::read(d.path().join("plan/qrhold_B.jsonl")).unwrap(), b_bytes);
    std::fs::remove_dir_all(d.path().join("plan")).unwrap();
    let mut a = args(d.path());
    a.box_specs = vec![format!("A={}", d.path().join("A").display())];
    a.plan_out = Some(d.path().join("plan"));
    a.add = vec![input_rows(d.path(), "duplicate", &[r])];
    assert!(run_at(a, now(), &mut vec![]).is_err());
    assert!(!d.path().join("plan").exists());
}

#[test]
fn plan_does_not_move_read_or_running_trees_and_zero_capacity_add_is_held() {
    let d = TempDir::new().unwrap();
    let read = row("read", "7g7f");
    let running = row("running", "2g2f");
    let mut a = plan_args(d.path(), &[("A", vec![read.clone(), running.clone()]), ("B", vec![])]);
    fixture_box(
        &d.path().join("A"),
        vec![progress(&read, 1, 0), progress(&running, 0, 0)],
        vec![json!({"key":parse_root(running["root"].as_str().unwrap()).unwrap().key})],
    );
    a.box_rate = vec!["A=0".into(), "B=0".into()];
    a.add = vec![input_rows(d.path(), "adds", &[row("new", "9g9f")])];
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    assert_eq!(cargo_rows(d.path(), "A").len(), 1);
    assert_eq!(cargo_rows(d.path(), "A")[0]["id"], "new");
    assert_eq!(cargo_rows(d.path(), "A")[0]["hold"], true);
    assert!(!d.path().join("plan/qrhold_B.jsonl").exists());
    assert!(String::from_utf8(stdout).unwrap().contains("B: 計画 残り/読める量=inf → inf"));
}

#[test]
fn rerank_shelved_moved_running_and_latest_raw_rows() {
    let d = TempDir::new().unwrap();
    let mut shelved = row("shelved", "7g7f");
    shelved["hold"] = json!(true);
    let mut moved = row("moved", "2g2f");
    moved["hold"] = json!(true);
    let mut destination = moved.clone();
    destination["hold"] = json!(false);
    let mut running_held = shelved.clone();
    running_held["id"] = json!("running-held");
    let running = row("running", "9g9f");
    let done = row("done", "1g1f");
    let failed = row("failed", "3g3f");
    let mut latest = row("latest", "8g8f");
    latest.as_object_mut().unwrap().remove("opts");
    latest.as_object_mut().unwrap().remove("game");
    latest["memo"] = json!("moves=invalid");
    let mut a = plan_args(
        d.path(),
        &[
            (
                "Z",
                vec![
                    shelved.clone(),
                    moved.clone(),
                    running_held.clone(),
                    running.clone(),
                    done.clone(),
                    failed.clone(),
                    latest.clone(),
                ],
            ),
            ("A", vec![shelved.clone(), destination.clone()]),
        ],
    );
    let mut done_p = progress(&done, 0, 0);
    done_p["finished"] = json!(true);
    let mut failed_p = progress(&failed, 0, 0);
    failed_p["failed"] = json!(true);
    fixture_box(
        &d.path().join("Z"),
        vec![
            progress(&shelved, 0, 0),
            progress(&moved, 0, 0),
            progress(&running_held, 1, 0),
            progress(&running, 1, 0),
            done_p,
            failed_p,
            progress(&latest, 0, 0),
        ],
        vec![],
    );
    for entry in std::fs::read_dir(d.path().join("Z/enqueue")).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    let mut old = latest.clone();
    old["priority"] = json!(100);
    old["memo"] = json!("old memo");
    let end = enqueue(
        &d.path().join("Z"),
        "z-old",
        0,
        &[
            old,
            shelved.clone(),
            moved,
            running_held,
            running,
            done,
            failed,
        ],
    );
    enqueue(&d.path().join("Z"), "a-new", end, &[latest.clone()]);
    a.plan_out = None;
    a.table = None;
    a.boxes = None;
    a.hold_out = None;
    a.rerank_table = Some(d.path().join("rerank.tsv"));
    a.rerank_out = Some(d.path().join("rerank"));
    a.walk_table = vec![format!(
        "b={}",
        walk(d.path(), "b\town\t0.005\t7g7f\n").display()
    )];
    run_at(a, now(), &mut vec![]).unwrap();
    let text = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
    assert!(text.contains("Z\tshelved\tb\theld"));
    assert!(!text.contains("A\tshelved"));
    assert!(!text.contains("Z\tmoved"));
    assert!(text.contains("A\tmoved\tb\tqueued"));
    assert!(!text.contains("\tdone\t") && !text.contains("\tfailed\t"));
    assert!(text.contains("\tB\t42\t40\ttrue\ttrue\ttrue\t1\t"));
    assert!(text.contains("\tD\t42\t42\tfalse\tfalse\tfalse\t1\t"));
    let rows: Vec<Value> = std::fs::read_to_string(d.path().join("rerank/qrhold_rerank_Z.jsonl"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    latest["hold"] = json!(true);
    assert!(rows.contains(&latest), "{rows:?}");
    assert!(!d.path().join("review.tsv").exists());
}

#[test]
fn rerank_failing_walk_values_sides_start_and_boost_roots() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("values.tsv");
    std::fs::write(&path, "side\tstop\tweight\tmoves\tentry_value_black\nb\tout\t0.005\t7g7f 3c3d\t49\nb\tout\t0.1\t7g7f 8c8d\t50\nw\tout\t0.006\t7g7f 3c3d\t81\nw\tout\t0.1\t7g7f 8c8d\t80\nw\tout\t0.2\t7g7f 4c4d\t79\nb\town\t0.1\t7g7f\t\n").unwrap();
    let mut a = args(d.path());
    a.rerank_table = Some(d.path().join("rerank.tsv"));
    a.start_moves = Some("7g7f".into());
    a.walk_table = vec![
        format!("b={}", path.display()),
        format!("w={}", path.display()),
    ];
    let w = load_walk(&a, &mut vec![]).unwrap();
    let key = parse_root(&root("7g7f")).unwrap().key;
    assert_eq!(w.failing[&("b".into(), key.clone())], 0.005);
    assert!((w.failing[&("w".into(), key.clone())] - 0.106).abs() < 1e-12);
    let boundary = parse_root(&root("7g7f 8c8d")).unwrap().key;
    assert_eq!(w.failing[&("w".into(), boundary)], 0.1);
    let reached = parse_root(&root("7g7f 4c4d")).unwrap().key;
    assert!(!w.failing.contains_key(&("w".into(), reached)));
    assert!(!w.failing.contains_key(&("b".into(), HIRATE_KEY.into())));
    let old = walk(d.path(), "b\town\t0.1\t7g7f\n");
    a.walk_table = vec![format!("b={}", old.display())];
    assert!(load_walk(&a, &mut vec![]).unwrap().failing.is_empty());

    let mut boost = row("boost", "7g7f");
    boost["roots"] = json!([root("2g2f")]);
    let boost_path = input_rows(d.path(), "boost", &[boost]);
    let mut a = plan_args(d.path(), &[("A", vec![row("primary", "7g7f"), row("extra", "2g2f")])]);
    a.plan_out = None;
    a.rerank_table = Some(d.path().join("rerank.tsv"));
    a.walk_table = vec![format!("b={}", old.display())];
    a.boost_queue = vec![boost_path];
    run_at(a, now(), &mut vec![]).unwrap();
    let text = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
    assert_eq!(text.lines().filter(|l| l.contains("\ttrue\tA\t")).count(), 2);
}

#[test]
fn rerank_completed_destination_excludes_only_matching_side() {
    for status in ["finished", "failed"] {
        for own in ["b", "bw"] {
            let d = TempDir::new().unwrap();
            let mut source = row("moved", "7g7f");
            source["own"] = json!(own);
            source["hold"] = json!(true);
            let mut destination = source.clone();
            destination["hold"] = json!(false);
            let mut a =
                plan_args(d.path(), &[("A", vec![source]), ("B", vec![destination.clone()])]);
            let mut done = progress(&destination, 0, 0);
            done["own"] = json!("b");
            done[status] = json!(true);
            let mut trees = vec![done];
            if own == "bw" {
                let mut white = progress(&destination, 0, 0);
                white["own"] = json!("w");
                trees.push(white);
            }
            fixture_box(&d.path().join("B"), trees, vec![]);
            a.plan_out = None;
            a.table = None;
            a.boxes = None;
            a.hold_out = None;
            a.rerank_table = Some(d.path().join("rerank.tsv"));
            a.rerank_out = Some(d.path().join("rerank"));
            let walk_path = walk(d.path(), "b\town\t0.01\t7g7f\nw\town\t0.01\t7g7f\n");
            a.walk_table = vec![
                format!("b={}", walk_path.display()),
                format!("w={}", walk_path.display()),
            ];
            run_at(a, now(), &mut vec![]).unwrap();
            let table = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
            assert!(!table.contains("\tmoved\tb\t"), "{table}");
            assert_eq!(table.lines().count(), if own == "bw" { 2 } else { 1 });
            assert!(
                std::fs::read_to_string(d.path().join("rerank/qrhold_rerank_A.jsonl"))
                    .unwrap()
                    .is_empty()
            );
            let updates =
                std::fs::read_to_string(d.path().join("rerank/qrhold_rerank_B.jsonl")).unwrap();
            if own == "bw" {
                assert!(table.contains("B\tmoved\tw\t"));
                let update: Value = serde_json::from_str(&updates).unwrap();
                assert_eq!(update["priority"], 40);
            } else {
                assert!(updates.is_empty());
            }
        }
    }
}

#[test]
fn rerank_aligns_group_to_its_smallest_live_priority_and_group_table_compares() {
    let d = TempDir::new().unwrap();
    let grouped = |id: &str, moves: &str, priority: u32, hold: bool| {
        let mut r = row(id, moves);
        r["priority"] = json!(priority);
        r["hold"] = json!(hold);
        r["group"] = json!("x");
        r
    };
    let mut lone = row("lone", "5g5f");
    lone["priority"] = json!(45);
    let rows = vec![
        grouped("g1", "7g7f", 50, false),
        grouped("g2", "2g2f", 120, false),
        grouped("g3", "6g6f", 5, true),
        lone,
    ];
    let mut a = plan_args(d.path(), &[("A", rows)]);
    a.plan_out = None;
    a.table = None;
    a.boxes = None;
    a.hold_out = None;
    a.group_table = Some(d.path().join("groups.tsv"));
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    let current = std::fs::read_to_string(d.path().join("groups.tsv")).unwrap();
    assert_eq!(
        current,
        "group\tbasis\ttrees\theld\tboxes\tpriority_min\tpriority_max\tfull\tpart\tnone\tremaining\n\
         x\tcurrent\t2\t1\tA\t50\t120\t1\t0\t1\t20\n"
    );
    let mut a = plan_args(d.path(), &[]);
    a.plan_out = None;
    a.table = None;
    a.boxes = None;
    a.hold_out = None;
    a.tree_size = 10;
    a.box_specs = vec![format!("A={}", d.path().join("A").display())];
    a.box_rate = vec!["A=10".into()];
    a.group_table = Some(d.path().join("groups2.tsv"));
    a.rerank_table = Some(d.path().join("rerank.tsv"));
    a.rerank_out = Some(d.path().join("rerank"));
    a.walk_table = vec![format!(
        "b={}",
        walk(d.path(), "b\town\t0.005\t7g7f\nb\town\t0.0005\t2g2f\nb\town\t0.0005\t5g5f\n")
            .display()
    )];
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    let stdout = String::from_utf8(stdout).unwrap();
    assert!(stdout.contains("上げる=2 下げる=0 (うち group 揃え=1)"), "{stdout}");
    assert!(
        stdout.contains("group (current): 1 組、全部読み切る=0 手が付かない=0 混在=1 全部 hold=0"),
        "{stdout}"
    );
    assert!(
        stdout.contains("group (rerank): 1 組、全部読み切る=1 手が付かない=0 混在=0 全部 hold=0"),
        "{stdout}"
    );
    let table = std::fs::read_to_string(d.path().join("groups2.tsv")).unwrap();
    assert!(
        table.ends_with(
            "x\tcurrent\t2\t1\tA\t50\t120\t1\t0\t1\t20\nx\trerank\t2\t1\tA\t40\t40\t2\t0\t0\t20\n"
        ),
        "{table}"
    );
    let rerank = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
    assert!(
        rerank.lines().any(|l| l.starts_with("A\tg2\t")
            && l.contains("\tD\t120\t40\t")
            && l.ends_with("\tx\t\t40\t")),
        "{rerank}"
    );
    assert!(
        rerank
            .lines()
            .any(|l| l.starts_with("A\tg3\t") && l.contains("\t5\t5\ttrue\ttrue\t")),
        "{rerank}"
    );
    let out: Vec<Value> = std::fs::read_to_string(d.path().join("rerank/qrhold_rerank_A.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let g2 = out.iter().find(|r| r["id"] == "g2").unwrap();
    assert_eq!((g2["priority"].clone(), g2["group"].clone()), (json!(40), json!("x")));
}

#[test]
fn plan_balance_moves_urgent_band_and_reports_band_hours() {
    let d = TempDir::new().unwrap();
    let with = |id: &str, moves: &str, priority: u32| {
        let mut r = row(id, moves);
        r["priority"] = json!(priority);
        r
    };
    let mut a = plan_args(
        d.path(),
        &[
            ("A", vec![with("u1", "7g7f", 5), with("u2", "2g2f", 6)]),
            ("B", vec![]),
        ],
    );
    a.box_rate = vec!["A=20".into(), "B=40".into()];
    a.balance_priority = Some(26);
    a.balance_hours = Some(0.5);
    run_at(a, now(), &mut vec![]).unwrap();
    let table = plan_table(d.path());
    assert!(table.contains("balance\tu2\tb\t6\tA\tB\tband-hours"), "{table}");
    let bands = std::fs::read_to_string(d.path().join("plan/qrhold_bands.tsv")).unwrap();
    let mut lines = bands.lines();
    assert_eq!(
        lines.next(),
        Some(
            "box\tpriority_lo\tpriority_hi\tbefore_remaining\tbefore_hours\tafter_remaining\tafter_hours\tcutoff_hours"
        )
    );
    assert_eq!(lines.next(), Some("A\t0\t9\t20\t1\t10\t0.5\t2"));
    assert_eq!(lines.nth(3), Some("A\t121\t\t0\t1\t0\t0.5\t2"));
    assert_eq!(lines.next(), Some("B\t0\t9\t0\t0\t10\t0.25\t2"));
}

fn rerank_only(a: &mut QueueReviewArgs, d: &Path, walk_rows: &str) {
    a.plan_out = None;
    a.table = None;
    a.boxes = None;
    a.hold_out = None;
    a.rerank_table = Some(d.join("rerank.tsv"));
    a.rerank_out = Some(d.join("rerank"));
    a.walk_table = vec![format!("b={}", walk(d, walk_rows).display())];
}
fn rerank_rows(d: &Path, name: &str) -> Vec<Value> {
    std::fs::read_to_string(d.join(format!("rerank/qrhold_rerank_{name}.jsonl")))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn rerank_keeps_hold_when_renamed_copy_shares_root_and_side() {
    let d = TempDir::new().unwrap();
    let mut orig = row("orig", "7g7f");
    orig["hold"] = json!(true);
    let mut renamed = row("renamed", "7g7f");
    renamed["own"] = json!("bw");
    let mut lone = row("lone", "2g2f");
    lone["hold"] = json!(true);
    let mut white = row("white", "2g2f");
    white["own"] = json!("w");
    let mut bw_orig = row("bw_orig", "6g6f");
    bw_orig["own"] = json!("bw");
    bw_orig["hold"] = json!(true);
    let b_copy = row("b_copy", "6g6f");
    let mut pair1 = row("pair1", "5g5f");
    pair1["hold"] = json!(true);
    let mut pair2 = pair1.clone();
    pair2["id"] = json!("pair2");
    let mut bw_d = row("bw_d", "3g3f");
    bw_d["own"] = json!("bw");
    bw_d["hold"] = json!(true);
    let act_copy = row("act_copy", "3g3f");
    let mut a = plan_args(
        d.path(),
        &[
            ("Z", vec![orig, lone, bw_orig, pair1, bw_d]),
            ("A", vec![renamed, white, b_copy, pair2, act_copy]),
        ],
    );
    rerank_only(
        &mut a,
        d.path(),
        "b\town\t0.005\t7g7f\nb\town\t0.005\t2g2f\nb\town\t0.005\t6g6f\nb\town\t0.005\t5g5f\n",
    );
    let white_dir = d.path().join("white");
    std::fs::create_dir_all(&white_dir).unwrap();
    a.walk_table.push(format!(
        "w={}",
        walk(&white_dir, "w\town\t0.005\t6g6f\nw\town\t0.005\t3g3f\n").display()
    ));
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    let table = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
    assert!(
        table.lines().any(|l| l.starts_with("Z\torig\tb\theld\t")
            && l.contains("\ttrue\ttrue\ttrue\t")
            && l.ends_with("\tA:renamed")),
        "{table}"
    );
    assert!(
        table.lines().any(|l| l.starts_with("Z\tlone\tb\theld\t") && l.ends_with("\t")),
        "{table}"
    );
    let rows = rerank_rows(d.path(), "Z");
    let holds: Vec<_> = rows
        .iter()
        .map(|r| (r["id"].as_str().unwrap(), r["hold"].as_bool().unwrap()))
        .collect();
    // bw の行は後手側に写しが無くても、先手側の写しで行ごと hold を残す。
    // 写しのある先手側が D (もとから hold のまま) でも同じ。
    // 2 本とも hold の写しは --box の順で最初の Z:pair1 だけを外す。
    assert_eq!(
        holds,
        vec![
            ("bw_d", true),
            ("bw_orig", true),
            ("lone", false),
            ("orig", true),
            ("pair1", false)
        ]
    );
    assert!(
        table
            .lines()
            .any(|l| l.starts_with("A\tpair2\tb\theld\t") && l.ends_with("\tZ:pair1")),
        "{table}"
    );
    assert!(
        rerank_rows(d.path(), "A")
            .iter()
            .any(|r| r["id"] == "pair2" && r["hold"] == true)
    );
    assert!(
        String::from_utf8(stdout)
            .unwrap()
            .contains("名前を変えた写しがあるので hold を外さない=4")
    );
}

#[test]
fn rerank_tiers_apply_first_matching_row_to_live_lines_only() {
    let d = TempDir::new().unwrap();
    let with = |id: &str, moves: &str, priority: u32, hold: bool| {
        let mut r = row(id, moves);
        r["priority"] = json!(priority);
        r["hold"] = json!(hold);
        r
    };
    let mut a = plan_args(
        d.path(),
        &[(
            "A",
            vec![
                {
                    let mut r = with("x49br_1", "7g7f", 8, false);
                    r["group"] = json!("old");
                    r
                },
                with("x49br_2", "2g2f", 30, false),
                with("x58i8_1", "6g6f", 50, false),
                with("x58i8_2", "5g5f", 4, false),
                with("x58i8_3", "1g1f", 4, true),
                with("other", "9g9f", 120, false),
            ],
        )],
    );
    rerank_only(
        &mut a,
        d.path(),
        "b\town\t0.005\t7g7f\nb\town\t0.005\t2g2f\nb\town\t0.005\t6g6f\nb\town\t0.005\t4g4f\n",
    );
    let white_dir = d.path().join("white");
    std::fs::create_dir_all(&white_dir).unwrap();
    a.walk_table
        .push(format!("w={}", walk(&white_dir, "w\town\t0.005\t9g9f\n").display()));
    let mut added = with("x58i8_new", "4g4f", 50, false);
    added["own"] = json!("bw");
    let add = d.path().join("add.jsonl");
    std::fs::write(&add, format!("{added}\n")).unwrap();
    a.add = vec![add];
    a.group_table = Some(d.path().join("groups.tsv"));
    let tiers = d.path().join("tiers.tsv");
    std::fs::write(
        &tiers,
        "name\tmatch\tclass\told_priority\tpriority\tgroup\n\
         new\tx58i8_new\tB\t*\t=5\tnewgrp\n\
         prop\tx49br*\t*\t..8\t=2\tprop\n\
         seed\tx58i8*\tABC\t*\t=3\t\n\
         seed-d\tx58i8*\tD\t..4\t=13\t\n\
         rest\t*\t*\t*\tkeep\t\n",
    )
    .unwrap();
    a.rerank_tiers = Some(tiers);
    let mut stdout = Vec::new();
    run_at(a, now(), &mut stdout).unwrap();
    let table = std::fs::read_to_string(d.path().join("rerank.tsv")).unwrap();
    let line = |id: &str| {
        table
            .lines()
            .find(|l| l.split('\t').nth(1) == Some(id))
            .unwrap_or_else(|| panic!("{id}: {table}"))
            .split('\t')
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let cols = |id: &str| {
        let l = line(id);
        (
            l[10].clone(),
            l[11].clone(),
            l[12].clone(),
            l[18].clone(),
            l[19].clone(),
            l[20].clone(),
        )
    };
    let s = |v: &str| v.to_owned();
    assert_eq!(cols("x49br_1"), (s("B"), s("8"), s("2"), s("prop"), s("prop"), s("8")));
    assert_eq!(cols("x49br_2"), (s("B"), s("30"), s("30"), s(""), s("rest"), s("30")));
    assert_eq!(cols("x58i8_1"), (s("B"), s("50"), s("3"), s(""), s("seed"), s("40")));
    assert_eq!(cols("x58i8_2"), (s("D"), s("4"), s("13"), s(""), s("seed-d"), s("4")));
    assert_eq!(cols("x58i8_3"), (s("D"), s("4"), s("4"), s(""), s(""), s("4")));
    // 再採点で hold を付けた行は段を当てず、受付の priority のまま。
    assert_eq!(cols("other"), (s("D"), s("120"), s("120"), s(""), s(""), s("120")));
    let rows = rerank_rows(d.path(), "A");
    let got: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap(),
                r["priority"].as_u64().unwrap(),
                r["hold"].as_bool().unwrap(),
                r["group"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("other", 120, true, None),
            ("x49br_1", 2, false, Some("prop")),
            ("x58i8_1", 3, false, None),
            ("x58i8_2", 13, false, None),
        ]
    );
    let stdout = String::from_utf8(stdout).unwrap();
    assert!(
        stdout.contains("段 (受付行): new=1 prop=1 rest=1 seed=1 seed-d=1、当たらない=0"),
        "{stdout}"
    );
    // bw の --add の行は先後の良い方の区分 (先手 B・後手 D) で照合し、group も書き換える。
    let added: Vec<Value> =
        std::fs::read_to_string(d.path().join("rerank/qrhold_rerank-add.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    assert_eq!(
        (added[0]["priority"].as_u64(), added[0]["group"].as_str()),
        (Some(5), Some("newgrp"))
    );
    let groups = std::fs::read_to_string(d.path().join("groups.tsv")).unwrap();
    assert!(groups.contains("old\tcurrent\t1\t0\tA\t8\t8\t"), "{groups}");
    assert!(groups.contains("prop\trerank\t1\t0\tA\t2\t2\t"), "{groups}");
    assert!(groups.contains("old\trerank\t0\t0\t"), "{groups}");
}

fn status_file(dir: &Path, statuses: &[Value]) {
    std::fs::write(dir.join("fetch/targets.status.json"), json!({"targets":statuses}).to_string())
        .unwrap();
}
fn status(r: &Value, state: &str, read: u64, required: u64) -> Value {
    json!({"id":r["id"],"own":r["own"],"state":state,"read":read,"required":required})
}

#[test]
fn not_ready_last_receipt_root_matching_sent_and_cutoff() {
    let d = TempDir::new().unwrap();
    let b = d.path().join("box");
    let mut send = row("send", "7g7f");
    send["opts"]["rounds"] = json!(3);
    let mut updated = send.clone();
    updated["game"] = json!([["3c3d"]]);
    updated["memo"] = json!("latest");
    let mut no_opts = row("old", "2g2f");
    no_opts.as_object_mut().unwrap().remove("opts");
    let sent = row("sent", "9g9f");
    let mut covered = row("covered", "1g1f");
    covered["root"] = json!("startpos moves 1g1f");
    let copy = row("copy", "1g1f");
    let mut late = row("late", "8g8f");
    late["priority"] = json!(100);
    let mut busy = row("busy", "6g6f");
    busy["priority"] = json!(90);
    let mut continued = row("continued", "5g5f");
    continued["opts"]["rounds"] = json!(6);
    let rows = vec![
        send.clone(),
        no_opts.clone(),
        sent.clone(),
        covered.clone(),
        copy.clone(),
        late.clone(),
        busy.clone(),
        continued.clone(),
    ];
    fixture_box(&b, rows.iter().map(|r| progress(r, 0, 0)).collect(), vec![]);
    let end = enqueue(&b, "a", 0, &rows);
    enqueue(&b, "b", end, &[updated.clone()]);
    status_file(
        &b,
        &[
            status(&send, "NOT_READY", 10, 20),
            status(&no_opts, "NOT_READY", 0, 0),
            status(&sent, "NOT_READY", 0, 0),
            status(&covered, "NOT_READY", 0, 0),
            status(&copy, "DONE", 92, 92),
            status(&late, "NOT_READY", 0, 0),
            status(&busy, "QUEUED", 0, 1000),
            status(&continued, "NOT_READY", 0, 0),
        ],
    );
    let sent_path = d.path().join("sent.jsonl");
    std::fs::write(&sent_path, "{\"id\":\"sent\"}\n").unwrap();
    let mut a = args(d.path());
    a.table = None;
    a.boxes = None;
    a.hold_out = None;
    a.not_ready_out = Some(d.path().join("nr"));
    a.not_ready_table = Some(d.path().join("nr.tsv"));
    a.not_ready_sent = vec![sent_path];
    a.box_specs = vec![format!("a={}", b.display())];
    a.box_rate = vec!["a=100".into()];
    a.band_per_tree = true;
    run_at(a, now(), &mut Vec::new()).unwrap();
    let output = std::fs::read_to_string(d.path().join("nr/qrhold_not_ready_a.jsonl")).unwrap();
    let result: Vec<Value> = output.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
    updated["opts"]["rounds"] = json!(6);
    assert_eq!(result, vec![updated]);
    let table = std::fs::read_to_string(d.path().join("nr.tsv")).unwrap();
    for label in [
        "送る\t",
        "opts なし\t",
        "直前に送った\t",
        "手当て済み\t",
        "帯で回らない\t",
        "続きを積んだ後も NOT_READY\t",
    ] {
        assert!(table.contains(label), "{label}: {table}");
    }
    assert!(d.path().join("nr/qrhold_band_per_tree.tsv").exists());
}

#[test]
fn not_ready_copies_require_done_or_live_nonheld_active_same_own() {
    for (state, hold, ended, own, blocks) in [
        ("DONE", true, true, "b", true),
        ("RUNNING", false, false, "b", true),
        ("QUEUED", false, false, "b", true),
        ("RUNNING", true, false, "b", false),
        ("QUEUED", false, true, "b", false),
        ("NOT_READY", false, false, "b", false),
        ("DONE", false, false, "w", false),
    ] {
        let d = TempDir::new().unwrap();
        let a_dir = d.path().join("a");
        let b_dir = d.path().join("b");
        let source = row("source", "7g7f");
        let mut copy = row("nr_copy", "7g7f");
        copy["hold"] = json!(hold);
        copy["own"] = json!(own);
        for (dir, r, state) in [(&a_dir, &source, "NOT_READY"), (&b_dir, &copy, state)] {
            fixture_box(dir, vec![progress(r, 0, 0)], vec![]);
            enqueue(dir, "a", 0, std::slice::from_ref(r));
            status_file(dir, &[status(r, state, 0, 0)]);
        }
        if ended {
            std::fs::write(b_dir.join("END"), "done").unwrap();
        }
        let mut a = args(d.path());
        a.table = None;
        a.boxes = None;
        a.hold_out = None;
        a.box_specs = vec![
            format!("a={}", a_dir.display()),
            format!("b={}", b_dir.display()),
        ];
        a.box_rate = vec!["a=100".into(), "b=100".into()];
        a.not_ready_out = Some(d.path().join("nr"));
        a.not_ready_table = Some(d.path().join("nr.tsv"));
        run_at(a, now(), &mut Vec::new()).unwrap();
        let text = std::fs::read_to_string(d.path().join("nr/qrhold_not_ready_a.jsonl")).unwrap();
        assert_eq!(text.is_empty(), blocks, "{state} hold={hold} ended={ended} own={own}");
    }
}

#[test]
fn not_ready_bw_requires_both_sides_to_be_candidates() {
    for peer_state in ["DONE", "RUNNING", "QUEUED", "NOT_READY"] {
        let d = TempDir::new().unwrap();
        let mut r = row("both", "7g7f");
        r["own"] = json!("bw");
        let mut copy = row("copy", "7g7f");
        copy["own"] = json!("w");
        let mut a = plan_args(d.path(), &[("a", vec![r.clone()]), ("b", vec![copy.clone()])]);
        a.plan_out = None;
        a.not_ready_out = Some(d.path().join("nr"));
        a.not_ready_table = Some(d.path().join("nr.tsv"));
        let statuses: Vec<_> = ["b", "w"]
            .iter()
            .map(|own| {
                let mut s = status(&r, "NOT_READY", 0, 0);
                s["own"] = json!(own);
                s
            })
            .collect();
        status_file(&d.path().join("a"), &statuses);
        status_file(&d.path().join("b"), &[status(&copy, peer_state, 0, 0)]);
        run_at(a, now(), &mut Vec::new()).unwrap();
        let text = std::fs::read_to_string(d.path().join("nr/qrhold_not_ready_a.jsonl")).unwrap();
        if peer_state == "NOT_READY" {
            let emitted: Vec<Value> =
                text.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
            r["opts"]["rounds"] = json!(6);
            assert_eq!(emitted, [r]);
        } else {
            assert!(text.is_empty());
            let table = std::fs::read_to_string(d.path().join("nr.tsv")).unwrap();
            assert!(table.contains("片側だけ候補\t"), "{table}");
            assert!(table.contains("手当て済み\t"), "{table}");
        }
    }
}
