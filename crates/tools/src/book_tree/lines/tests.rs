use super::*;
use crate::book_tree::model::prefetch_tests::extended_fixture;

fn completed(stop_value: i32) -> (tempfile::TempDir, LinesArgs, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut cache, keys) = extended_fixture(stop_value);
    cache.get_mut(&keys[2]).unwrap().multipv[1].cp = 25;
    tree.def.out = dir.path().to_owned();
    tree.def.rounds = 0;
    tree.def.extend_rounds = 0;
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert!(tree.finished);
    assert!(tree.write_outputs().unwrap());
    fs::write(
        dir.path().join("paths.record.tsv"),
        format!("{}\t1\t5i4i 5a6a\tqueue\n", keys[0]),
    )
    .unwrap();
    let args = LinesArgs {
        dir: dir.path().to_owned(),
        out: None,
        game_out: None,
        depth: None,
        extend: None,
        stop: None,
        stop_run: None,
        paths: None,
    };
    (dir, args, keys)
}

#[test]
fn saved_output_traces_stop_of_either_sign_and_cap() {
    for (cp, reason, moves, level, value) in [
        (300, Reason::Stop, 1, 2, 300),
        (-300, Reason::Stop, 1, 2, -300),
        (10, Reason::Cap, 3, 4, 10),
    ] {
        let (_dir, args, keys) = completed(cp);
        let report = Report::load(&args).unwrap();
        let trace = report
            .trace(
                &mut report.propagation().unwrap().evaluator(NEGAMAX_EXACT_CALLS),
                keys[1].clone(),
                BTreeSet::new(),
                Follow::FirstRead,
                0,
            )
            .unwrap();
        assert_eq!(
            (trace.reason, trace.moves.len(), trace.level, trace.value),
            (reason, moves, Some(level), Some(value))
        );
        assert_eq!(trace.key, keys[level]);
    }
}

#[test]
fn direct_game_move_settles_only_when_every_move_is_lost() {
    for (cp, reason, end) in [
        (300, Reason::Unexpanded, 25),
        (29900, Reason::Unexpanded, 25),
        (-300, Reason::Stop, -300),
        (-29900, Reason::Mate, -29900),
    ] {
        let (_dir, args, keys) = completed(cp);
        let report = Report::load(&args).unwrap();
        let next = child(&keys[2], "4i4h").unwrap();
        let (value, trace) = report
            .trace_game_move(
                &mut report.propagation().unwrap().evaluator(NEGAMAX_EXACT_CALLS),
                &keys[2],
                "4i4h",
                &next,
                &BTreeSet::from([keys[2].clone()]),
            )
            .unwrap();
        assert_eq!(value, Some(25));
        assert_eq!((trace.reason, trace.value), (reason, Some(end)));
    }
}

#[test]
fn game_pv_and_direct_repetition_use_the_ancestor_path() {
    let (dir, args, _) = completed(10);
    let (mut tree, mut cache, mut keys) = extended_fixture(10);
    keys[3] = child(&keys[2], "4i5i").unwrap();
    let mut reading = cache[&keys[1]].clone();
    reading.key.clone_from(&keys[3]);
    reading.bestmove = "4a5a".into();
    reading.multipv.truncate(2);
    reading.multipv[0].mv = "4a5a".into();
    reading.multipv[1].mv = "4a3a".into();
    reading.multipv[1].cp = 40;
    cache.insert(keys[3].clone(), reading);
    for (key, mv) in keys[1..3].iter().zip(["5a4a", "4i5i"]) {
        let read = cache.get_mut(key).unwrap();
        read.bestmove = mv.into();
        read.multipv.truncate(1);
        read.multipv[0].mv = mv.into();
    }
    tree.def.out = dir.path().to_owned();
    tree.def.rounds = 0;
    tree.def.extend_rounds = 0;
    tree.def.draw_black = Some(-30);
    tree.def.draw_white = Some(70);
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert!(tree.write_outputs().unwrap());
    let rows = fs::read_to_string(dir.path().join(NODE_MOVES)).unwrap();
    assert!(
        rows.lines()
            .any(|row| row.starts_with(&keys[3]) && row.ends_with("\t4a3a\t40\t0\t1"))
    );

    let report = Report::load(&args).unwrap();
    let graph = report.propagation().unwrap();
    let mut propagation = graph.evaluator(NEGAMAX_EXACT_CALLS);
    let (value, trace) = report
        .trace_game_move(
            &mut propagation,
            &keys[0],
            "5i4i",
            &keys[1],
            &BTreeSet::from([keys[0].clone()]),
        )
        .unwrap();
    assert_eq!(value, Some(-70));
    assert_eq!(trace.reason, Reason::Repetition);
    assert_eq!(trace.key, keys[0]);
    assert_eq!(trace.moves, ["5a4a", "4i5i", "4a5a"]);
    assert_eq!(trace.value, Some(-70));

    let (value, trace) = report
        .trace_game_move(
            &mut propagation,
            &keys[3],
            "4a5a",
            &keys[0],
            &keys[..4].iter().cloned().collect(),
        )
        .unwrap();
    assert_eq!((value, trace.reason, trace.value), (Some(-70), Reason::Repetition, Some(-70)));
    assert!(trace.moves.is_empty());
}

#[test]
fn game_tables_respect_ancestors_across_missing_evaluation_edges() {
    let (readings, keys) = crate::book_tree::model::prefetch_tests::external_ancestor_fixture();
    let report = Report {
        traces: RefCell::default(),
        limits: Limits {
            depth: 0,
            cap: 6,
            stop: 300,
            stop_run: 1,
            draw_black: Some(-30),
            draw_white: Some(70),
        },
        levels: Cow::Owned(
            keys.iter()
                .enumerate()
                .map(|(i, k)| (k.clone(), if i == 2 { 0 } else { i }))
                .collect(),
        ),
        readings: Cow::Owned(readings),
        expanded: Cow::Owned(Edges::new()),
        parents: Cow::Owned(Default::default()),
        start_values: BTreeMap::new(),
        extend_unsaved: false,
    };
    let graph = report.propagation().unwrap();
    let mut shared = graph.evaluator(NEGAMAX_EXACT_CALLS);
    for key in [&keys[0], &keys[2]] {
        shared.position(key, &mut BTreeSet::new()).unwrap();
    }
    let path = keys[..3].iter().cloned().collect();
    let (expected, trace) = report
        .trace_game_move_uncached(
            &mut graph.evaluator(NEGAMAX_EXACT_CALLS),
            &keys[2],
            "4i4h",
            &keys[3],
            &path,
        )
        .unwrap();
    assert_eq!(expected, Some(-70));
    assert_eq!(trace.reason, Reason::Repetition);
    let (actual, trace) = report
        .trace_game_move_uncached(&mut shared, &keys[2], "4i4h", &keys[3], &path)
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(trace.reason, Reason::Repetition);

    let dir = tempfile::tempdir().unwrap();
    let paths = dir.path().join("paths.tsv");
    fs::write(&paths, format!("{}\t1\t5i4i 5a4a 4i4h 4a4b 4h5i 4b5a\ttest\n", keys[0])).unwrap();
    let (_, game, _) = report.tables(&paths).unwrap();
    let row = game.lines().find(|line| line.starts_with("1\t3\t")).unwrap();
    assert!(row.starts_with("1\t3\t4i4h\t-70\t"), "{row}");
    assert!(row.contains("\trepetition\t"), "{row}");
}

#[test]
fn large_cycle_trace_bounds_ancestor_dependent_evaluation() {
    let (_dir, args, _) = completed(10);
    let mut report = Report::load(&args).unwrap();
    let readings = crate::book_tree::model::prefetch_tests::branching_cycle_fixture();
    let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
    let start = child(root, "5i4i").unwrap();
    let nodes = readings.len();
    assert!(nodes >= 64);
    report.levels = Cow::Owned(readings.keys().map(|key| (key.clone(), 0)).collect());
    report.readings = Cow::Owned(readings);
    let graph = report.propagation().unwrap();
    let exact_calls = 100;
    let mut evaluator = graph.evaluator(exact_calls);
    let trace = report
        .trace(&mut evaluator, start, BTreeSet::from([root.to_owned()]), Follow::Propagated, 0)
        .unwrap();
    assert_eq!(trace.reason, Reason::Repetition);
    assert!(evaluator.calls() > exact_calls);
    assert!(
        evaluator.calls() <= exact_calls + 2 * nodes * (trace.moves.len() + 1),
        "{} calls for {} nodes and {} moves",
        evaluator.calls(),
        nodes,
        trace.moves.len()
    );
}

#[test]
fn stop_run_reason_marks_only_the_position_that_completes_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut cache, keys) = extended_fixture(300);
    let rows = &mut cache.get_mut(&keys[3]).unwrap().multipv;
    rows[0].cp = -300;
    rows[1].cp = -350;
    tree.def.out = dir.path().to_owned();
    tree.def.rounds = 0;
    tree.def.extend_rounds = 0;
    tree.def.stop_run = 2;
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert!(tree.write_outputs().unwrap());
    let status: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("registration_status.json")).unwrap())
            .unwrap();
    assert_eq!(status["stop_run"], 2);
    let mut args = LinesArgs {
        dir: dir.path().to_owned(),
        out: None,
        game_out: None,
        depth: None,
        extend: None,
        stop: None,
        stop_run: None,
        paths: None,
    };
    let report = Report::load(&args).unwrap();
    let trace = report
        .trace(
            &mut report.propagation().unwrap().evaluator(NEGAMAX_EXACT_CALLS),
            keys[1].clone(),
            BTreeSet::new(),
            Follow::FirstRead,
            0,
        )
        .unwrap();
    assert_eq!(
        (trace.reason, trace.moves.len(), trace.level, trace.value),
        (Reason::Stop, 2, Some(3), Some(300))
    );
    assert_eq!(trace.key, keys[3]);
    args.stop_run = Some(1);
    assert!(Report::load(&args).is_err());
}

#[test]
fn saved_status_without_stop_run_is_read_as_one() {
    let (dir, mut args, _) = completed(300);
    let path = dir.path().join("registration_status.json");
    let mut status: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(status["stop_run"], 1);
    status.as_object_mut().unwrap().remove("stop_run");
    fs::write(&path, status.to_string()).unwrap();
    assert_eq!(Report::load(&args).unwrap().limits.stop_run, 1);
    args.stop_run = Some(2);
    assert_eq!(Report::load(&args).unwrap().limits.stop_run, 2);
}

#[test]
fn unexpanded_game_move_outside_multipv_checks_the_merge_and_the_played_path() {
    use crate::book_tree::model::prefetch_tests::merge_tree;
    for (run, parent, target, source_level, reason, value, merges) in [
        (1, -400, Some(-100), 2, Reason::Stop, Some(-400), 0),
        (2, -400, Some(-100), 2, Reason::Unexpanded, None, 0),
        (2, -400, None, 2, Reason::Unexpanded, None, 0),
        (2, -100, Some(-500), 2, Reason::Unexpanded, None, 0),
        (2, 400, Some(500), 2, Reason::Unexpanded, None, 0),
        (2, -400, Some(-500), 2, Reason::Stop, Some(-500), 0),
        (1, -400, Some(-100), 4, Reason::Stop, Some(-400), 0),
        (2, -400, Some(-500), 4, Reason::Stop, Some(-500), 1),
    ] {
        let (_, mut readings, keys) =
            merge_tree(run, [0, -400], [0, parent], [target.unwrap_or(0), 0, 0]);
        let levels: BTreeMap<_, _> =
            keys.iter().cloned().zip([0, 1, source_level, 1, 2, 3]).collect();
        readings.retain(|key, _| levels.contains_key(key));
        let key = &keys[2];
        let next = &keys[5];
        let mv = "4i3h";
        assert_eq!(child(key, mv).unwrap(), *next);
        let source = readings.get_mut(key).unwrap();
        source.bestmove = "4i3i".into();
        source.multipv[0].mv = source.bestmove.clone();
        if target.is_none() {
            let forced = readings.get_mut(next).unwrap();
            forced.forced_move = Some(forced.bestmove.clone());
            forced.multipv.clear();
        }
        let expanded = Edges::from([(keys[4].clone(), BTreeSet::from(["4h3h".into()]))]);
        let report = Report {
            traces: RefCell::default(),
            limits: Limits {
                depth: 5,
                cap: 5,
                stop: 300,
                stop_run: run,
                draw_black: None,
                draw_white: None,
            },
            levels: Cow::Owned(levels),
            readings: Cow::Owned(readings),
            parents: Cow::Owned(parents_of(&expanded).unwrap()),
            expanded: Cow::Owned(expanded),
            start_values: BTreeMap::new(),
            extend_unsaved: false,
        };
        let (_, trace) = report
            .trace_game_move_uncached(
                &mut report.propagation().unwrap().evaluator(NEGAMAX_EXACT_CALLS),
                key,
                mv,
                next,
                &keys[..3].iter().cloned().collect(),
            )
            .unwrap();
        assert_eq!((trace.reason, trace.value), (reason, value));
        assert_eq!(trace.merges, merges);
        assert_eq!(trace.pending, Some((key.clone(), mv.into())));
    }
}
