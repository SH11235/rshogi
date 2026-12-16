use super::cut::{CutArgs, MasterExit, MasterStop, cut_root, select};
use super::value::{
    RootValues, ValueArgs, ValueInput, collect_nodes, join_roots, joined_nodes, register_nodes,
    value_root,
};
use super::*;
use crate::book_backprop::DrawValues;
use crate::book_db::{BookDb, BookMove, PositionEntry};
use crate::book_tree::ReadingArgs;
use crate::book_tree::audit::{Flips, MasterValue};
use crate::book_tree::journal::{Journal, Pv, Reading, Readings, Settings};
use crate::book_tree::master_table::{COLUMNS, parse_master};
use crate::book_tree::model::child;
use crate::book_tree::targets::{DEFAULT_PRIORITY, Defaults, Line};
use rshogi_book::BookEntryMove;
use std::collections::BTreeSet;
use std::path::PathBuf;

const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";

fn key(moves: &[&str]) -> String {
    moves.iter().fold(ROOT.to_owned(), |k, m| child(&k, m).unwrap())
}

/// 小さい定跡。ROOT から 5i5h (A)・5i4i (B)。A の 5a5b (AB) と B の 5a4a (E) を伸ばし、
/// AB → 5h4i → 5b4a で E に合流する。
fn book() -> BTreeMap<String, Vec<(&'static str, i32)>> {
    BTreeMap::from([
        (key(&[]), vec![("5i5h", 50), ("5i4i", 40), ("5i6i", 10)]),
        (key(&["5i5h"]), vec![("5a5b", -50), ("5a4a", -60), ("5a6a", -200)]),
        (key(&["5i4i"]), vec![("5a4a", -40)]),
        (key(&["5i5h", "5a5b"]), vec![("5h4i", 30)]),
        (key(&["5i5h", "5a5b", "5h4i"]), vec![("5b4a", -30)]),
        (key(&["5i4i", "5a4a"]), vec![("4i5i", 0)]),
    ])
}

fn lookup(sfen: &str) -> Result<Vec<BookEntryMove>> {
    Ok(book()
        .get(crate::book_db::strip_ply(sfen))
        .into_iter()
        .flatten()
        .map(|(m, v)| BookEntryMove {
            move_usi: (*m).into(),
            value: *v,
            depth: 10,
            move_count: 1,
        })
        .collect())
}

fn params(max_plies: usize, max_positions: usize) -> CutParams {
    CutParams {
        own_diff: 30,
        opp_diff: 20,
        opp_top: 1,
        max_plies,
        max_positions,
        check_every: 1,
        master_exit: None,
        cap_exit: cut::CapExit::Read,
        shared: false,
    }
}

fn root() -> RootInfo {
    RootInfo {
        id: "r1".into(),
        own: "b".into(),
        key: ROOT.into(),
        ply: 1,
    }
}

fn kinds(tree: &Subtree) -> BTreeMap<String, (usize, Kind, bool)> {
    tree.nodes.iter().map(|(k, n)| (k.clone(), (n.level, n.kind, n.read))).collect()
}

#[test]
fn select_keeps_close_own_moves_and_top_or_close_opponent_moves() {
    let p = params(4, 100);
    let moves: Vec<(String, i32)> = [("a", 10), ("b", 50), ("c", 20), ("d", 50), ("e", -100)]
        .map(|(m, v)| (m.into(), v))
        .to_vec();
    assert_eq!(select(&moves, true, &p), [1, 3, 2]);
    let opp = CutParams {
        opp_diff: 35,
        opp_top: 3,
        ..p.clone()
    };
    // 上位 3 手 (b・d・c) と差 35 以内 (b・d・c) の和。
    assert_eq!(select(&moves, false, &opp), [1, 3, 2]);
    let opp = CutParams {
        opp_diff: 1000,
        opp_top: 0,
        ..p.clone()
    };
    assert_eq!(select(&moves, false, &opp), [1, 3, 2, 0, 4]);
    assert!(select(&[], true, &p).is_empty());
}

#[test]
fn cut_selects_moves_merges_positions_and_marks_exits() {
    let empty = BTreeMap::new();
    let tree = cut_root(&root(), &params(3, 100), &mut lookup, None, &empty).unwrap();
    let k = kinds(&tree);
    assert_eq!(k[&key(&[])], (0, Kind::Inner, true));
    assert_eq!(k[&key(&["5i5h"])], (1, Kind::Inner, false));
    assert_eq!(k[&key(&["5i5h", "5a5b"])], (2, Kind::Inner, true));
    // 相手の手番は上位 1 手と差 20 以内。5a6a (差 150) は伸ばさない。
    assert_eq!(k[&key(&["5i5h", "5a4a"])], (2, Kind::Nobook, true));
    assert!(!k.contains_key(&key(&["5i5h", "5a6a"])));
    // 自分の手番は差 30 以内。5i6i (差 40) は伸ばさない。
    assert!(!k.contains_key(&key(&["5i6i"])));
    assert_eq!(k[&key(&["5i4i", "5a4a"])], (2, Kind::Inner, true));
    assert_eq!(k[&key(&["5i5h", "5a5b", "5h4i"])], (3, Kind::Depth, true));
    assert_eq!(k[&key(&["5i4i", "5a4a", "4i5i"])], (3, Kind::Nobook, true));
    assert_eq!(tree.nodes.len(), 8);

    // 1 段深くすると AB → 5h4i → 5b4a が既にある E (段 2) に合流し、局面は増えない。
    let deeper = cut_root(&root(), &params(4, 100), &mut lookup, None, &empty).unwrap();
    assert_eq!(deeper.nodes.len(), 8);
    let ab4 = key(&["5i5h", "5a5b", "5h4i"]);
    assert_eq!(deeper.nodes[&ab4].kind, Kind::Inner);
    let e = key(&["5i4i", "5a4a"]);
    assert!(deeper.edges.iter().any(|x| x.key == ab4 && x.mv == "5b4a" && x.child == e));
    assert_eq!(deeper.nodes[&e].level, 2);

    // 局面数の上限: 根の子 2 局面で 3。A・B を伸ばすと超えるので出口。
    let capped = cut_root(&root(), &params(4, 3), &mut lookup, None, &empty).unwrap();
    let k = kinds(&capped);
    assert_eq!(k.len(), 3);
    assert_eq!(k[&key(&["5i5h"])], (1, Kind::Cap, true));
    assert_eq!(k[&key(&["5i4i"])], (1, Kind::Cap, true));
}

#[test]
fn master_positions_stop_and_use_or_read_master_values() {
    let e = key(&["5i4i", "5a4a"]);
    let empty = BTreeMap::new();
    let values = BTreeMap::from([
        (
            ROOT.to_owned(),
            MasterValue {
                main: Some(1),
                best: Some(1),
            },
        ),
        (
            e.clone(),
            MasterValue {
                main: Some(12),
                best: Some(30),
            },
        ),
    ]);
    let stop = MasterStop {
        values: &values,
        moves: &BTreeMap::new(),
        mode: MasterExit::Use,
    };
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, Some(&stop), &empty).unwrap();
    // 根は元データにあっても伸ばす。
    assert_eq!(tree.nodes[ROOT].kind, Kind::Inner);
    assert_eq!((tree.nodes[&e].kind, tree.nodes[&e].read), (Kind::Master, false));
    assert!(!tree.nodes.contains_key(&key(&["5i4i", "5a4a", "4i5i"])));

    let read = MasterStop {
        values: &values,
        moves: &BTreeMap::new(),
        mode: MasterExit::Read,
    };
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, Some(&read), &empty).unwrap();
    assert_eq!((tree.nodes[&e].kind, tree.nodes[&e].read), (Kind::Master, true));

    // 自分の手番で main の値が分からなければ読む。
    let unknown = BTreeMap::from([(
        e.clone(),
        MasterValue {
            main: None,
            best: Some(30),
        },
    )]);
    let stop = MasterStop {
        values: &unknown,
        moves: &BTreeMap::new(),
        mode: MasterExit::Use,
    };
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, Some(&stop), &empty).unwrap();
    assert!(tree.nodes[&e].read);
}

#[test]
fn extra_moves_are_added_only_on_own_inner_positions() {
    let ab = key(&["5i5h", "5a5b"]);
    let a = key(&["5i5h"]);
    let extras = BTreeMap::from([
        (ab.clone(), vec!["5h6h".to_owned(), "5h4i".to_owned(), "9i9a".to_owned()]),
        (a.clone(), vec!["5a6a".to_owned()]),
    ]);
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, None, &extras).unwrap();
    let added: Vec<_> = tree.edges.iter().filter(|e| e.extra).collect();
    assert_eq!(added.len(), 1);
    assert_eq!(
        (added[0].key.as_str(), added[0].mv.as_str(), added[0].book_value),
        (ab.as_str(), "5h6h", None)
    );
    assert_eq!(tree.nodes[&added[0].child].kind, Kind::Nobook);
    assert!(!tree.edges.iter().any(|e| e.key == a && e.mv == "5a6a"));
}

fn settings() -> Settings {
    Settings::new(&ReadingArgs {
        engine: std::env::current_exe().unwrap(),
        engine_options: vec![
            format!("EvalFile={}", std::env::current_exe().unwrap().display()),
            "DrawValueBlack=-70".into(),
            "DrawValueWhite=70".into(),
        ],
        nodes: 100,
        multipv: 3,
        hash: 16,
        threads: 1,
    })
    .unwrap()
}

fn reading(key: &str, rows: &[(&str, i32)], s: &Settings) -> Reading {
    let multipv: Vec<Pv> = rows
        .iter()
        .map(|(m, cp)| Pv {
            mv: (*m).into(),
            cp: *cp,
            depth: 8,
        })
        .collect();
    Reading {
        skipped: None,
        forced_move: None,
        tag: "t".into(),
        ply: 1,
        key: key.into(),
        time_limit_ms: None,
        nodes_limit: Some(s.nodes),
        nodes: Some(101),
        sec: 0.1,
        threads: 1,
        hash: s.hash,
        draw: s.draw(),
        bestmove: multipv.first().map_or_else(|| "resign".to_owned(), |p| p.mv.clone()),
        multipv,
    }
}

/// 段 4 で切った部分木の読む局面すべての読み。
fn readings(s: &Settings, root_rows: &[(&'static str, i32)]) -> BTreeMap<String, Reading> {
    let rows: Vec<(String, Vec<(&str, i32)>)> = vec![
        (key(&[]), root_rows.to_vec()),
        (key(&["5i5h", "5a5b"]), vec![("5h4i", 5)]),
        (key(&["5i5h", "5a4a"]), vec![("5h4h", 100), ("5h6h", 90)]),
        (key(&["5i4i", "5a4a"]), vec![("4i5i", 0)]),
        (key(&["5i4i", "5a4a", "4i5i"]), vec![("4a3a", -20)]),
    ];
    rows.into_iter().map(|(k, r)| (k.clone(), reading(&k, &r, s))).collect()
}

#[test]
fn value_root_propagates_exit_readings_and_marks_better_outside_moves() {
    let s = settings();
    let empty = BTreeMap::new();
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, None, &empty).unwrap();
    let wanted: BTreeSet<&String> =
        tree.nodes.iter().filter(|(_, n)| n.read).map(|(k, _)| k).collect();
    let cache = readings(&s, &[("5i6i", 80), ("5i5h", 10)]);
    assert_eq!(wanted, cache.keys().collect());
    let work = tempfile::tempdir().unwrap();
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        draws,
        Some(40),
        work.path(),
    )
    .unwrap();
    let get = |k: &str| -> Vec<(String, i32)> {
        values.moves[k].iter().map(|m| (m.mv.clone(), m.value)).collect()
    };
    // E1 (後手番) の読み -20 → E 20 → AB4 -20 → AB 20 → A -20、AD は読み 100 → A の 5a4a -100。
    assert_eq!(get(&key(&["5i4i", "5a4a"])), [("4i5i".to_owned(), 20)]);
    assert_eq!(get(&key(&["5i5h"])), [("5a5b".to_owned(), -20), ("5a4a".to_owned(), -100)]);
    // 根の 2 手はどちらも 20 を保つ。同値なら出口へ短く届く 5i4i を残し、遠回りの 5i5h は 1 下げる
    // (book_backprop の同値手の補正)。確認点の読み (5i5h 10) は値に混ぜない。
    assert_eq!(get(ROOT), [("5i4i".to_owned(), 20), ("5i5h".to_owned(), 19)]);
    // 根の確認点: 候補の外の 5i6i (80) が候補の最善 (20) を 40 以上上回る。
    assert_eq!(values.marks.len(), 1);
    let m = &values.marks[0];
    assert_eq!(
        (m.key.as_str(), m.mv.as_str(), m.cp, m.best.as_str(), m.best_value),
        (ROOT, "5i6i", 80, "5i4i", 20)
    );

    let quiet = readings(&s, &[("5i6i", 59), ("5i5h", 10)]);
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &quiet,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &quiet.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        draws,
        Some(40),
        work.path(),
    )
    .unwrap();
    assert!(values.marks.is_empty());
    let values_all = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &quiet,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &quiet.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        draws,
        None,
        work.path(),
    )
    .unwrap();
    // 線を外すと、候補の外の 5i6i (59) が最善 (20) から 40 未満でも印になる。
    let marks: Vec<_> = values_all.marks.iter().map(|m| (m.key.as_str(), m.mv.as_str())).collect();
    assert_eq!(marks, [(ROOT, "5i6i")]);
    let nodes = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert_eq!(nodes[ROOT].moves[0].value_kind, "tree:4");
    let exit = key(&["5i5h", "5a4a"]);
    assert!(nodes[&exit].moves.iter().all(|m| m.value_kind == "single"));
}

#[test]
fn exit_readings_that_rejoin_the_graph_are_registered_as_propagated() {
    let s = settings();
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, None, &BTreeMap::new()).unwrap();
    let exit = key(&["5i5h", "5a4a"]);
    let destination = key(&["5i4i", "5a4a", "4i5i"]);
    assert_eq!(child(&exit, "5h5i").unwrap(), destination);
    assert!(tree.nodes.contains_key(&destination));
    assert!(!tree.edges.iter().any(|e| e.key == exit));
    let mut cache = readings(&s, &[("5i6i", 0)]);
    cache.insert(exit.clone(), reading(&exit, &[("5h5i", 100), ("5h6h", 10)], &s));
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    let joined = values.moves[&exit].iter().find(|m| m.mv == "5h5i").unwrap();
    assert!(!joined.expanded);
    assert_eq!(joined.destination_level, Some(tree.nodes[&destination].level));
    assert_eq!(joined.value, 20);
    let nodes = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
    let moves = &nodes[&exit].moves;
    assert_eq!(moves.iter().find(|m| m.mv == "5h5i").unwrap().value_kind, "tree:2");
    assert_eq!(moves.iter().find(|m| m.mv == "5h6h").unwrap().value_kind, "single");

    let mut rejoined = tree.clone();
    rejoined.nodes.get_mut(&exit).unwrap().level = 4;
    rejoined.nodes.get_mut(&destination).unwrap().level = 1;
    let values = value_root(
        &root(),
        &rejoined,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    let borrowed =
        register_nodes(0, &root(), "own", &rejoined, &values, &BTreeSet::new(), 4, &cache);
    let table = format!(
        "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{exit}\t5\t4\t0\t100\t5h5i\t20\t0\t1\n{destination}\t2\t1\t3\t100\t4a3a\t-20\t0\t1\n"
    );
    let registered =
        crate::book_tree::register::parse_node_moves(&table, 0, Some(&BTreeSet::new())).unwrap();
    let borrowed_kind = &borrowed[&exit].moves.iter().find(|m| m.mv == "5h5i").unwrap().value_kind;
    assert_eq!(borrowed_kind, "tree:4");
    assert_eq!(borrowed_kind, &registered[&exit].moves[0].value_kind);
}

#[test]
fn cap_skip_blocks_exit_readings_that_rejoin_unfinished_positions() {
    let s = settings();
    let p = CutParams {
        own_diff: 100,
        ..params(4, 100)
    };
    let mut tree = cut_root(&root(), &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    let exit = key(&["5i5h", "5a4a"]);
    let destination = key(&["5i4i", "5a4a", "4i5i"]);
    assert_eq!(child(&exit, "5h5i").unwrap(), destination);
    let unfinished = tree.nodes.get_mut(&destination).unwrap();
    unfinished.kind = Kind::Cap;
    unfinished.read = false;
    let mut cache = readings(&s, &[("5i6i", 0)]);
    cache.remove(&destination);
    cache.insert(exit.clone(), reading(&exit, &[("5h5i", 100), ("5h6h", 10)], &s));
    let independent = key(&["5i6i"]);
    cache.insert(independent.clone(), reading(&independent, &[("5a6a", -30)], &s));
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    for blocked in [ROOT, &key(&["5i5h"]), &exit, &destination] {
        assert!(values.moves[blocked].is_empty(), "{blocked}");
        assert_eq!(values.nodes[blocked], 0);
    }
    assert_eq!(values.moves[&independent][0].value, -30);
    let nodes = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert!(!nodes.contains_key(ROOT));
    assert!(!nodes.contains_key(&exit));
    let opponent = register_nodes(0, &root(), "opp", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert_eq!(opponent[&independent].moves[0].value, -30);
}

#[test]
fn master_follow_cycles_return_to_master_positions_and_use_draw_values() {
    let keys = [
        key(&[]),
        key(&["5i5h"]),
        key(&["5i5h", "5a5b"]),
        key(&["5i5h", "5a5b", "5h5i"]),
    ];
    let moves: BTreeMap<_, _> = keys
        .iter()
        .zip(["5i5h", "5a5b", "5h5i", "5b5a"])
        .map(|(key, mv)| (key.clone(), vec![mv.to_owned()]))
        .collect();
    assert_eq!(child(&keys[3], "5b5a").unwrap(), ROOT);
    let master = keys
        .iter()
        .map(|key| {
            (
                key.clone(),
                MasterValue {
                    main: Some(999),
                    best: Some(999),
                },
            )
        })
        .collect();
    let stop = MasterStop {
        values: &master,
        moves: &moves,
        mode: MasterExit::Follow,
    };
    let p = CutParams {
        check_every: 0,
        ..params(10, 100)
    };
    let tree =
        cut_root(&root(), &p, &mut |_| Ok(Vec::new()), Some(&stop), &BTreeMap::new()).unwrap();
    assert_eq!(tree.nodes.len(), 4);
    assert_eq!(tree.edges.len(), 4);
    assert!(tree.nodes.values().all(|n| n.kind == Kind::Inner && !n.read));
    assert!(tree.edges.iter().all(|e| e.master));
    assert!(tree.edges.iter().any(|e| e.key == keys[3] && e.child == ROOT));
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &BTreeMap::new(),
            master: &master,
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues {
            black: -70,
            white: 70,
        },
        Some(40),
        work.path(),
    )
    .unwrap();
    for key in &keys {
        assert_eq!(values.moves[key][0].value, if side(key) == "b" { -70 } else { 70 });
        assert_eq!(values.moves[key][0].cond, "unknown");
    }
}

#[test]
fn white_own_values_and_registration_use_side_to_move_scores() {
    let white = RootInfo {
        id: "white".into(),
        own: "w".into(),
        key: key(&["5i5h"]),
        ply: 2,
    };
    let middle = child(&white.key, "5a4a").unwrap();
    let leaf = child(&middle, "5h6h").unwrap();
    let mut lookup = |sfen: &str| {
        let k = crate::book_db::strip_ply(sfen);
        let mv = if k == white.key {
            "5a4a"
        } else if k == middle {
            "5h6h"
        } else {
            return Ok(Vec::new());
        };
        Ok(vec![BookEntryMove {
            move_usi: mv.into(),
            value: 0,
            depth: 1,
            move_count: 1,
        }])
    };
    let p = CutParams {
        check_every: 0,
        ..params(2, 100)
    };
    let tree = cut_root(&white, &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    let s = settings();
    let cache = BTreeMap::from([(leaf.clone(), reading(&leaf, &[("4a3a", 123)], &s))]);
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &white,
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert_eq!(values.moves[&leaf][0].value, 123);
    assert_eq!(values.moves[&middle][0].value, -123);
    assert_eq!(values.moves[&white.key][0].value, 123);
    let own = register_nodes(0, &white, "own", &tree, &values, &BTreeSet::new(), 2, &cache);
    assert_eq!(own[&white.key].moves[0].value, 123);
    assert_eq!(own[&leaf].moves[0].value, 123);
    assert!(!own.contains_key(&middle));
    let opp = register_nodes(0, &white, "opp", &tree, &values, &BTreeSet::new(), 2, &cache);
    assert_eq!(opp[&middle].moves[0].value, -123);
}

#[test]
fn value_root_uses_master_values_at_master_exits_and_draws_in_cycles() {
    let s = settings();
    let e = key(&["5i4i", "5a4a"]);
    let empty = BTreeMap::new();
    let master = BTreeMap::from([(
        e.clone(),
        MasterValue {
            main: Some(-15),
            best: Some(99),
        },
    )]);
    let stop = MasterStop {
        values: &master,
        moves: &BTreeMap::new(),
        mode: MasterExit::Use,
    };
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, Some(&stop), &empty).unwrap();
    let cache = readings(&s, &[("5i5h", 10)]);
    let work = tempfile::tempdir().unwrap();
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &master,
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        draws,
        Some(40),
        work.path(),
    )
    .unwrap();
    // E は先手番 (自分の手番) なので元データの main の値 -15。B の 5a4a は 15、根の 5i4i は -15。
    let root_moves: BTreeMap<_, _> =
        values.moves[ROOT].iter().map(|m| (m.mv.as_str(), m.value)).collect();
    assert_eq!(root_moves["5i4i"], -15);
    assert!(values.moves[&e].is_empty());

    // 部分木の中の循環 (根 → 5i5h → 5a5b → 5h5i で戻る) は千日手の値 (先手を自分として −70) になる。
    let cyc_book = |sfen: &str| -> Result<Vec<BookEntryMove>> {
        let k = crate::book_db::strip_ply(sfen);
        let rows: Vec<(&str, i32)> = if k == ROOT {
            vec![("5i5h", 0)]
        } else if k == key(&["5i5h"]) {
            vec![("5a5b", 0)]
        } else if k == key(&["5i5h", "5a5b"]) {
            vec![("5h5i", 0)]
        } else if k == key(&["5i5h", "5a5b", "5h5i"]) {
            vec![("5b5a", 0)]
        } else {
            vec![]
        };
        Ok(rows
            .into_iter()
            .map(|(m, v)| BookEntryMove {
                move_usi: m.into(),
                value: v,
                depth: 1,
                move_count: 1,
            })
            .collect())
    };
    let p = CutParams {
        check_every: 0,
        ..params(10, 100)
    };
    let tree = cut_root(&root(), &p, &mut { cyc_book }, None, &empty).unwrap();
    assert_eq!(tree.nodes.len(), 4);
    assert!(tree.nodes.values().all(|n| n.kind == Kind::Inner && !n.read));
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &BTreeMap::new(),
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        draws,
        Some(40),
        work.path(),
    )
    .unwrap();
    assert_eq!(values.moves[ROOT][0].value, -70);
    assert_eq!(values.moves[ROOT][0].cond, "unknown");
}

#[test]
fn master_exit_conditions_follow_each_move_without_tainting_independent_branches() {
    let s = settings();
    let master_key = key(&["5i4i"]);
    let read_key = key(&["5i5h"]);
    let master = BTreeMap::from([(
        master_key.clone(),
        MasterValue {
            main: Some(-10),
            best: Some(-10),
        },
    )]);
    let stop = MasterStop {
        values: &master,
        moves: &BTreeMap::new(),
        mode: MasterExit::Use,
    };
    let mut lookup = |sfen: &str| -> Result<Vec<BookEntryMove>> {
        Ok(if crate::book_db::strip_ply(sfen) == ROOT {
            ["5i4i", "5i5h"]
                .into_iter()
                .map(|mv| BookEntryMove {
                    move_usi: mv.into(),
                    value: 0,
                    depth: 1,
                    move_count: 1,
                })
                .collect()
        } else {
            Vec::new()
        })
    };
    let tree =
        cut_root(&root(), &params(4, 100), &mut lookup, Some(&stop), &BTreeMap::new()).unwrap();
    assert_eq!(tree.nodes[&master_key].kind, Kind::Master);
    assert!(!tree.nodes[&master_key].read);
    let cache = BTreeMap::from([
        (ROOT.into(), reading(ROOT, &[("5i5h", 12), ("5i4i", 10)], &s)),
        (read_key.clone(), reading(&read_key, &[("5a4a", -12)], &s)),
    ]);
    let work = tempfile::tempdir().unwrap();
    for (known, expected) in [
        (BTreeSet::new(), "unknown"),
        (BTreeSet::from([master_key.clone()]), "ledger"),
    ] {
        let values = value_root(
            &root(),
            &tree,
            &ValueInput {
                readings: &cache,
                master: &master,
                master_known: &known.into_iter().map(|key| (key, "ledger".into())).collect(),
                conditions: &cache.keys().map(|key| (key.clone(), "ledger".into())).collect(),
            },
            DrawValues::default(),
            Some(40),
            work.path(),
        )
        .unwrap();
        let nodes = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
        let moves = &nodes[ROOT].moves;
        assert_eq!(moves.iter().find(|m| m.mv == "5i4i").unwrap().cond, expected);
        assert_eq!(moves.iter().find(|m| m.mv == "5i5h").unwrap().cond, "ledger");
    }
}

fn write_book(path: &Path) {
    let mut db = BookDb::default();
    for (k, moves) in book() {
        db.entries.insert(
            k.clone(),
            PositionEntry {
                sfen: format!("{k} 1"),
                moves: moves
                    .iter()
                    .map(|(m, v)| BookMove {
                        move_usi: Some((*m).into()),
                        ponder_usi: None,
                        value: *v,
                        depth: 10,
                        count: 1,
                    })
                    .collect(),
            },
        );
    }
    db.write(path).unwrap();
}

fn cut_args(dir: &Path, out: &str, master: Option<PathBuf>) -> CutArgs {
    CutArgs::for_test(dir.join("big.db"), dir.join("roots.jsonl"), dir.join(out), master)
}

#[test]
fn read_cut_rejects_malformed_book_sha256() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":6}}\n"),
    )
    .unwrap();
    super::cut::run(cut_args(d, "cut", None)).unwrap();
    assert!(read_cut(&d.join("cut")).is_ok());
    let meta = d.join("cut").join(META);
    let mut old: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("skipped_caps");
    old["params"].as_object_mut().unwrap().remove("cap_exit");
    old["params"].as_object_mut().unwrap().remove("shared");
    std::fs::write(&meta, serde_json::to_string(&old).unwrap()).unwrap();
    let (old_meta, _) = read_cut(&d.join("cut")).unwrap();
    assert_eq!(old_meta.params.cap_exit, cut::CapExit::Read);
    assert!(!old_meta.params.shared);
    let text = std::fs::read_to_string(&meta).unwrap();
    let sha = serde_json::from_str::<serde_json::Value>(&text).unwrap()["book"]["sha256"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(&meta, text.replace(&sha, "abc")).unwrap();
    assert!(read_cut(&d.join("cut")).is_err());
}

#[test]
fn cut_and_value_run_end_to_end_and_register_ext_rows() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":6,\"memo\":\"x\"}}\n"),
    )
    .unwrap();
    super::cut::run(cut_args(d, "cut", None)).unwrap();
    // 同じ入力なら同じ出力。出力先が既にあれば止まる。
    super::cut::run(cut_args(d, "cut2", None)).unwrap();
    for name in [
        META,
        NODES,
        EDGES,
        "reads.tsv",
        "targets.jsonl",
        "summary.tsv",
    ] {
        assert_eq!(
            std::fs::read(d.join("cut").join(name)).unwrap(),
            std::fs::read(d.join("cut2").join(name)).unwrap(),
            "{name}"
        );
    }
    assert!(super::cut::run(cut_args(d, "cut", None)).is_err());

    let s = settings();
    let cache = readings(&s, &[("5i5h", 10), ("5i4i", 5)]);
    // キューの行は段 0 で、手番ごとに読む局面すべてを根に持つ。台帳の読みだけで木が終わる。
    let queue = std::fs::read_to_string(d.join("cut/targets.jsonl")).unwrap();
    let defaults = Defaults {
        skip: None,
        opp_n: 2,
        stop: 300,
        stop_run: 1,
        rounds: 3,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        draw: 0,
        multipv: 3,
        nodes: 100,
    };
    let mut read_by_queue = BTreeSet::new();
    for text in queue.lines() {
        let line: Line = serde_json::from_str(text).unwrap();
        assert_eq!(line.depth, 0);
        let root = line.check().unwrap();
        let resolved = line.resolve(&root, &defaults).unwrap();
        let mut tree = resolved.build(&line.own, &d.join("q").join(&line.id)).unwrap();
        let missing = tree.advance(&cache).unwrap();
        assert!(missing.is_empty() && tree.finished, "{missing:?}");
        assert!(tree.write_outputs().unwrap());
        read_by_queue.extend(tree.nodes.keys().cloned());
    }
    assert_eq!(read_by_queue, cache.keys().cloned().collect());

    let journal = d.join("journal.jsonl");
    let mut j = Journal::open(&journal, &s.fingerprint).unwrap();
    for r in cache.values() {
        j.append(r.clone(), &s, "test".into()).unwrap();
    }
    drop(j);

    // --parts: 読む局面を速さの比で分け、どの局面も 1 つの分け先だけに入る。台帳にある局面は除く。
    let part_keys = |out: &str| -> Vec<Vec<String>> {
        (0..2)
            .map(|i| {
                let text =
                    std::fs::read_to_string(d.join(out).join(format!("parts/part-{i}.jsonl")))
                        .unwrap();
                text.lines()
                    .flat_map(|t| {
                        let line: Line = serde_json::from_str(t).unwrap();
                        assert_eq!((line.depth, line.priority), (0, DEFAULT_PRIORITY));
                        std::iter::once(line.root).chain(line.roots)
                    })
                    .map(|sfen| sfen.split(' ').skip(1).take(3).collect::<Vec<_>>().join(" "))
                    .collect()
            })
            .collect()
    };
    let mut args = cut_args(d, "cut_parts", None);
    args.set_parts(vec![2, 1], None, None);
    super::cut::run(args).unwrap();
    let parts = part_keys("cut_parts");
    let all: BTreeSet<String> = parts.iter().flatten().cloned().collect();
    assert_eq!(all.len(), parts.iter().map(Vec::len).sum::<usize>());
    assert_eq!(all, cache.keys().cloned().collect());
    // (割り当て済み + 1) / 速さ が最小の分け先へ (同じなら番号の小さい方): 速さ 2:1 なら 0,0,1 の繰り返し。
    let n = all.len();
    let expected0 = (0..n).filter(|i| i % 3 != 2).count();
    assert_eq!((parts[0].len(), parts[1].len()), (expected0, n - expected0));
    // 同じ入力なら同じ分け方。
    let mut args = cut_args(d, "cut_parts2", None);
    args.set_parts(vec![2, 1], None, None);
    super::cut::run(args).unwrap();
    for i in 0..2 {
        let f = format!("parts/part-{i}.jsonl");
        assert_eq!(
            std::fs::read(d.join("cut_parts").join(&f)).unwrap(),
            std::fs::read(d.join("cut_parts2").join(&f)).unwrap()
        );
    }
    // 台帳に読みのある局面だけを除く (一部だけ持つ台帳、指紋を指定)。
    let partial = d.join("partial.jsonl");
    let mut j = Journal::open(&partial, &s.fingerprint).unwrap();
    let known: BTreeSet<String> = cache.keys().take(n / 2).cloned().collect();
    for k in &known {
        j.append(cache[k].clone(), &s, "test".into()).unwrap();
    }
    drop(j);
    let mut args = cut_args(d, "cut_skip", None);
    args.set_parts(vec![2, 1], Some(partial), Some(s.fingerprint.clone()));
    super::cut::run(args).unwrap();
    let rest: BTreeSet<String> = part_keys("cut_skip").into_iter().flatten().collect();
    assert_eq!(rest, all.difference(&known).cloned().collect());
    let mut args = cut_args(d, "cut_skip_all", None);
    args.set_parts(vec![2, 1], Some(journal.clone()), None);
    super::cut::run(args).unwrap();
    assert!(part_keys("cut_skip_all").iter().all(Vec::is_empty));

    let ab = key(&["5i5h", "5a5b"]);
    let master = d.join("moves.tsv");
    let original =
        crate::book_tree::master_table::format_master(&[crate::book_tree::master_table::test_row(
            &[
                ("key", ab.clone()),
                ("ply", "3".into()),
                ("move", "5h6h".into()),
                ("role", "main".into()),
                ("source", "team".into()),
                ("evals", "1".into()),
                ("nodes", "1e9".into()),
                ("tier", "wide".into()),
                ("since", "old".into()),
                ("note", "n".into()),
            ],
        )]);
    std::fs::write(&master, &original).unwrap();
    let value_args = |out: &str, apply: bool| {
        ValueArgs::for_test(d.join("cut"), journal.clone(), master.clone(), d.join(out), apply)
    };
    super::value::run(value_args("v1", false)).unwrap();
    assert_eq!(std::fs::read_to_string(&master).unwrap(), original);
    let roots = std::fs::read_to_string(d.join("v1/roots.tsv")).unwrap();
    assert_eq!(roots.lines().nth(1).unwrap().split('\t').nth(5), Some("5i4i"));
    let conflicts = std::fs::read_to_string(d.join("v1/conflicts.tsv")).unwrap();
    assert_eq!(conflicts.lines().count(), 2);
    assert!(conflicts.lines().nth(1).unwrap().ends_with("\tr1"));
    assert!(super::value::run(value_args("v1", true)).is_err());
    super::value::run(value_args("v2", true)).unwrap();

    let rows = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
    let find = |k: &str, m: &str| rows.iter().find(|r| r.get("key") == k && r.get("move") == m);
    let main = find(ROOT, "5i4i").unwrap();
    let lineage = format!(
        "book:big.db@{}",
        &crate::book_tree::journal::digest(&d.join("big.db")).unwrap()[..8]
    );
    assert_eq!(
        (
            main.get("role"),
            main.get("source"),
            main.get("evals"),
            main.get("lineage"),
            main.get("tier")
        ),
        ("main", "ext", "20", lineage.as_str(), "wide")
    );
    assert_eq!(find(ROOT, "5i5h").unwrap().get("role"), "alt");
    // 読み由来でない main は替えず、伝播後の 1 位を alt に足す。
    assert_eq!(find(&ab, "5h6h").unwrap().get("role"), "main");
    assert_eq!(find(&ab, "5h4i").unwrap().get("role"), "alt");
    let reply = find(&key(&["5i5h"]), "5a5b").unwrap();
    assert_eq!((reply.get("role"), reply.get("source")), ("main", "ext"));
    assert!(!reply.get("evals").is_empty());
    // 自分の手番の出口は読みの値で登録する。
    assert_eq!(find(&key(&["5i5h", "5a4a"]), "5h4h").unwrap().get("role"), "main");

    // 読みが足りなければ何も書かずに止まる。
    let short = d.join("short.jsonl");
    let mut j = Journal::open(&short, &s.fingerprint).unwrap();
    j.append(cache[ROOT].clone(), &s, "test".into()).unwrap();
    drop(j);
    let args = ValueArgs::for_test(d.join("cut"), short, master.clone(), d.join("v3"), false);
    assert!(super::value::run(args).is_err());
    assert!(!d.join("v3").exists());
}

#[test]
fn cut_rejects_bad_roots() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    for (i, line) in [
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"w\"}}"),
        format!("{{\"id\":\"r 1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"bw\"}}"),
        format!(
            "{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}"
        ),
    ]
    .iter()
    .enumerate()
    {
        std::fs::write(d.join("roots.jsonl"), line).unwrap();
        assert!(super::cut::run(cut_args(d, &format!("o{i}"), None)).is_err(), "{line}");
    }
}

#[test]
fn a_mark_from_any_root_keeps_the_position_out_of_registration() {
    let s = settings();
    let empty = BTreeMap::new();
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, None, &empty).unwrap();
    let cache = readings(&s, &[("5i5h", 10)]);
    let work = tempfile::tempdir().unwrap();
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        draws,
        Some(40),
        work.path(),
    )
    .unwrap();
    assert!(values.marks.is_empty());
    let ab = key(&["5i5h", "5a5b"]);
    let all = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert!(all.contains_key(ROOT) && all.contains_key(&ab));
    let opp = key(&["5i5h"]);
    assert!(!all.contains_key(&opp));
    // 相手の手番の局面は、部分木の手と伝播後の値で別に集める。
    let theirs = register_nodes(0, &root(), "opp", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert!(!theirs.contains_key(ROOT));
    assert_eq!(theirs[&opp].moves.first().map(|m| m.mv.as_str()), Some("5a5b"));
    assert!(theirs[&opp].moves.iter().all(|m| m.value_kind.starts_with("tree:")));
    // 別の根がその局面を自分の手番として持てば、相手の手番の根の局面より先に使う。
    let mut other = root();
    other.id = "r2".into();
    other.own = "w".into();
    let mut own_values = RootValues {
        moves: values.moves.clone(),
        nodes: values.nodes.clone(),
        marks: Vec::new(),
    };
    own_values.moves.get_mut(&opp).unwrap().retain(|m| m.mv == "5a4a");
    let mut nodes = BTreeMap::new();
    let (_, opponent) = collect_nodes(
        &mut nodes,
        &[root(), other],
        &[tree.clone(), tree.clone()],
        &[
            RootValues {
                moves: values.moves.clone(),
                nodes: values.nodes.clone(),
                marks: Vec::new(),
            },
            own_values,
        ],
        &BTreeSet::new(),
        4,
        &cache,
    );
    assert_eq!(nodes[&opp].moves.iter().map(|m| m.mv.as_str()).collect::<Vec<_>>(), ["5a4a"]);
    assert!(nodes.contains_key(ROOT));
    // 自分の手番として持つ根のある局面は、相手の手番の局面として返さない。
    assert!(!opponent.contains_key(&opp));
    let (_, alone) = collect_nodes(
        &mut BTreeMap::new(),
        &[root()],
        std::slice::from_ref(&tree),
        &[RootValues {
            moves: values.moves.clone(),
            nodes: values.nodes.clone(),
            marks: Vec::new(),
        }],
        &BTreeSet::new(),
        4,
        &cache,
    );
    assert!(alone.contains_key(&opp) && !alone.contains_key(ROOT));
    let marked = BTreeSet::from([ab.as_str()]);
    let without = register_nodes(0, &root(), "own", &tree, &values, &marked, 4, &cache);
    assert!(without.contains_key(ROOT) && !without.contains_key(&ab));
    assert_eq!(without[ROOT].remaining, 4);
}

#[test]
fn a_subtree_without_readings_is_valued_without_a_journal() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut db = BookDb::default();
    for (moves, mv) in [
        (&[][..], "5i5h"),
        (&["5i5h"][..], "5a5b"),
        (&["5i5h", "5a5b"][..], "5h5i"),
        (&["5i5h", "5a5b", "5h5i"][..], "5b5a"),
    ] {
        let k = key(moves);
        db.entries.insert(
            k.clone(),
            PositionEntry {
                sfen: format!("{k} 1"),
                moves: vec![BookMove {
                    move_usi: Some(mv.into()),
                    ponder_usi: None,
                    value: 0,
                    depth: 1,
                    count: 1,
                }],
            },
        );
    }
    db.write(&d.join("big.db")).unwrap();
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n"),
    )
    .unwrap();
    let mut args = cut_args(d, "cut", None);
    args.set_check_every(0);
    super::cut::run(args).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("cut/targets.jsonl")).unwrap(), "");
    let master = d.join("moves.tsv");
    std::fs::write(&master, format!("{}\n", COLUMNS.join("\t"))).unwrap();
    let args = ValueArgs::for_test(
        d.join("cut"),
        d.join("absent.jsonl"),
        master.clone(),
        d.join("v"),
        true,
    );
    super::value::run(args).unwrap();
    let rows = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
    let root_row = rows.iter().find(|r| r.get("key") == ROOT).unwrap();
    assert_eq!((root_row.get("move"), root_row.get("evals")), ("5i5h", "-70"));
    let mut rows = rows;
    for row in &mut rows {
        if row.get("key") == ROOT {
            row.set("role", "bench".into());
        }
    }
    std::fs::write(&master, crate::book_tree::master_table::format_master(&rows)).unwrap();
    let args = ValueArgs::for_test(
        d.join("cut"),
        d.join("absent.jsonl"),
        master.clone(),
        d.join("bench"),
        true,
    );
    super::value::run(args).unwrap();
    let updated = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
    assert_eq!(
        updated.iter().find(|r| r.get("key") == ROOT).unwrap(),
        rows.iter().find(|r| r.get("key") == ROOT).unwrap()
    );
}

#[test]
fn cut_reads_ybb_like_the_sorted_db_it_was_converted_from() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rshogi-book/testdata");
    // 変換元の .db は並んでいないので、on the fly で引ける順に書き直す。
    BookDb::read(&testdata.join("small.db"))
        .unwrap()
        .write(&d.join("big.db"))
        .unwrap();
    std::fs::copy(testdata.join("small_depth.ybb"), d.join("big.ybb")).unwrap();
    std::fs::write(
        d.join("roots.jsonl"),
        "{\"id\":\"r1\",\"root\":\"sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1\",\"own\":\"b\"}\n",
    )
    .unwrap();
    super::cut::run(cut_args(d, "from_db", None)).unwrap();
    let ybb_args =
        CutArgs::for_test(d.join("big.ybb"), d.join("roots.jsonl"), d.join("from_ybb"), None);
    super::cut::run(ybb_args).unwrap();
    for name in [NODES, EDGES, "reads.tsv", "summary.tsv"] {
        let from_db = std::fs::read_to_string(d.join("from_db").join(name)).unwrap();
        assert_eq!(
            from_db,
            std::fs::read_to_string(d.join("from_ybb").join(name)).unwrap(),
            "{name}"
        );
        assert!(from_db.lines().count() > 1, "{name}");
    }
}

#[test]
fn values_are_joined_across_roots_before_choosing_the_main() {
    use crate::book_tree::register::{self, Node, NodeMove, Options};
    use crate::book_tree::schema::Schema;
    let node = |ply: &str, tree: usize, moves: &[(&str, i32)]| Node {
        ply: ply.into(),
        remaining: 2,
        nodes: 100,
        moves: moves
            .iter()
            .map(|(m, v)| NodeMove {
                app_human_ok: None,
                cond: "test".into(),
                mv: (*m).into(),
                value: *v,
                value_kind: "tree:2".into(),
            })
            .collect(),
        tree,
    };
    // 後手の根の木は、5a5b の後の先手の手を大きい定跡の 5h4i だけで見て 5a5b を 1 位にした。
    // 先手の根の木はその局面を読み、5h6h が先手に大きく良いと分かっている。
    let a = key(&["5i5h"]);
    let ab = key(&["5i5h", "5a5b"]);
    let mut nodes = BTreeMap::from([
        (a.clone(), node("2", 1, &[("5a5b", -10), ("5a4a", -30)])),
        (ab.clone(), node("3", 0, &[("5h6h", 200), ("5h4i", 10)])),
    ]);
    let schema = Schema::default();
    let options = Options {
        since: "tag",
        note: "",
        alt_gap: 40,
        bench_expanded: false,
        bench_single: false,
        source: "ext",
        lineage: "book:big.db@00000000",
        schema: &schema,
        replace_curated: false,
        revive_bench: false,
        kept: None,
    };
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    let joined = join_roots(&[], &mut nodes, &options, draws, 40, Flips::Shared).unwrap();
    assert_eq!((joined.moves, joined.best), (1, 1));
    let moves: Vec<(&str, i32, &str, &str)> = nodes[&a]
        .moves
        .iter()
        .map(|m| (m.mv.as_str(), m.value, m.cond.as_str(), m.value_kind.as_str()))
        .collect();
    assert_eq!(
        moves,
        [
            ("5a4a", -30, "test", "tree:2"),
            ("5a5b", -200, "test", "unknown")
        ]
    );
    // 全体の値で main を選ぶので、登録後の点検で main が 1 位から負けない。
    let (rows, _, _) = register::register(Vec::new(), &nodes, &options).unwrap();
    let roles: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| r.get("key") == a)
        .map(|r| (r.get("move"), r.get("role")))
        .collect();
    assert_eq!(roles, [("5a4a", "main")]);
    // 登録後の点検でも、登録した手の値は全体の伝播の値と同じで、main は 1 位から負けない。
    let book = crate::book_tree::master_table::positions_from_rows(
        rows.iter().cloned().enumerate().map(|(i, r)| Ok((i + 2, r))),
    )
    .unwrap();
    let (findings, _, _) =
        crate::book_tree::audit::audit(&book, draws, 1, crate::book_tree::audit::Fill::Off, None)
            .unwrap();
    assert!(findings.is_empty());
    let values = crate::book_tree::audit::evaluate(&book.0, draws).unwrap();
    let i = book.0.keys().position(|k| *k == a).unwrap();
    assert_eq!(values[i], [Some(-30)]);

    let mut reassigned = BTreeMap::from([
        (a.clone(), node("2", 1, &[("5a5b", -10), ("5a4a", -30)])),
        (ab.clone(), node("3", 0, &[("5h6h", 200), ("5h4i", 10)])),
    ]);
    let (master_rows, _, _) = register::register(Vec::new(), &reassigned, &options).unwrap();
    reassigned.get_mut(&a).unwrap().moves[0].cond = "unknown".into();
    join_roots(&master_rows, &mut reassigned, &options, draws, 40, Flips::Shared).unwrap();
    let moved = reassigned[&a].moves.iter().find(|m| m.mv == "5a5b").unwrap();
    assert_eq!((moved.value, moved.cond.as_str()), (-200, "test"));

    // 先の局面の手に台帳と違う条件の値があれば、替わった手の条件は分からないとする。
    let mut other = BTreeMap::from([
        (a.clone(), node("2", 1, &[("5a5b", -10), ("5a4a", -30)])),
        (ab.clone(), node("3", 0, &[("5h6h", 200), ("5h4i", 10)])),
    ]);
    other.get_mut(&ab).unwrap().moves[1].cond = "other".into();
    join_roots(&[], &mut other, &options, draws, 40, Flips::Shared).unwrap();
    let moved = other[&a].moves.iter().find(|m| m.mv == "5a5b").unwrap();
    assert_eq!((moved.value, moved.cond.as_str()), (-200, "unknown"));
}

#[test]
fn joining_roots_excludes_existing_bench_when_ranking_parent_moves() {
    use crate::book_tree::master_table::{positions_from_rows, test_row};
    use crate::book_tree::register::{self, Node, NodeMove, Options};
    use crate::book_tree::schema::Schema;

    let parent = key(&["5i5h"]);
    let child = key(&["5i5h", "5a5b"]);
    let existing = |mv: &str, role: &str, eval: &str| {
        test_row(&[
            ("key", child.clone()),
            ("ply", "3".into()),
            ("move", mv.into()),
            ("role", role.into()),
            ("source", "read".into()),
            ("evals", eval.into()),
            ("tier", "wide".into()),
            ("since", "tag".into()),
        ])
    };
    let rows = vec![
        existing("5h4i", "main", "10"),
        existing("5h6h", "bench", "-100"),
    ];
    let node = |ply: &str, moves: &[(&str, i32)]| Node {
        ply: ply.into(),
        remaining: 2,
        nodes: 100,
        moves: moves
            .iter()
            .map(|&(mv, value)| NodeMove {
                app_human_ok: None,
                mv: mv.into(),
                value,
                cond: "test".into(),
                value_kind: "tree:2".into(),
            })
            .collect(),
        tree: 0,
    };
    let mut nodes = BTreeMap::from([
        (parent.clone(), node("2", &[("5a5b", -20), ("5a4a", -60)])),
        (child.clone(), node("3", &[("5h6h", 200), ("5h4i", 10)])),
    ]);
    let options = Options {
        since: "tag",
        note: "",
        alt_gap: 40,
        bench_expanded: true,
        bench_single: true,
        source: "ext",
        lineage: "book:big.db@00000000",
        schema: &Schema::default(),
        replace_curated: false,
        revive_bench: false,
        kept: None,
    };
    let draws = DrawValues::default();
    join_roots(&rows, &mut nodes, &options, draws, 40, Flips::Shared).unwrap();
    let (registered, _, _) = register::register(rows, &nodes, &options).unwrap();
    let parent_main = registered
        .iter()
        .find(|r| r.get("key") == parent && r.get("role") == "main")
        .unwrap();
    assert_eq!((parent_main.get("move"), parent_main.get("evals")), ("5a5b", "-10"));
    assert!(registered.iter().any(|r| {
        r.get("key") == parent && r.get("move") == "5a4a" && r.get("role") == "bench"
    }));
    assert!(
        registered.iter().any(|r| {
            r.get("key") == child && r.get("move") == "5h6h" && r.get("role") == "bench"
        })
    );
    let book = positions_from_rows(registered.into_iter().enumerate().map(|(i, r)| Ok((i + 2, r))))
        .unwrap();
    let final_values = crate::book_tree::audit::evaluate(&book.0, draws).unwrap();
    let parent_index = book.0.keys().position(|k| *k == parent).unwrap();
    assert_eq!(final_values[parent_index], [Some(-10)]);
}

#[test]
fn joined_best_move_uses_backing_nodes_across_roots_and_is_idempotent() {
    use super::value::MoveValue;
    use crate::book_tree::register::{self, Node, NodeMove, Options};
    use crate::book_tree::schema::Schema;
    let a = key(&["5i5h"]);
    let ab = key(&["5i5h", "5a5b"]);
    let ac = key(&["5i5h", "5a4a"]);
    let mut roots = [RootValues::default(), RootValues::default()];
    let mut nodes = BTreeMap::new();
    for (key, ply, tree, moves) in [
        (ROOT, "1", 0, vec![("5i5h", 10, 100)]),
        (a.as_str(), "2", 1, vec![("5a5b", -10, 100), ("5a4a", -30, 900)]),
        (ab.as_str(), "3", 0, vec![("5h6h", 200, 100), ("5h4i", 10, 100)]),
        (ac.as_str(), "3", 0, vec![("5h4h", 30, 100)]),
    ] {
        roots[tree].moves.insert(
            key.into(),
            moves
                .iter()
                .map(|(mv, value, nodes)| MoveValue {
                    mv: (*mv).into(),
                    value: *value,
                    nodes: *nodes,
                    expanded: true,
                    book_value: None,
                    destination_level: None,
                    cond: "test".into(),
                })
                .collect(),
        );
        nodes.insert(
            key.into(),
            Node {
                ply: ply.into(),
                remaining: 2,
                nodes: moves[0].2,
                tree,
                moves: moves
                    .into_iter()
                    .map(|(mv, value, _)| NodeMove {
                        app_human_ok: None,
                        mv: mv.into(),
                        value,
                        cond: "test".into(),
                        value_kind: "tree:2".into(),
                    })
                    .collect(),
            },
        );
    }
    let settings = settings();
    let mut deeper = reading(&ac, &[("5h4h", 30)], &settings);
    deeper.nodes_limit = Some(900);
    let readings = BTreeMap::from([
        (ab.clone(), reading(&ab, &[("5h6h", 200), ("5h4i", 10)], &settings)),
        (ac.clone(), deeper),
    ]);
    let schema = Schema::default();
    let options = Options {
        since: "tag",
        note: "",
        alt_gap: 40,
        bench_expanded: false,
        bench_single: false,
        source: "ext",
        lineage: "book:test",
        schema: &schema,
        replace_curated: false,
        revive_bench: false,
        kept: None,
    };
    let draws = DrawValues {
        black: -70,
        white: 70,
    };
    assert_eq!(nodes[&a].moves[0].mv, "5a5b");
    assert_eq!(nodes[&a].nodes, 100);
    let original = nodes.clone();
    join_roots(&[], &mut nodes, &options, draws, 40, Flips::Shared).unwrap();
    joined_nodes(&mut nodes, &roots, &readings, None, &[], options.alt_gap).unwrap();
    assert_eq!(nodes[&a].moves[0].mv, "5a4a");
    assert_eq!(nodes[&a].nodes, 900);
    assert_eq!(nodes[ROOT].nodes, 900);
    assert_eq!(nodes[&ab].nodes, 100);
    assert_eq!(nodes[&ac].nodes, 900);
    let (rows, _, _) = register::register(Vec::new(), &nodes, &options).unwrap();
    for key in [a.as_str(), ROOT] {
        let main = rows.iter().find(|r| r.get("key") == key && r.get("role") == "main").unwrap();
        assert_eq!(main.get("nodes"), "9e2");
    }
    nodes = original;
    join_roots(&rows, &mut nodes, &options, draws, 40, Flips::Shared).unwrap();
    joined_nodes(&mut nodes, &roots, &readings, None, &rows, options.alt_gap).unwrap();
    let (again, _, _) = register::register(rows.clone(), &nodes, &options).unwrap();
    assert_eq!(
        crate::book_tree::master_table::format_master(&rows),
        crate::book_tree::master_table::format_master(&again)
    );
    nodes.remove(&ac);
    nodes.get_mut(&a).unwrap().nodes = 100;
    joined_nodes(&mut nodes, &roots, &readings, None, &rows, options.alt_gap).unwrap();
    assert_eq!(nodes[&a].nodes, 900);
    assert_eq!(nodes[ROOT].nodes, 900);
    let mut unread = nodes[&a].moves[0].clone();
    unread.mv = "5a6a".into();
    nodes.get_mut(&a).unwrap().moves.insert(0, unread);
    nodes.get_mut(&a).unwrap().nodes = 100;
    joined_nodes(&mut nodes, &roots, &readings, None, &rows, options.alt_gap).unwrap();
    assert_eq!(nodes[&a].nodes, 900);
    assert_eq!(nodes[ROOT].nodes, 900);
}

#[test]
fn reapplying_borrow_value_keeps_nodes_when_only_the_new_bench_has_a_reading() {
    assert_unplayed_branch_does_not_supply_nodes(false);
}

#[test]
fn borrow_value_does_not_use_nodes_from_the_top_ranked_record() {
    assert_unplayed_branch_does_not_supply_nodes(true);
}

fn assert_unplayed_branch_does_not_supply_nodes(has_record: bool) {
    use crate::book_tree::master_table::{format_master, test_row};

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let master_exit = key(&["5i5h"]);
    let read_exit = key(&["5i4i"]);
    let mut db = BookDb::default();
    db.entries.insert(
        ROOT.into(),
        PositionEntry {
            sfen: format!("{ROOT} 1"),
            moves: ["5i5h", "5i4i"]
                .into_iter()
                .map(|mv| BookMove {
                    move_usi: Some(mv.into()),
                    ponder_usi: None,
                    value: 0,
                    depth: 10,
                    count: 1,
                })
                .collect(),
        },
    );
    db.write(&d.join("big.db")).unwrap();
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n"),
    )
    .unwrap();
    let row = |key: &str, ply: &str, mv: &str, role: &str, evals: &str| {
        test_row(&[
            ("key", key.into()),
            ("ply", ply.into()),
            ("move", mv.into()),
            ("role", role.into()),
            ("source", "read".into()),
            ("tier", "wide".into()),
            ("since", "tag".into()),
            ("evals", evals.into()),
        ])
    };
    let master = d.join("moves.tsv");
    let mut rows = vec![row(&master_exit, "2", "5a5b", "main", "0")];
    std::fs::write(&master, format_master(&rows)).unwrap();
    let mut args = cut_args(d, "cut", Some(master.clone()));
    args.set_check_every(0);
    super::cut::run(args).unwrap();
    if has_record {
        rows.push(row(ROOT, "1", "5i5h", "main", "0"));
        rows.push(row(ROOT, "1", "5i4i", "record", ""));
        std::fs::write(&master, format_master(&rows)).unwrap();
    }
    let settings = settings();
    let journal = d.join("journal");
    let cp = if has_record { -200 } else { 200 };
    Journal::open(&journal, &settings.fingerprint)
        .unwrap()
        .append(reading(&read_exit, &[("5a4a", cp)], &settings), &settings, "fixture".into())
        .unwrap();

    let apply = |out| {
        super::value::run(ValueArgs::for_test(
            d.join("cut"),
            journal.clone(),
            master.clone(),
            d.join(out),
            true,
        ))
        .unwrap();
        std::fs::read_to_string(&master).unwrap()
    };
    let first = apply("out");
    let rows = parse_master(&first).unwrap();
    let main = rows.iter().find(|r| r.get("key") == ROOT && r.get("role") == "main").unwrap();
    assert_eq!((main.get("move"), main.get("nodes")), ("5i5h", "0"));
    let other = rows.iter().find(|r| r.get("key") == ROOT && r.get("move") == "5i4i").unwrap();
    assert_eq!(other.get("role"), if has_record { "record" } else { "bench" });
    if !has_record {
        assert_eq!(apply("out-again"), first);
    }
}

#[test]
fn joined_nodes_cross_opponent_turn_and_apply_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let b = key(&["5i5h"]);
    let c = key(&["5i5h", "5a5b"]);
    let branch = key(&["5i5h", "5a5b", "5h6h"]);
    let shallow = key(&["5i5h", "5a5b", "5h6h", "5b6b"]);
    let deep = key(&["5i5h", "5a5b", "5h4h"]);
    let joined = child(&shallow, "6h7h").unwrap();
    let mut db = BookDb::default();
    for (key, moves) in [
        (ROOT, vec!["5i5h"]),
        (b.as_str(), vec!["5a5b"]),
        (c.as_str(), vec!["5h6h", "5h4h"]),
        (branch.as_str(), vec!["5b6b"]),
        (shallow.as_str(), vec!["6h7h"]),
    ] {
        db.entries.insert(
            key.into(),
            PositionEntry {
                sfen: format!("{key} 1"),
                moves: moves
                    .into_iter()
                    .map(|mv| BookMove {
                        move_usi: Some(mv.into()),
                        ponder_usi: None,
                        value: 0,
                        depth: 10,
                        count: 1,
                    })
                    .collect(),
            },
        );
    }
    db.write(&d.join("big.db")).unwrap();
    std::fs::write(d.join("roots.jsonl"), format!(
        "{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n{{\"id\":\"r2\",\"root\":\"sfen {branch} 4\",\"own\":\"w\"}}\n"
    )).unwrap();
    let mut args = cut_args(d, "cut", None);
    args.set_check_every(0);
    super::cut::run(args).unwrap();
    let settings = settings();
    let deeper = settings.with_overrides(settings.multipv, 900).unwrap();
    let cache = BTreeMap::from([
        (shallow.clone(), reading(&shallow, &[("6h7h", 10)], &settings)),
        (deep.clone(), reading(&deep, &[("5b4b", 30)], &deeper)),
        (joined.clone(), reading(&joined, &[("6b7b", 200)], &settings)),
    ]);
    let (meta, trees) = read_cut(&d.join("cut")).unwrap();
    let work = tempfile::tempdir().unwrap();
    let before = value_root(
        &meta.roots[0],
        &trees[0],
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert!(!trees[0].nodes[ROOT].read && !trees[0].nodes[&c].read);
    assert_eq!(before.moves[&c][0].mv, "5h6h");
    assert_eq!((before.nodes[ROOT], before.nodes[&c]), (100, 100));
    let journal = d.join("journal");
    {
        let mut journal = Journal::open(&journal, &settings.fingerprint).unwrap();
        for (key, reading) in cache {
            let condition = if key == deep { &deeper } else { &settings };
            journal.append(reading, condition, "fixture".into()).unwrap();
        }
    }
    let master = d.join("moves.tsv");
    std::fs::write(&master, crate::book_tree::master_table::format_master(&[])).unwrap();
    super::value::run(ValueArgs::for_test(
        d.join("cut"),
        journal.clone(),
        master.clone(),
        d.join("out"),
        true,
    ))
    .unwrap();
    let first = std::fs::read_to_string(&master).unwrap();
    let rows = parse_master(&first).unwrap();
    for (key, mv) in [(ROOT, "5i5h"), (c.as_str(), "5h4h")] {
        let row = rows.iter().find(|r| r.get("key") == key && r.get("role") == "main").unwrap();
        assert_eq!(row.get("move"), mv);
        assert_eq!(row.get("nodes"), "9e2");
    }
    super::value::run(ValueArgs::for_test(
        d.join("cut"),
        journal,
        master.clone(),
        d.join("out-again"),
        true,
    ))
    .unwrap();
    assert_eq!(std::fs::read_to_string(&master).unwrap(), first);
}

#[test]
fn default_cut_reads_only_exits_and_value_ranks_opponent_moves() {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        cut: CutArgs,
    }

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let book = d.join("big.db");
    let roots = d.join("roots.jsonl");
    let cut = d.join("cut");
    write_book(&book);
    std::fs::write(
        &roots,
        serde_json::json!({"id":"r1","root":format!("sfen {ROOT} 1"),"own":"b"}).to_string(),
    )
    .unwrap();
    let args = Cli::parse_from([
        "cut",
        "--book",
        book.to_str().unwrap(),
        "--roots",
        roots.to_str().unwrap(),
        "--out",
        cut.to_str().unwrap(),
        "--max-plies",
        "2",
        "--opp-top",
        "3",
    ]);
    super::cut::run(args.cut).unwrap();
    let (meta, trees) = read_cut(&cut).unwrap();
    assert_eq!(meta.params.check_every, 0);
    assert!(trees[0].nodes.values().all(|n| !n.read || n.kind != Kind::Inner));

    let settings = settings();
    let journal = d.join("journal.jsonl");
    let mut writer = Journal::open(&journal, &settings.fingerprint).unwrap();
    for (moves, mv, value) in [
        (["5i5h", "5a5b"], "5h4g", 10),
        (["5i5h", "5a4a"], "5h5g", 30),
        (["5i5h", "5a6a"], "5h6g", 50),
        (["5i4i", "5a4a"], "4i3i", 20),
    ] {
        writer
            .append(reading(&key(&moves), &[(mv, value)], &settings), &settings, "test".into())
            .unwrap();
    }
    drop(writer);
    let master = d.join("moves.tsv");
    std::fs::write(&master, crate::book_tree::master_table::format_master(&[])).unwrap();
    super::value::run(ValueArgs::for_test(
        cut.clone(),
        journal.clone(),
        master.clone(),
        d.join("out"),
        true,
    ))
    .unwrap();
    let opponent = key(&["5i5h"]);
    let mut rows = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
    for (mv, role, value) in [
        ("5a5b", "main", "-10"),
        ("5a4a", "alt", "-30"),
        ("5a6a", "bench", "-50"),
    ] {
        let row = rows.iter().find(|r| r.get("key") == opponent && r.get("move") == mv).unwrap();
        assert_eq!((row.get("role"), row.get("source"), row.get("evals")), (role, "ext", value));
    }

    let blocked = rows
        .iter_mut()
        .find(|r| r.get("key") == opponent && r.get("move") == "5a6a")
        .unwrap();
    blocked.set("role", "record".into());
    let blocked = blocked.clone();
    std::fs::write(&master, crate::book_tree::master_table::format_master(&rows)).unwrap();
    super::value::run(ValueArgs::for_test(cut, journal, master.clone(), d.join("out2"), true))
        .unwrap();
    let rows = parse_master(&std::fs::read_to_string(master).unwrap()).unwrap();
    assert!(rows.contains(&blocked));
}

#[test]
fn value_applies_each_readings_condition_and_nodes_from_a_mixed_journal() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":6}}\n"),
    )
    .unwrap();
    super::cut::run(cut_args(d, "cut", None)).unwrap();
    let a = settings();
    let b = a.with_overrides(a.multipv, a.nodes + 100).unwrap();
    let cache = readings(&a, &[("5i5h", 10)]);
    let changed = key(&["5i5h", "5a4a"]);
    let unchanged = key(&["5i5h", "5a5b"]);
    let journal_path = d.join("journal");
    {
        let mut journal = Journal::open(&journal_path, &a.fingerprint).unwrap();
        for reading in cache.values() {
            journal.append(reading.clone(), &a, "fixture".into()).unwrap();
        }
        let mut reading = cache[&changed].clone();
        reading.nodes_limit = Some(b.nodes);
        journal.append(reading, &b, "fixture".into()).unwrap();
    }
    let master = d.join("moves.tsv");
    std::fs::write(&master, crate::book_tree::master_table::format_master(&[])).unwrap();
    super::value::run(ValueArgs::for_test(
        d.join("cut"),
        journal_path.clone(),
        master.clone(),
        d.join("out"),
        true,
    ))
    .unwrap();
    let rows = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
    for (key, settings) in [(&changed, &b), (&unchanged, &a)] {
        let row = rows.iter().find(|row| row.get("key") == key).unwrap();
        assert_eq!(row.get("cond"), &settings.fingerprint[..8]);
        assert_eq!(row.get("nodes"), crate::book_tree::master_table::format_nodes(settings.nodes));
    }
    for row in rows.iter().filter(|row| row.get("key") == ROOT) {
        assert_eq!(row.get("nodes"), crate::book_tree::master_table::format_nodes(a.nodes));
    }
    let opponent = key(&["5i5h"]);
    for (mv, settings, role) in [("5a5b", &a, "main"), ("5a4a", &b, "bench")] {
        let row = rows
            .iter()
            .find(|row| row.get("key") == opponent && row.get("move") == mv)
            .unwrap();
        assert_eq!(row.get("role"), role);
        assert_eq!(row.get("cond"), &settings.fingerprint[..8]);
        assert_eq!(row.get("nodes"), crate::book_tree::master_table::format_nodes(a.nodes));
    }
    let before = std::fs::read(&master).unwrap();
    super::value::run(ValueArgs::for_test(
        d.join("cut"),
        journal_path,
        master.clone(),
        d.join("out-again"),
        true,
    ))
    .unwrap();
    assert_eq!(std::fs::read(&master).unwrap(), before);
    assert!(
        rows.iter()
            .filter(|row| row.get("key") == ROOT)
            .any(|row| row.get("cond") == "unknown")
    );
}

#[test]
fn value_root_preserves_own_nodes_and_selected_descendants_nodes() {
    let s = settings();
    let tree = cut_root(&root(), &params(4, 100), &mut lookup, None, &BTreeMap::new()).unwrap();
    let mut cache = readings(&s, &[("5i5h", 10)]);
    cache.get_mut(ROOT).unwrap().nodes_limit = Some(2000);
    cache.get_mut(&key(&["5i5h", "5a4a"])).unwrap().nodes_limit = Some(900);
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &cache.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        DrawValues {
            black: -70,
            white: 70,
        },
        Some(40),
        work.path(),
    )
    .unwrap();
    assert_eq!(values.nodes[ROOT], 2000);
    let branch = key(&["5i5h"]);
    assert_eq!(values.moves[&branch][0].mv, "5a5b");
    assert_eq!(values.nodes[&branch], 100);
    assert_eq!(values.moves[&branch].iter().find(|m| m.mv == "5a5b").unwrap().nodes, 100);
    assert_eq!(values.moves[&branch].iter().find(|m| m.mv == "5a4a").unwrap().nodes, 900);
    let nodes = register_nodes(0, &root(), "own", &tree, &values, &BTreeSet::new(), 4, &cache);
    assert_eq!(nodes[ROOT].nodes, 2000);
}

#[test]
fn cap_skip_keeps_unfinished_nodes_out_of_reads_and_queue() {
    let mut p = params(4, 3);
    p.cap_exit = cut::CapExit::Skip;
    let tree = cut_root(&root(), &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    let caps: Vec<_> = tree.nodes.values().filter(|n| n.kind == Kind::Cap).collect();
    assert_eq!(caps.len(), 2);
    assert!(caps.iter().all(|n| !n.read));
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    std::fs::write(
        d.join("roots.jsonl"),
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n"),
    )
    .unwrap();
    let mut args = cut_args(d, "cut", None);
    args.cap_exit = cut::CapExit::Skip;
    args.max_positions = 3;
    args.set_check_every(0);
    cut::run(args).unwrap();
    let (meta, trees) = read_cut(&d.join("cut")).unwrap();
    assert_eq!(meta.skipped_caps, 2);
    assert!(trees[0].nodes.values().all(|n| !n.read));
    assert_eq!(std::fs::read_to_string(d.join("cut/reads.tsv")).unwrap(), "key\tply\n");
    assert_eq!(std::fs::read_to_string(d.join("cut/targets.jsonl")).unwrap(), "");
    let summary = std::fs::read_to_string(d.join("cut/summary.tsv")).unwrap();
    assert!(summary.lines().next().unwrap().ends_with("\tskipped_caps"));
    assert!(summary.lines().nth(1).unwrap().ends_with("\t2"));
    let work = tempfile::tempdir().unwrap();
    let result = value_root(
        &root(),
        &trees[0],
        &ValueInput {
            readings: &BTreeMap::new(),
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert!(result.moves.values().all(Vec::is_empty));
}

#[test]
fn master_follow_crosses_master_and_book_and_reads_unknown_main() {
    let e = key(&["5i4i", "5a4a"]);
    let next = child(&e, "4i4h").unwrap();
    let leaf = child(&next, "4a3a").unwrap();
    let values = BTreeMap::from([
        (
            ROOT.to_owned(),
            MasterValue {
                main: Some(1),
                best: Some(99),
            },
        ),
        (
            e.clone(),
            MasterValue {
                main: Some(2),
                best: Some(90),
            },
        ),
    ]);
    let moves = BTreeMap::from([
        (ROOT.to_owned(), vec!["5i4i".into(), "5i5h".into()]),
        (key(&["5i4i"]), vec!["5a5b".into()]),
        (e.clone(), vec!["4i4h".into(), "4i5i".into()]),
    ]);
    let stop = MasterStop {
        values: &values,
        mode: MasterExit::Follow,
        moves: &moves,
    };
    let mut book_lookup = |sfen: &str| {
        if crate::book_db::strip_ply(sfen) == next {
            Ok(vec![BookEntryMove {
                move_usi: "4a3a".into(),
                value: 10,
                depth: 1,
                move_count: 1,
            }])
        } else {
            lookup(sfen)
        }
    };
    let tree = cut_root(&root(), &params(10, 100), &mut book_lookup, Some(&stop), &BTreeMap::new())
        .unwrap();
    assert_eq!(tree.edges.iter().filter(|e| e.key == ROOT).count(), 1);
    assert!(!tree.nodes.contains_key(&key(&["5i5h"])));
    assert!(!tree.nodes.contains_key(&key(&["5i4i", "5a5b"])));
    assert!(
        tree.edges
            .iter()
            .any(|x| x.key == e && x.mv == "4i4h" && x.master && x.book_value.is_none())
    );
    assert_eq!(tree.nodes[&leaf].kind, Kind::Nobook);
    assert!(tree.nodes[&leaf].read);

    let mut unknown = values.clone();
    unknown.get_mut(&e).unwrap().main = None;
    let stop = MasterStop {
        values: &unknown,
        ..stop
    };
    let tree =
        cut_root(&root(), &params(10, 100), &mut lookup, Some(&stop), &BTreeMap::new()).unwrap();
    assert_eq!((tree.nodes[&e].kind, tree.nodes[&e].read), (Kind::Master, true));
    assert!(!tree.nodes.contains_key(&next));
}

#[test]
fn master_follow_uses_main_and_alt_when_opponent_book_has_no_legal_moves() {
    let a = key(&["5i4i"]);
    let moves = BTreeMap::from([
        (ROOT.to_owned(), vec!["5i4i".into()]),
        (a.clone(), vec!["5a5b".into(), "5a6a".into(), "9a9b".into()]),
    ]);
    let values = BTreeMap::from([(
        ROOT.to_owned(),
        MasterValue {
            main: Some(1),
            best: Some(1),
        },
    )]);
    let stop = MasterStop {
        values: &values,
        mode: MasterExit::Follow,
        moves: &moves,
    };
    let tree = cut_root(
        &root(),
        &params(10, 100),
        &mut |_| Ok(Vec::new()),
        Some(&stop),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(tree.edges.iter().filter(|e| e.key == a).count(), 2);
    for mv in ["5a5b", "5a6a"] {
        let k = child(&a, mv).unwrap();
        assert_eq!((tree.nodes[&k].kind, tree.nodes[&k].read), (Kind::Nobook, true));
    }
}

#[test]
fn shared_cut_expands_once_assigns_shortest_root_and_breaks_ties_by_id() {
    let e = key(&["5i4i", "5a4a"]);
    let roots = vec![
        root(),
        RootInfo {
            id: "z".into(),
            key: e.clone(),
            ply: 5,
            ..root()
        },
        RootInfo {
            id: "a".into(),
            key: e.clone(),
            ply: 7,
            ..root()
        },
    ];
    let mut calls = BTreeMap::new();
    let mut counted = |sfen: &str| {
        *calls.entry(crate::book_db::strip_ply(sfen).to_owned()).or_insert(0) += 1;
        lookup(sfen)
    };
    let p = params(10, 100);
    let trees = cut::cut_shared(&roots, &p, &mut counted, None, &BTreeMap::new()).unwrap();
    assert!(calls.values().all(|&n| n == 1));
    assert!(trees[1].nodes.is_empty());
    assert_eq!(trees[2].nodes[&e].level, 0);
    assert_eq!(trees[2].nodes[&e].ply, 7);
    assert!(!trees[0].nodes.contains_key(&e));
    assert!(trees[0].edges.iter().any(|edge| edge.child == e));
    let mut reversed = roots.clone();
    reversed.reverse();
    let mut other = cut::cut_shared(&reversed, &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    other.reverse();
    assert_eq!(trees, other);
}

#[test]
fn shared_cut_files_are_deterministic_and_value_crosses_owner_edges() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    let e = key(&["5i4i", "5a4a"]);
    let roots = [
        format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}"),
        format!("{{\"id\":\"r2\",\"root\":\"sfen {e} 3\",\"own\":\"b\"}}"),
    ];
    for (out, threads, reverse) in [("cut1", 1, false), ("cut2", 4, true)] {
        let mut lines = roots.clone();
        if reverse {
            lines.reverse();
        }
        std::fs::write(d.join("roots.jsonl"), lines.join("\n")).unwrap();
        let mut args = cut_args(d, out, None);
        args.shared = true;
        args.set_check_every(0);
        args.set_parts(vec![2, 1], None, None);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| cut::run(args))
            .unwrap();
    }
    for file in [
        META,
        NODES,
        EDGES,
        "reads.tsv",
        "targets.jsonl",
        "summary.tsv",
        "parts/part-0.jsonl",
        "parts/part-1.jsonl",
    ] {
        assert_eq!(
            std::fs::read(d.join("cut1").join(file)).unwrap(),
            std::fs::read(d.join("cut2").join(file)).unwrap(),
            "{file}"
        );
    }
    let (meta, trees) = read_cut(&d.join("cut1")).unwrap();
    let s = settings();
    let cache = readings(&s, &[]);
    let input = ValueInput {
        readings: &cache,
        master: &BTreeMap::new(),
        master_known: &BTreeMap::new(),
        conditions: &BTreeMap::new(),
    };
    let work = tempfile::tempdir().unwrap();
    let values = value::value_shared(
        &meta.roots,
        &trees,
        &input,
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    let merged = Subtree {
        nodes: trees.iter().flat_map(|t| t.nodes.clone()).collect(),
        edges: trees.iter().flat_map(|t| t.edges.clone()).collect(),
    };
    let expected =
        value_root(&root(), &merged, &input, DrawValues::default(), Some(40), work.path()).unwrap();
    assert_eq!(values[0].moves[ROOT], expected.moves[ROOT]);
    assert_eq!(values[1].moves[&e], expected.moves[&e]);
    let journal = d.join("journal.jsonl");
    let mut j = Journal::open(&journal, &s.fingerprint).unwrap();
    for reading in cache.values() {
        j.append(reading.clone(), &s, "test".into()).unwrap();
    }
    drop(j);
    let master = d.join("moves.tsv");
    std::fs::write(&master, crate::book_tree::master_table::format_master(&[])).unwrap();
    value::run(ValueArgs::for_test(d.join("cut1"), journal, master, d.join("value"), false))
        .unwrap();
    assert_eq!(std::fs::read_to_string(d.join("value/roots.tsv")).unwrap().lines().count(), 3);
}

#[test]
fn cap_skip_values_complete_branch_without_registering_incomplete_ancestors() {
    let mut p = params(10, 3);
    p.cap_exit = cut::CapExit::Skip;
    p.check_every = 0;
    let a = key(&["5i5h"]);
    let mut partial_book = |sfen: &str| {
        if crate::book_db::strip_ply(sfen) == a {
            Ok(Vec::new())
        } else {
            lookup(sfen)
        }
    };
    let tree = cut_root(&root(), &p, &mut partial_book, None, &BTreeMap::new()).unwrap();
    let s = settings();
    let cache = BTreeMap::from([(a.clone(), reading(&a, &[("5a4a", -25)], &s))]);
    let work = tempfile::tempdir().unwrap();
    let result = value_root(
        &root(),
        &tree,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert!(result.moves[ROOT].is_empty());
    assert_eq!(result.moves[&a][0].value, -25);
    for (key, node) in &tree.nodes {
        if node.kind == Kind::Cap {
            assert!(result.moves[key].is_empty());
        }
    }
    let registered =
        register_nodes(0, &root(), "opp", &tree, &result, &BTreeSet::new(), p.max_plies, &cache);
    assert_eq!(registered.len(), 1);
    assert!(registered.contains_key(&a));
}

#[test]
fn follow_shared_cut_roundtrips_master_edges_and_propagates_leaf_values() {
    use crate::book_tree::master_table::{format_master, test_row};
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    let e = key(&["5i4i", "5a4a"]);
    let leaf = child(&e, "4i4h").unwrap();
    let master = d.join("moves.tsv");
    let rows = [(ROOT, "5i4i"), (e.as_str(), "4i4h")].map(|(key, mv)| {
        test_row(&[
            ("key", key.into()),
            ("move", mv.into()),
            ("ply", "1".into()),
            ("role", "main".into()),
            ("evals", "10".into()),
            ("source", "read".into()),
            ("nodes", "100".into()),
            ("tier", "wide".into()),
            ("since", "tag".into()),
        ])
    });
    std::fs::write(&master, format_master(&rows)).unwrap();
    std::fs::write(d.join("roots.jsonl"), format!(
        "{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}\n{{\"id\":\"r2\",\"root\":\"sfen {e} 3\",\"own\":\"b\"}}\n"
    )).unwrap();
    let mut args = cut_args(d, "cut", Some(master.clone()));
    args.master_exit = MasterExit::Follow;
    args.shared = true;
    args.set_check_every(0);
    cut::run(args).unwrap();
    let (meta, trees) = read_cut(&d.join("cut")).unwrap();
    assert!(trees[0].edges.iter().any(|e| e.key == ROOT && e.master));
    assert!(
        trees[1]
            .edges
            .iter()
            .any(|edge| edge.key == e && edge.master && edge.book_value.is_none())
    );
    assert_eq!(trees[1].nodes[&leaf].kind, Kind::Nobook);
    let s = settings();
    let cache = BTreeMap::from([(leaf.clone(), reading(&leaf, &[("4a3a", 25)], &s))]);
    let work = tempfile::tempdir().unwrap();
    let all = value::value_shared(
        &meta.roots,
        &trees,
        &ValueInput {
            readings: &cache,
            master: &BTreeMap::new(),
            master_known: &BTreeMap::new(),
            conditions: &BTreeMap::new(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert_eq!(all[0].moves[ROOT][0].value, -25);
    assert_eq!(all[1].moves[&e][0].value, -25);
    let journal = d.join("journal.jsonl");
    let mut j = Journal::open(&journal, &s.fingerprint).unwrap();
    j.append(cache[&leaf].clone(), &s, "test".into()).unwrap();
    drop(j);
    value::run(ValueArgs::for_test(
        d.join("cut"),
        journal,
        master.clone(),
        d.join("value"),
        true,
    ))
    .unwrap();
    let updated = parse_master(&std::fs::read_to_string(master).unwrap()).unwrap();
    assert!(updated.iter().any(|r| r.get("key") == ROOT && r.get("move") == "5i4i"));
}

#[test]
fn shared_cut_keeps_opposite_own_policies_separate() {
    let white = RootInfo {
        id: "white".into(),
        own: "w".into(),
        key: key(&["5i5h"]),
        ply: 2,
    };
    let roots = [root(), white];
    let p = params(4, 100);
    let shared = cut::cut_shared(&roots, &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    for (i, root) in roots.iter().enumerate() {
        assert_eq!(shared[i], cut_root(root, &p, &mut lookup, None, &BTreeMap::new()).unwrap());
    }
}

#[test]
fn borrow_value_direct_lookup_registers_with_flipped_joins() {
    use crate::book_backprop::FlipFailure;
    use crate::book_tree::master_table::{format_master, test_row};

    const T: &str = "4k4/9/9/9/9/9/9/4K4/9 b -";
    let c1 = child(ROOT, "5i4i").unwrap();
    let c2 = child(&c1, "5a4a").unwrap();
    let c3 = child(&c2, "4i5i").unwrap();
    // 千日手と出口の優劣が先後で逆になる循環へ、T の手が反転して合流する。
    for existing_join in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write_book(&d.join("big.db"));
        std::fs::write(
            d.join("roots.jsonl"),
            format!("{{\"id\":\"r1\",\"root\":\"sfen {T} 1\",\"own\":\"b\"}}\n"),
        )
        .unwrap();
        cut::run(cut_args(d, "cut", None)).unwrap();
        let settings = settings();
        let journal = d.join("journal.jsonl");
        {
            let mut j = Journal::open(&journal, &settings.fingerprint).unwrap();
            j.append(
                reading(T, &[("5h5i", 0), ("5h4h", -100)], &settings),
                &settings,
                "test".into(),
            )
            .unwrap();
        }
        let mut entries = vec![
            (ROOT, "5i4i", "main", "0"),
            (ROOT, "5i6i", "alt", "-30"),
            (c1.as_str(), "5a4a", "main", "0"),
            (c2.as_str(), "4i5i", "main", "0"),
            (c3.as_str(), "4a5a", "main", "0"),
        ];
        if existing_join {
            entries.push((T, "5h5i", "main", "0"));
        }
        let rows: Vec<_> = entries
            .into_iter()
            .map(|(key, mv, role, eval)| {
                test_row(&[
                    ("key", key.into()),
                    ("ply", "1".into()),
                    ("move", mv.into()),
                    ("role", role.into()),
                    ("source", "read".into()),
                    ("evals", eval.into()),
                    ("tier", "wide".into()),
                    ("since", "old".into()),
                ])
            })
            .collect();
        let master = d.join("moves.tsv");
        let original = format_master(&rows);
        std::fs::write(&master, &original).unwrap();
        let args = || {
            ValueArgs::for_test(
                d.join("cut"),
                journal.clone(),
                master.clone(),
                d.join("value"),
                true,
            )
        };
        let error = value::run(args()).unwrap_err();
        assert!(error.downcast_ref::<FlipFailure>().is_some(), "{error:#}");
        assert_eq!(std::fs::read_to_string(&master).unwrap(), original);
        assert!(!d.join("value").exists());

        let mut direct = args();
        direct.direct_lookup = true;
        value::run(direct).unwrap();
        let registered = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
        let main = registered
            .iter()
            .find(|r| r.get("key") == T && r.get("role") == "main")
            .unwrap();
        assert_eq!((main.get("move"), main.get("evals")), ("5h5i", "-70"));
        let added = registered
            .iter()
            .find(|r| r.get("key") == T && r.get("move") == "5h4h")
            .unwrap();
        assert_eq!(
            (added.get("source"), added.get("role"), added.get("evals")),
            ("ext", "alt", "-100")
        );
        assert!(d.join("value/roots.tsv").exists());
    }
}

#[test]
fn single_legal_cut_enqueue_serve_value_and_skip_journal() {
    use crate::book_tree::tests::{SINGLE_LEGAL, serve_args};
    use crate::book_tree::{queue, service};
    use clap::Parser;
    #[derive(Parser)]
    struct Enqueue {
        #[command(flatten)]
        args: queue::EnqueueArgs,
    }
    for (terminal, expected) in [("", -456), ("win", -30000), ("win_empty", 0), ("resign", 0)] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write_book(&d.join("big.db"));
        std::fs::write(
            d.join("roots.jsonl"),
            format!("{{\"id\":\"forced\",\"root\":\"sfen {SINGLE_LEGAL} 1\",\"own\":\"w\"}}\n"),
        )
        .unwrap();
        cut::run(cut_args(d, "cut", None)).unwrap();
        let summary = std::fs::read_to_string(d.join("cut/summary.tsv")).unwrap();
        assert_eq!(summary.lines().nth(1).unwrap().split('\t').nth(2), Some("0"));
        let (_, trees) = read_cut(&d.join("cut")).unwrap();
        let next = child(SINGLE_LEGAL, "1a1b").unwrap();
        assert!(!trees[0].nodes[SINGLE_LEGAL].read);
        assert!(trees[0].nodes[&next].read);
        let engine = std::env::current_exe().unwrap();
        let state = d.join("state");
        let journal = d.join("journal");
        let args = serve_args(&state, &journal, &d.join("served"), &engine);
        let settings = Settings::new(&args.reading).unwrap();
        let mut answer = reading(&next, &[("3c3d", 456)], &settings);
        if !terminal.is_empty() {
            answer.bestmove = if terminal == "win_empty" {
                "win"
            } else {
                terminal
            }
            .into();
            answer.multipv = if terminal == "win" {
                vec![Pv {
                    mv: "win".into(),
                    cp: 30000,
                    depth: 0,
                }]
            } else {
                vec![]
            };
        }
        {
            let mut j = Journal::open(&journal, &settings.fingerprint).unwrap();
            j.append(answer, &settings, "fixture".into()).unwrap();
            assert!(j.get(SINGLE_LEGAL).is_none());
        }
        let from = d.join("cut/targets.jsonl");
        let cli = Enqueue::try_parse_from([
            std::ffi::OsStr::new("enqueue"),
            std::ffi::OsStr::new("--state"),
            state.as_os_str(),
            std::ffi::OsStr::new("--from"),
            from.as_os_str(),
        ])
        .unwrap();
        queue::enqueue(cli.args).unwrap();
        std::thread::scope(|scope| {
            let monitor = scope.spawn(|| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                loop {
                    let done = std::fs::read(state.join("targets.status.json"))
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                        .is_some_and(|status| {
                            status["targets"].as_array().is_some_and(|targets| {
                                !targets.is_empty()
                                    && targets.iter().all(|target| target["state"] == "DONE")
                            })
                        });
                    if done || std::time::Instant::now() >= deadline {
                        std::fs::write(state.join("stop"), "").unwrap();
                        return done;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            });
            service::serve(args).unwrap();
            assert!(monitor.join().unwrap(), "serve が DONE になりませんでした");
        });
        let line: Line =
            serde_json::from_str(std::fs::read_to_string(from).unwrap().trim()).unwrap();
        let status = std::fs::read_to_string(state.join("targets.status.json")).unwrap();
        assert!(status.contains("DONE"), "{status}");
        assert!(status.contains(&line.id));
        let master = d.join("master.tsv");
        std::fs::write(&master, format!("{}\n", COLUMNS.join("\t"))).unwrap();
        value::run(ValueArgs::for_test(
            d.join("cut"),
            journal.clone(),
            master.clone(),
            d.join("value"),
            true,
        ))
        .unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master).unwrap()).unwrap();
        let row = rows
            .iter()
            .find(|row| row.get("key") == SINGLE_LEGAL && row.get("move") == "1a1b")
            .unwrap();
        assert_eq!(row.get("evals"), expected.to_string());
        let mut args = cut_args(d, "parts", None);
        args.set_parts(vec![1], Some(journal), None);
        cut::run(args).unwrap();
        assert!(std::fs::read_to_string(d.join("parts/parts/part-0.jsonl")).unwrap().is_empty());
    }
}

#[test]
fn single_legal_checks_shared_roots_and_mate_keep_read_targets() {
    use crate::book_tree::tests::SINGLE_LEGAL;
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    let forced = RootInfo {
        key: SINGLE_LEGAL.into(),
        own: "w".into(),
        ..root()
    };
    let mut lookup = |sfen: &str| -> Result<Vec<BookEntryMove>> {
        Ok(if crate::book_db::strip_ply(sfen) == SINGLE_LEGAL {
            vec![BookEntryMove {
                move_usi: "1a1b".into(),
                value: 999,
                depth: 10,
                move_count: 1,
            }]
        } else {
            vec![]
        })
    };
    let empty = BTreeMap::new();
    for max_plies in [0, 4] {
        let p = params(max_plies, 100);
        let tree = cut_root(&forced, &p, &mut lookup, None, &empty).unwrap();
        assert!(!tree.nodes[SINGLE_LEGAL].read);
        assert!(tree.nodes[&next].read);
        assert_eq!(tree.edges.len(), 1);
        assert_eq!(tree.edges[0].mv, "1a1b");
    }
    let roots = [
        forced.clone(),
        RootInfo {
            id: "r2".into(),
            key: next.clone(),
            ply: 2,
            ..forced
        },
    ];
    let trees = cut::cut_shared(&roots, &params(4, 100), &mut lookup, None, &empty).unwrap();
    assert!(!trees[0].nodes[SINGLE_LEGAL].read);
    assert!(!trees[0].nodes.contains_key(&next));
    assert!(trees[1].nodes[&next].read);
    let mate = "3s1K1kr/7R1/5g3/9/9/9/9/9/9 w -";
    let tree = cut_root(
        &RootInfo {
            key: mate.into(),
            own: "w".into(),
            ..root()
        },
        &params(0, 1),
        &mut |_| Ok(vec![]),
        None,
        &empty,
    )
    .unwrap();
    assert!(tree.nodes[mate].read);
    assert_eq!(tree.nodes.len(), 1);
    assert!(tree.edges.is_empty());
}

#[test]
fn single_legal_master_read_uses_child_but_preserves_master_registration() {
    use crate::book_tree::tests::SINGLE_LEGAL;
    let parent = "8k/7R1/6K2/9/9/9/9/9/7L1 b -";
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    let root = RootInfo {
        key: parent.into(),
        ..root()
    };
    let master = BTreeMap::from([(
        SINGLE_LEGAL.into(),
        MasterValue {
            main: Some(999),
            best: Some(999),
        },
    )]);
    let empty = BTreeMap::new();
    let stop = MasterStop {
        values: &master,
        moves: &empty,
        mode: MasterExit::Read,
    };
    let tree = cut_root(
        &root,
        &params(4, 100),
        &mut |sfen| {
            Ok(if crate::book_db::strip_ply(sfen) == parent {
                vec![BookEntryMove {
                    move_usi: "2b1b".into(),
                    value: 1,
                    depth: 1,
                    move_count: 1,
                }]
            } else {
                vec![]
            })
        },
        Some(&stop),
        &empty,
    )
    .unwrap();
    assert_eq!(
        (tree.nodes[SINGLE_LEGAL].kind, tree.nodes[SINGLE_LEGAL].read),
        (Kind::Master, false)
    );
    assert!(tree.nodes[&next].read);
    let s = settings();
    let readings = BTreeMap::from([
        (parent.into(), reading(parent, &[("2b1b", 10)], &s)),
        (next.clone(), reading(&next, &[("3c3d", 456)], &s)),
    ]);
    let work = tempfile::tempdir().unwrap();
    let values = value_root(
        &root,
        &tree,
        &ValueInput {
            readings: &readings,
            master: &master,
            master_known: &BTreeMap::new(),
            conditions: &readings.keys().map(|key| (key.clone(), "test".into())).collect(),
        },
        DrawValues::default(),
        Some(40),
        work.path(),
    )
    .unwrap();
    assert_eq!(values.moves[parent][0].value, 456);
    assert_eq!(values.moves[SINGLE_LEGAL][0].value, -456);
    let nodes = register_nodes(0, &root, "opp", &tree, &values, &BTreeSet::new(), 4, &readings);
    assert!(!nodes.contains_key(SINGLE_LEGAL));
    let stop = MasterStop {
        mode: MasterExit::Use,
        ..stop
    };
    let tree = cut_root(
        &root,
        &params(4, 100),
        &mut |sfen| {
            Ok(if crate::book_db::strip_ply(sfen) == parent {
                vec![BookEntryMove {
                    move_usi: "2b1b".into(),
                    value: 1,
                    depth: 1,
                    move_count: 1,
                }]
            } else {
                vec![]
            })
        },
        Some(&stop),
        &empty,
    )
    .unwrap();
    assert!(!tree.nodes.contains_key(&next));
    assert!(!tree.nodes[SINGLE_LEGAL].read);
}

#[test]
fn single_legal_declaration_stays_an_engine_read() {
    use rshogi_core::movegen::{MoveList, generate_legal_all};
    use rshogi_core::types::EnteringKingRule;
    let key = "9/9/9/9/9/4K4/9/2B1k1B2/3L1L3 w -";
    let pos = crate::book_db::position_from_sfen(&format!("{key} 1")).unwrap();
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    assert_eq!(legal.len(), 1);
    assert_eq!(pos.declaration_win(EnteringKingRule::TryRule).to_usi(), "5h5i");
    let tree = cut_root(
        &RootInfo {
            key: key.into(),
            own: "w".into(),
            ..root()
        },
        &params(0, 1),
        &mut |_| Ok(vec![]),
        None,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(tree.nodes[key].read);
    assert_eq!(tree.nodes.len(), 1);
    assert!(tree.edges.is_empty());
}

#[test]
fn keep_exits_leaves_the_shortest_path_to_each_exit() {
    let mut p = params(4, 100);
    p.check_every = 0;
    let mut tree = cut_root(&root(), &p, &mut lookup, None, &BTreeMap::new()).unwrap();
    let leaf = key(&["5i4i", "5a4a", "4i5i"]);
    let inner = key(&["5i5h"]);
    let wanted = BTreeSet::from([leaf.clone(), inner.clone(), "missing".to_owned()]);
    let mut kept = cut::KeptExits::default();
    cut::keep_paths(&mut tree, &wanted, &mut kept).unwrap();
    assert_eq!(kept.exits, BTreeSet::from([leaf.clone()]));
    assert_eq!(kept.inner, BTreeSet::from([inner]));
    // 5i4i 5a4a の局面 (段 2) には段 3 の局面からも 5b4a で着く。段の小さい親の手だけを残す。
    assert_eq!(
        tree.nodes.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([key(&[]), key(&["5i4i"]), key(&["5i4i", "5a4a"]), leaf])
    );
    assert_eq!(
        tree.edges.iter().map(|e| e.mv.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["5i4i", "5a4a", "4i5i"])
    );
}

#[test]
fn keep_exits_cut_is_valued_from_the_kept_exit_reading_alone() {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        cut: CutArgs,
    }

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    std::fs::write(
        d.join("roots.jsonl"),
        serde_json::json!({"id":"r1","root":format!("sfen {ROOT} 1"),"own":"b"}).to_string(),
    )
    .unwrap();
    let exit = key(&["5i5h", "5a6a"]);
    let inner = key(&["5i5h"]);
    std::fs::write(d.join("keep.tsv"), format!("key\tnote\n{exit}\tx\n{inner}\ty\nnone\tz\n"))
        .unwrap();
    let args = Cli::parse_from([
        "cut",
        "--book",
        d.join("big.db").to_str().unwrap(),
        "--roots",
        d.join("roots.jsonl").to_str().unwrap(),
        "--out",
        d.join("cut").to_str().unwrap(),
        "--max-plies",
        "2",
        "--opp-top",
        "3",
        "--shared",
        "--keep-exits",
        d.join("keep.tsv").to_str().unwrap(),
    ]);
    super::cut::run(args.cut).unwrap();
    let (meta, trees) = read_cut(&d.join("cut")).unwrap();
    assert_eq!(meta.kept_exits, Some(1));
    assert_eq!(trees[0].nodes.len(), 3);
    assert_eq!(
        std::fs::read_to_string(d.join("cut/reads.tsv")).unwrap(),
        format!("key\tply\n{exit}\t3\n")
    );
    assert_eq!(
        std::fs::read_to_string(d.join("cut/keep_exits.tsv")).unwrap(),
        format!("key\tstate\n{exit}\tkept\n{inner}\tinner\nnone\tmissing\n")
    );

    // 残した出口の読みだけで値が付く。外した出口 (5a5b・5a4a の先) の読みは要らない。
    let settings = settings();
    let journal = d.join("journal.jsonl");
    let mut writer = Journal::open(&journal, &settings.fingerprint).unwrap();
    writer
        .append(reading(&exit, &[("5h6g", 50)], &settings), &settings, "test".into())
        .unwrap();
    drop(writer);
    let master = d.join("moves.tsv");
    std::fs::write(&master, crate::book_tree::master_table::format_master(&[])).unwrap();
    super::value::run(ValueArgs::for_test(
        d.join("cut"),
        journal,
        master.clone(),
        d.join("out"),
        true,
    ))
    .unwrap();
    let rows = parse_master(&std::fs::read_to_string(master).unwrap()).unwrap();
    let got: BTreeSet<_> = rows
        .iter()
        .map(|r| (r.get("key").to_owned(), r.get("move").to_owned(), r.get("evals").to_owned()))
        .collect();
    assert_eq!(
        got,
        BTreeSet::from([
            (ROOT.to_owned(), "5i5h".to_owned(), "50".to_owned()),
            (inner, "5a6a".to_owned(), "-50".to_owned()),
            (exit, "5h6g".to_owned(), "50".to_owned()),
        ])
    );
}

#[test]
fn keep_exits_drops_shared_roots_without_a_kept_exit() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write_book(&d.join("big.db"));
    let e = key(&["5i4i", "5a4a"]);
    std::fs::write(
        d.join("roots.jsonl"),
        [
            format!("{{\"id\":\"r1\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\"}}"),
            format!("{{\"id\":\"r2\",\"root\":\"sfen {e} 3\",\"own\":\"b\"}}"),
        ]
        .join("\n"),
    )
    .unwrap();
    // r2 の根の先の出口。共有では r2 が担当するので、r1 の部分木には残る局面が無い。
    let exit = key(&["5i4i", "5a4a", "4i5i"]);
    std::fs::write(d.join("keep.tsv"), format!("key\n{exit}\n")).unwrap();
    let mut args = cut_args(d, "cut", None);
    args.shared = true;
    args.set_check_every(0);
    args.set_keep_exits(d.join("keep.tsv"));
    cut::run(args).unwrap();
    let (meta, trees) = read_cut(&d.join("cut")).unwrap();
    assert_eq!(meta.roots.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r2"]);
    assert_eq!(
        trees[0].nodes.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([e, exit])
    );
    let summary = std::fs::read_to_string(d.join("cut/summary.tsv")).unwrap();
    assert_eq!(summary.lines().count(), 2);

    std::fs::write(d.join("keep.tsv"), "key\nnone\n").unwrap();
    let mut args = cut_args(d, "cut2", None);
    args.shared = true;
    args.set_check_every(0);
    args.set_keep_exits(d.join("keep.tsv"));
    assert!(cut::run(args).unwrap_err().to_string().contains("どの根の部分木の出口にも"));
    assert!(!d.join("cut2").exists());
    let mut args = cut_args(d, "cut3", None);
    args.shared = true;
    args.set_keep_exits(d.join("keep.tsv"));
    assert!(cut::run(args).unwrap_err().to_string().contains("--check-every 0"));
    // 根ごとに別の部分木に同じ局面が入る形では、登録で手順の手が消えるので受け付けない。
    let mut args = cut_args(d, "cut4", None);
    args.set_check_every(0);
    args.set_keep_exits(d.join("keep.tsv"));
    assert!(cut::run(args).unwrap_err().to_string().contains("--shared"));
}

#[test]
fn keep_exits_refuses_positions_with_moves_and_follows_one_level_parents() {
    let node = |level, kind, read| Node {
        ply: level as u32 + 1,
        level,
        kind,
        read,
    };
    let edge = |key: &str, mv: &str, child: &str| Edge {
        key: key.into(),
        mv: mv.into(),
        child: child.into(),
        book_value: None,
        extra: false,
        master: false,
    };
    // m は唯一の合法手で読む対象を c へ移した元データの局面。c へは根から 1 手の近道 (後から足された辺) もある。
    let tree = Subtree {
        nodes: BTreeMap::from([
            ("r".to_owned(), node(0, Kind::Inner, false)),
            ("a".to_owned(), node(1, Kind::Inner, false)),
            ("m".to_owned(), node(2, Kind::Master, false)),
            ("c".to_owned(), node(3, Kind::Nobook, true)),
        ]),
        edges: vec![
            edge("r", "x", "a"),
            edge("r", "z", "c"),
            edge("a", "y", "m"),
            edge("m", "only", "c"),
        ],
    };
    let mut pruned = tree.clone();
    let mut kept = cut::KeptExits::default();
    cut::keep_paths(&mut pruned, &BTreeSet::from(["m".to_owned()]), &mut kept).unwrap();
    assert!(kept.exits.is_empty() && pruned.nodes.is_empty());
    assert_eq!(kept.inner, BTreeSet::from(["m".to_owned()]));

    let mut pruned = tree.clone();
    let mut kept = cut::KeptExits::default();
    cut::keep_paths(&mut pruned, &BTreeSet::from(["c".to_owned()]), &mut kept).unwrap();
    // 段 3 の c からは段 2 の m を辿る。段 0 の根からの近道は、c の段と合わないので使わない。
    assert_eq!(pruned.nodes.len(), 4);
    assert_eq!(
        pruned.edges.iter().map(|e| e.mv.as_str()).collect::<Vec<_>>(),
        ["x", "y", "only"]
    );
}
