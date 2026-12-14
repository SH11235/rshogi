use super::journal::{Pv, Reading, Settings};
use super::model::{child, side};
use super::*;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";

pub(super) fn settings() -> Settings {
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
fn legal(key: &str) -> Vec<String> {
    let pos = crate::book_db::position_from_sfen(&format!("{key} 1")).unwrap();
    let mut list = MoveList::new();
    generate_legal_all(&pos, &mut list);
    let mut moves: Vec<_> = list.as_slice().iter().map(|m| m.to_usi()).collect();
    moves.sort();
    moves
}
pub(super) fn reading(key: &str, rows: &[(&str, i32)], settings: &Settings) -> Reading {
    let mut mp: Vec<_> = rows
        .iter()
        .map(|(m, v)| Pv {
            mv: (*m).into(),
            cp: *v,
            depth: 8,
        })
        .collect();
    for mv in legal(key) {
        if mp.len() == 3 {
            break;
        }
        if !mp.iter().any(|p| p.mv == mv) {
            mp.push(Pv {
                mv,
                cp: -600,
                depth: 8,
            });
        }
    }
    Reading {
        skipped: None,
        forced_move: None,
        tag: "fixture".into(),
        ply: 1,
        key: key.into(),
        time_limit_ms: None,
        nodes_limit: Some(settings.nodes),
        nodes: Some(101),
        sec: 0.1,
        threads: 1,
        hash: settings.hash,
        draw: settings.draw(),
        bestmove: mp[0].mv.clone(),
        multipv: mp,
    }
}
fn definition(dir: &Path, rounds: usize) -> Definition {
    let paths = dir.join("paths.tsv");
    std::fs::write(&paths,format!("{ROOT}\t1\t5i4i 5a4a 4i5i 4a5a 5i6i\tcycle\n{ROOT}\t1\t5i5h 5a5b 5h4i 5b4a\ttransposition\n")).unwrap();
    Definition {
        skip: None,
        source: None,
        paths,
        paths_sha256: None,
        out: dir.join("out"),
        depth: 5,
        opp_n: 1,
        stop: 300,
        own: "b".into(),
        rounds,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        extra: vec!["5i6i".into()],
        fingerprint: None,
        draw: 17,
        draw_black: None,
        draw_white: None,
    }
}
fn corpus(settings: &Settings) -> BTreeMap<String, Reading> {
    let mut cache = BTreeMap::new();
    let routes = [
        vec![
            ("5i5h", 30),
            ("5a5b", 50),
            ("5h4i", -100),
            ("5b4a", 50),
            ("4i5i", -100),
            ("4a5a", 50),
        ],
        vec![("5i4i", 20), ("5a4a", 50), ("4i5i", -100)],
    ];
    for route in routes {
        let mut key = ROOT.to_owned();
        for (mv, cp) in route {
            cache.entry(key.clone()).or_insert_with(|| reading(&key, &[(mv, cp)], settings));
            key = child(&key, mv).unwrap();
        }
    }
    cache.insert(
        ROOT.into(),
        reading(ROOT, &[("5i5h", 30), ("5i4i", 20), ("5i6i", 10)], settings),
    );
    // 未展開の良い手を回の境界で追加させる。
    let c = child(&child(ROOT, "5i4i").unwrap(), "5a4a").unwrap();
    cache.insert(c.clone(), reading(&c, &[("4i5i", -100), ("4i3i", 10), ("4i4h", 0)], settings));
    loop {
        let mut added = Vec::new();
        for (key, r) in &cache {
            for p in &r.multipv {
                let c = child(key, &p.mv).unwrap();
                if !cache.contains_key(&c) {
                    added.push(c);
                }
            }
        }
        let before = cache.len();
        for key in added {
            let mv = legal(&key);
            cache
                .entry(key.clone())
                .or_insert_with(|| reading(&key, &[(&mv[0], 500)], settings));
        }
        // STOP の外側の読みは評価集合へ漏れないことも検査する。
        if cache.len() == before || cache.len() > 100 {
            break;
        }
    }
    cache
}

fn bfs(tree: &mut Tree, cache: &BTreeMap<String, Reading>) {
    for round in 0..=tree.def.rounds {
        let mut layer: BTreeSet<_> = tree.roots.keys().cloned().collect();
        let mut seen = layer.clone();
        for depth in 0..=tree.def.depth {
            let mut next = BTreeSet::new();
            for key in layer {
                tree.level
                    .entry(key.clone())
                    .and_modify(|d| *d = (*d).min(depth))
                    .or_insert(depth);
                tree.nodes.entry(key.clone()).or_insert_with(|| cache[&key].clone());
                if depth == tree.def.depth {
                    continue;
                }
                let mp = &tree.nodes[&key].multipv;
                let game = tree.game.get(&key).cloned().unwrap_or_default();
                let mut picks = Vec::new();
                let mut extras = Vec::new();
                if tree.roots.contains_key(&key) {
                    if side(&key) == tree.def.own {
                        picks.extend(mp.first().map(|p| p.mv.clone()));
                        picks.extend(game.iter().cloned());
                        let mut seen = BTreeSet::new();
                        picks.retain(|m| seen.insert(m.clone()));
                        if picks.len() == 1 && mp.len() > 1 {
                            picks.push(mp[1].mv.clone());
                        }
                        picks.extend(
                            tree.def
                                .extra
                                .iter()
                                .filter(|m| mp.iter().any(|p| &p.mv == *m))
                                .cloned(),
                        );
                    } else {
                        picks.extend(mp.iter().take(tree.def.opp_n).map(|p| p.mv.clone()));
                        picks.extend(
                            tree.def.extra.iter().filter(|m| child(&key, m).is_ok()).cloned(),
                        );
                        picks.extend(game);
                    }
                } else if mp.first().is_some_and(|p| p.cp.abs() < tree.def.stop) {
                    let n = if side(&key) == tree.def.own {
                        1
                    } else {
                        tree.def.opp_n
                    };
                    picks.extend(mp.iter().take(n).map(|p| p.mv.clone()));
                    extras.extend(game);
                }
                extras.extend(tree.force.get(&key).into_iter().flatten().cloned());
                tree.rule.entry(key.clone()).or_default().extend(picks.iter().cloned());
                for mv in picks.into_iter().chain(extras) {
                    tree.edge.entry(key.clone()).or_default().insert(mv.clone());
                    let c = child(&key, &mv).unwrap();
                    let ply = tree.ply[&key] + 1;
                    tree.ply.entry(c.clone()).and_modify(|p| *p = (*p).min(ply)).or_insert(ply);
                    if seen.insert(c.clone()) {
                        next.insert(c);
                    }
                }
            }
            layer = next;
        }
        if round == tree.def.rounds {
            break;
        }
        let values = reference_negamax(tree, &reference_reach(tree, &tree.edge));
        let mut added = false;
        for (key, un) in reference_unresolved(tree, &values) {
            if tree.level[&key] < tree.def.depth {
                tree.force.entry(key).or_default().extend(un.into_iter().map(|(_, m)| m));
                added = true;
            }
        }
        if !added {
            break;
        }
        tree.round += 1;
    }
}

#[test]
fn extension_transposition_rediscovered_in_normal_interval_widens_and_relaxes_children() {
    let settings = settings();
    let mut cache = corpus(&settings);
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.depth = 3;
    def.extend = 3;
    def.own = "w".into();
    def.opp_n = 3;
    let mut tree = Tree::load(def, Some(&settings)).unwrap();
    let short = child(ROOT, "5i4i").unwrap();
    let merged = child(&short, "5a4a").unwrap();
    let delayed = cache.remove(&short).unwrap();
    assert!(!tree.advance(&cache).unwrap().is_empty());
    assert_eq!(tree.level[&merged], 4);
    assert_eq!(tree.edge[&merged], BTreeSet::from(["4i5i".into()]));
    let descendant = child(&merged, "4i5i").unwrap();
    assert_eq!(tree.level[&descendant], 5);
    cache.insert(short, delayed);
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert_eq!(tree.level[&merged], 2);
    assert!(tree.edge[&merged].contains("4i3i"));
    assert!(tree.edge[&merged].contains("4i4h"));
    assert_eq!(tree.level[&descendant], 3);
}

#[test]
fn asynchronous_closure_matches_bfs_across_rounds_and_completion_orders() {
    let settings = settings();
    let cache = corpus(&settings);
    let references: Vec<_> = (0..=3)
        .map(|rounds| {
            let dir = tempfile::tempdir().unwrap();
            let mut tree = Tree::load(definition(dir.path(), rounds), Some(&settings)).unwrap();
            bfs(&mut tree, &cache);
            tree.edge.retain(|_, v| !v.is_empty());
            tree.rule.retain(|_, v| !v.is_empty());
            (dir, tree)
        })
        .collect();
    for permutation in 0..200 {
        let dir = tempfile::tempdir().unwrap();
        let mut tree = Tree::load(definition(dir.path(), 0), Some(&settings)).unwrap();
        let mut arrived = BTreeMap::new();
        let mut random = 0x13b8_f712_u64 + permutation;
        let mut saw_deep_transposition = false;
        for (rounds, (reference_dir, reference)) in references.iter().enumerate() {
            assert!(reference_dir.path().exists());
            tree.def.rounds = rounds;
            tree.finished = false;
            for step in 0..1000 {
                let mut missing = tree.advance(&arrived).unwrap();
                let c = child(&child(ROOT, "5i4i").unwrap(), "5a4a").unwrap();
                saw_deep_transposition |= tree.level.get(&c) == Some(&4);
                if tree.finished {
                    break;
                }
                missing.sort_by_key(|(k, d)| (*d, k.clone()));
                let index = if permutation == 1 {
                    // 浅い枝を遅らせ、長い経路の子孫を先に展開する。
                    let delayed = child(ROOT, "5i4i").unwrap();
                    missing
                        .iter()
                        .rposition(|(key, _)| key != &delayed)
                        .unwrap_or(missing.len() - 1)
                } else if permutation == 0 {
                    0
                } else {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    random as usize % missing.len()
                };
                let (key, depth) = missing.remove(index);
                assert!(depth <= tree.def.depth);
                arrived.insert(
                    key.clone(),
                    cache
                        .get(&key)
                        .unwrap_or_else(|| panic!("missing fixture {step}: {key}"))
                        .clone(),
                );
            }
            assert!(tree.finished);
            tree.edge.retain(|_, v| !v.is_empty());
            tree.rule.retain(|_, v| !v.is_empty());
            assert_eq!(tree.nodes, reference.nodes, "NODE round={rounds}");
            assert_eq!(tree.level, reference.level, "LEVEL round={rounds}");
            assert_eq!(tree.edge, reference.edge, "EDGE round={rounds}");
            assert_eq!(tree.rule, reference.rule, "RULE round={rounds}");
            assert_eq!(tree.force, reference.force, "FORCE round={rounds}");
            let values = tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap();
            assert_eq!(values, reference_values(reference), "values round={rounds}");
            assert_eq!(tree.unresolved(&values), reference_unresolved(reference, &values));
            let rule_nodes = reference_reach(reference, &reference.rule);
            assert_eq!(
                tree.negamax(&rule_nodes).unwrap(),
                reference_negamax(reference, &rule_nodes)
            );
            let clean_dir = tempfile::tempdir().unwrap();
            let mut clean =
                Tree::load(definition(clean_dir.path(), rounds), Some(&settings)).unwrap();
            clean.advance(&tree.nodes).unwrap();
            let full_dir = tempfile::tempdir().unwrap();
            let mut full =
                Tree::load(definition(full_dir.path(), rounds), Some(&settings)).unwrap();
            full.advance(&cache).unwrap();
            assert!(cache.len() > tree.nodes.len());
            for other in [&clean, &full] {
                assert_eq!(other.nodes, tree.nodes);
                assert_eq!(other.level, tree.level);
                assert_eq!(other.force, tree.force);
                assert_eq!(other.negamax(&other.nodes.keys().cloned().collect()).unwrap(), values);
            }
        }
        if permutation == 1 {
            assert!(saw_deep_transposition);
        }
    }
}

#[test]
fn parser_preserves_slots_bounds_mates_and_last_line() {
    let mut c = super::service::Collector::default();
    for line in [
        "info depth 3 nodes 5 multipv 1 score cp 30 pv 5i4i",
        "info depth 4 nodes 9 multipv 2 score cp 40 pv 5i4i",
        "info depth 5 nodes 10 multipv 1 score cp 99 upperbound pv 5i6i",
        "info depth 6 nodes 11 multipv 3 score mate -7 pv 5i6i",
        "info depth 7 nodes 12 multipv 1 score mate 5 pv 5i4i",
    ] {
        c.info(line).unwrap();
    }
    let (mp, nodes) = c.finish();
    assert_eq!(mp.iter().map(|p| p.cp).collect::<Vec<_>>(), [29995, 40, -29993]);
    assert_eq!(mp[0].mv, mp[1].mv);
    assert_eq!(nodes, Some(12));
}

#[test]
fn roots_ignore_stop_extra_rules_and_depth_game_union() {
    let s = settings();
    let cache = corpus(&s);
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.stop = 0;
    def.extra = vec!["5i6h".into()];
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&cache).unwrap();
    assert!(tree.rule[ROOT].contains("5i5h"));
    assert!(tree.rule[ROOT].contains("5i4i"));
    assert!(!tree.rule[ROOT].contains("5i6h"));
    assert!(tree.game[ROOT].contains("5i6i"));
    let dir2 = tempfile::tempdir().unwrap();
    let mut def = definition(dir2.path(), 0);
    def.own = "w".into();
    def.extra = vec!["5i6h".into()];
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&cache).unwrap();
    assert!(tree.rule[ROOT].contains("5i6h"));
}

#[test]
fn replay_missing_reading_and_not_ready_remove_registration_material() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let def = definition(dir.path(), 0);
    let mut tree = Tree::load(def.clone(), Some(&s)).unwrap();
    std::fs::create_dir_all(&def.out).unwrap();
    std::fs::write(def.out.join("own_nodes.tsv"), "stale").unwrap();
    // 木を作るだけでは出力に触れず、書き出しで登録材料を消す。
    let tree2 = Tree::load(def, Some(&s)).unwrap();
    assert!(tree2.def.out.join("own_nodes.tsv").exists());
    let cache = corpus(&s);
    tree.advance(&cache).unwrap();
    assert!(tree.finished);
    assert!(
        !tree
            .unresolved(&tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap())
            .is_empty()
    );
    assert!(!tree.write_outputs().unwrap());
    assert!(!tree.def.out.join("own_nodes.tsv").exists());
    let journal_path = dir.path().join("j");
    let mut j = Journal::open(&journal_path, &s.fingerprint).unwrap();
    j.append(cache[ROOT].clone(), &s, "fixture".into()).unwrap();
    drop(j);
    let toml = dir.path().join("tree.toml");
    std::fs::write(
        &toml,
        "paths='paths.tsv'\nout='out'\ndepth=5\nopp_n=1\nstop=300\nown='b'\nrounds=0\n",
    )
    .unwrap();
    let err = run(TreeArgs {
        command: TreeCommand::Replay(ReplayArgs {
            journal: journal_path,
            tree: toml,
            fingerprint: None,
        }),
    })
    .unwrap_err();
    assert!(err.to_string().contains("読みが足りない"));
}

#[test]
fn stop_suppresses_game_but_force_is_added_afterwards_without_rule() {
    let s = settings();
    let cache = corpus(&s);
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.stop = 0;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    let key = child(ROOT, "5i5h").unwrap();
    tree.force.insert(key.clone(), BTreeSet::from(["5a4a".into()]));
    tree.advance(&cache).unwrap();
    assert_eq!(tree.edge[&key], BTreeSet::from(["5a4a".into()]));
    assert!(tree.rule[&key].is_empty());
    assert!(tree.game[&key].contains("5a5b"));
}

#[test]
fn cycle_values_start_from_empty_ancestry_for_each_position() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.draw = 17;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    let mut key = ROOT.to_owned();
    for mv in ["5i4i", "5a4a", "4i5i", "4a5a"] {
        tree.nodes.insert(key.clone(), reading(&key, &[(mv, 0)], &s));
        tree.edge.insert(key.clone(), BTreeSet::from([mv.into()]));
        key = child(&key, mv).unwrap();
    }
    assert_eq!(key, ROOT);
    let values = tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap();
    for (key, edges) in &tree.edge {
        assert_eq!(values[key][edges.first().unwrap()], -17);
    }
    assert_eq!(values, reference_values(&tree));
}

#[test]
fn transpositions_into_a_cycle_match_the_reference_and_finish_past_the_exact_budget() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.draw = 17;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    // 根から 2 通りの手順で同じ局面 (玉 3i・相手玉 4a) に合流し、そこから 4 手の循環に入る。
    let put = |tree: &mut Tree, key: &str, moves: &[&str]| {
        let lines: Vec<_> = moves.iter().map(|m| (*m, 0)).collect();
        tree.nodes.insert(key.to_owned(), reading(key, &lines, &s));
        tree.edge
            .insert(key.to_owned(), moves.iter().map(|m| (*m).to_owned()).collect());
        moves.iter().map(|m| child(key, m).unwrap()).collect::<Vec<_>>()
    };
    let [a1, a2]: [String; 2] = put(&mut tree, ROOT, &["5i4i", "5i4h"]).try_into().unwrap();
    let [b1]: [String; 1] = put(&mut tree, &a1, &["5a4a"]).try_into().unwrap();
    let [b2]: [String; 1] = put(&mut tree, &a2, &["5a4a"]).try_into().unwrap();
    let [c]: [String; 1] = put(&mut tree, &b1, &["4i3i"]).try_into().unwrap();
    assert_eq!(put(&mut tree, &b2, &["4h3i"]), std::slice::from_ref(&c));
    let [d]: [String; 1] = put(&mut tree, &c, &["4a5a"]).try_into().unwrap();
    let [e]: [String; 1] = put(&mut tree, &d, &["3i4i"]).try_into().unwrap();
    assert_eq!(put(&mut tree, &e, &["5a4a"]), std::slice::from_ref(&b1));
    let nodes: BTreeSet<String> = tree.nodes.keys().cloned().collect();
    assert_eq!(tree.negamax(&nodes).unwrap(), reference_values(&tree));
    let approximate = tree.negamax_within(&nodes, 0).unwrap();
    assert_eq!(approximate.keys().collect::<Vec<_>>(), nodes.iter().collect::<Vec<_>>());
}

#[test]
fn cycle_values_use_the_draw_of_the_side_that_closes_the_cycle() {
    let s = settings();
    // 4 手の循環は相手が閉じるので、各局面の値は閉じた側の値の符号を返したもの。
    // (draw_black, draw_white) → (先手番の局面の値, 後手番の局面の値)。省いた側は draw (17)。
    for (black, white, expected) in [
        (Some(-70), Some(70), (-70, 70)),
        (Some(-70), None, (-17, 70)),
        (None, Some(30), (-30, -17)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut def = definition(dir.path(), 0);
        def.draw = 17;
        def.draw_black = black;
        def.draw_white = white;
        let mut tree = Tree::load(def, Some(&s)).unwrap();
        let mut key = ROOT.to_owned();
        for mv in ["5i4i", "5a4a", "4i5i", "4a5a"] {
            tree.nodes.insert(key.clone(), reading(&key, &[(mv, 0)], &s));
            tree.edge.insert(key.clone(), BTreeSet::from([mv.into()]));
            key = child(&key, mv).unwrap();
        }
        let values = tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap();
        for (key, edges) in &tree.edge {
            let want = if key.split(' ').nth(1) == Some("b") {
                expected.0
            } else {
                expected.1
            };
            assert_eq!(values[key][edges.first().unwrap()], want, "{black:?} {white:?} {key}");
        }
        assert_eq!(values, reference_values(&tree));
    }
}

#[test]
fn declaration_win_leaf_value_comes_from_its_win_line() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut tree = Tree::load(definition(dir.path(), 0), Some(&s)).unwrap();
    let win = child(ROOT, "5i4i").unwrap();
    tree.nodes.insert(ROOT.into(), reading(ROOT, &[("5i4i", 0)], &s));
    tree.edge.insert(ROOT.into(), BTreeSet::from(["5i4i".into()]));
    let mut r = reading(&win, &[], &s);
    r.bestmove = "win".into();
    r.multipv = vec![Pv {
        mv: "win".into(),
        cp: 30000,
        depth: 1,
    }];
    tree.nodes.insert(win.clone(), r.clone());
    let values = tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap();
    assert_eq!(values[ROOT]["5i4i"], -30000);
    assert!(values[&win].is_empty());
    r.multipv.clear();
    tree.nodes.insert(win, r);
    let values = tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap();
    assert_eq!(values[ROOT]["5i4i"], 0);
}

#[test]
fn snapshot_main_stops_at_a_declaration_with_its_value() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut tree = Tree::load(definition(dir.path(), 0), Some(&s)).unwrap();
    let win = child(ROOT, "5i4i").unwrap();
    // 宣言されても他の手はさらに悪く、先手の main は宣言の局面へ進む。
    tree.nodes.insert(
        ROOT.into(),
        reading(ROOT, &[("5i4i", 0), ("5i5h", -31000), ("5i6h", -31000)], &s),
    );
    tree.edge.insert(ROOT.into(), BTreeSet::from(["5i4i".into()]));
    let mut r = reading(&win, &[], &s);
    r.bestmove = "win".into();
    r.multipv = vec![Pv {
        mv: "win".into(),
        cp: 30000,
        depth: 1,
    }];
    tree.level.insert(win.clone(), 1);
    tree.ply.insert(win.clone(), 2);
    // 宣言できる局面から盤上の手を伸ばしていても、main は宣言で終える。
    tree.edge.insert(win.clone(), BTreeSet::from(["5a4a".into()]));
    tree.nodes.insert(win, r);
    let mains = tree.write_snapshot(&dir.path().join("snap"), &BTreeSet::new()).unwrap();
    let main = mains.iter().find(|m| m.root == ROOT).unwrap();
    assert_eq!(main.moves.len(), 1);
    // 宣言するのは後手なので、先手が + の向きでは -30000。
    assert_eq!((main.moves[0].value, main.moves[0].direct), (Some(-30000), Some(-30000)));
    assert_eq!(main.end, super::output::MainEnd::Declaration);
}

#[test]
fn snapshot_main_closes_a_cycle_with_the_draw_value() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.draw = 17;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    let mut key = ROOT.to_owned();
    for (ply, mv) in ["5i4i", "5a4a", "4i5i", "4a5a"].into_iter().enumerate() {
        tree.nodes.insert(key.clone(), reading(&key, &[(mv, 0)], &s));
        tree.edge.insert(key.clone(), BTreeSet::from([mv.into()]));
        tree.level.entry(key.clone()).or_insert(ply);
        tree.ply.entry(key.clone()).or_insert(ply as u32 + 1);
        key = child(&key, mv).unwrap();
    }
    let mains = tree.write_snapshot(&dir.path().join("snap"), &BTreeSet::new()).unwrap();
    let main = mains.iter().find(|m| m.root == ROOT).unwrap();
    let moves: Vec<_> = main.moves.iter().map(|m| (m.mv.as_str(), m.value)).collect();
    assert_eq!(
        moves,
        [
            ("5i4i", Some(-17)),
            ("5a4a", Some(-17)),
            ("4i5i", Some(-17)),
            ("4a5a", Some(-17))
        ]
    );
    assert_eq!(main.end, super::output::MainEnd::Cycle);
}

fn reference_values(tree: &Tree) -> super::model::Values {
    reference_negamax(tree, &tree.nodes.keys().cloned().collect())
}

fn reference_negamax(tree: &Tree, nodes: &BTreeSet<String>) -> super::model::Values {
    fn evaluate(
        tree: &Tree,
        nodes: &BTreeSet<String>,
        key: &str,
        path: Vec<String>,
    ) -> BTreeMap<String, i32> {
        let mut rows: BTreeMap<_, _> =
            tree.nodes[key].multipv.iter().map(|p| (p.mv.clone(), p.cp)).collect();
        let moves: BTreeSet<_> = rows
            .keys()
            .cloned()
            .chain(tree.edge.get(key).into_iter().flatten().cloned())
            .collect();
        for mv in moves {
            let c = child(key, &mv).unwrap();
            if !nodes.contains(&c) {
                continue;
            }
            let value = if c == key || path.contains(&c) {
                let own = if key.split(' ').nth(1) == Some("b") {
                    tree.def.draw_black
                } else {
                    tree.def.draw_white
                };
                own.unwrap_or(tree.def.draw)
            } else {
                let mut ancestors = path.clone();
                ancestors.push(key.into());
                -evaluate(tree, nodes, &c, ancestors).values().max().copied().unwrap_or(0)
            };
            rows.insert(mv, value);
        }
        rows
    }
    nodes
        .iter()
        .map(|key| (key.clone(), evaluate(tree, nodes, key, Vec::new())))
        .collect()
}

fn reference_reach(tree: &Tree, edges: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut pending: Vec<_> = tree.roots.keys().cloned().collect();
    while let Some(key) = pending.pop() {
        if tree.nodes.contains_key(&key) && reached.insert(key.clone()) {
            pending.extend(edges.get(&key).into_iter().flatten().map(|m| child(&key, m).unwrap()));
        }
    }
    reached
}

fn reference_unresolved(tree: &Tree, values: &super::model::Values) -> super::model::Pending {
    let mut result = BTreeMap::new();
    for (key, rows) in values {
        let edges = tree.edge.get(key).cloned().unwrap_or_default();
        if key.split_whitespace().nth(1) != Some(tree.def.own.as_str()) || edges.is_empty() {
            continue;
        }
        let best = edges.iter().map(|m| rows.get(m).copied().unwrap_or(-99999)).max().unwrap();
        let un: Vec<_> = tree.nodes[key]
            .multipv
            .iter()
            .filter(|p| !edges.contains(&p.mv) && p.cp > best)
            .map(|p| (p.cp, p.mv.clone()))
            .collect();
        if !un.is_empty() {
            result.insert(key.clone(), un);
        }
    }
    result
}

#[test]
fn explicit_model_is_required_and_invalid_paths_leave_outputs_untouched() {
    assert!(
        Settings::new(&ReadingArgs {
            engine: std::env::current_exe().unwrap(),
            engine_options: vec![],
            nodes: 100,
            multipv: 3,
            hash: 16,
            threads: 1,
        })
        .is_err()
    );
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    std::fs::create_dir(&def.out).unwrap();
    std::fs::write(def.out.join("own_nodes.tsv"), "stale").unwrap();
    def.paths_sha256 = Some("wrong".into());
    assert!(Tree::load(def.clone(), Some(&s)).is_err());
    def.paths_sha256 = None;
    def.paths = dir.path().join("absent");
    assert!(Tree::load(def.clone(), Some(&s)).is_err());
    assert_eq!(std::fs::read_to_string(def.out.join("own_nodes.tsv")).unwrap(), "stale");
}

#[test]
fn model_and_implicit_parameters_are_content_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("engine");
    let model = dir.path().join("model");
    std::fs::write(&engine, "engine").unwrap();
    std::fs::write(&model, "model").unwrap();
    let args = ReadingArgs {
        engine,
        engine_options: vec![format!("EvalFile={}", model.display())],
        nodes: 100,
        multipv: 3,
        hash: 16,
        threads: 1,
    };
    let first = Settings::new(&args).unwrap();
    let params = dir.path().join("spsa.params");
    std::fs::write(&params, "first").unwrap();
    let second = Settings::new(&args).unwrap();
    assert_ne!(first.fingerprint, second.fingerprint);
    std::fs::write(&params, "second").unwrap();
    assert_ne!(second.fingerprint, Settings::new(&args).unwrap().fingerprint);
    std::fs::remove_file(params).unwrap();
    assert_eq!(first.fingerprint, Settings::new(&args).unwrap().fingerprint);
    let engine_options = dir.path().join("engine_options.txt");
    std::fs::write(&engine_options, "USI_Hash 16").unwrap();
    assert!(Settings::new(&args).is_err());
    std::fs::remove_file(engine_options).unwrap();
    assert_eq!(first.fingerprint, Settings::new(&args).unwrap().fingerprint);
    std::fs::write(model, "different model").unwrap();
    assert_ne!(first.fingerprint, Settings::new(&args).unwrap().fingerprint);
}

#[test]
fn empty_game_adds_second_candidate_and_status_failure_does_not_block_outputs() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    std::fs::write(&def.paths, format!("{ROOT}\t20\t\tfirst\n{ROOT}\t10\t\tsecond\n")).unwrap();
    def.depth = 0;
    def.stop = 0;
    def.extra.clear();
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    let cache = BTreeMap::from([(
        ROOT.into(),
        reading(ROOT, &[("5i4i", 500), ("5i6i", 400), ("5i5h", 300)], &s),
    )]);
    tree.advance(&cache).unwrap();
    assert!(tree.finished);
    assert_eq!(tree.candidates[ROOT], vec!["5i4i", "5i6i"]);
    assert_eq!(tree.ply[ROOT], 20);
    std::fs::create_dir_all(tree.def.out.join("STATUS")).unwrap();
    assert!(tree.write_outputs().unwrap());
    assert!(tree.def.out.join("own_nodes.tsv").exists());
}

#[test]
fn short_multipv_and_terminal_readings_are_leaves() {
    let s = settings();
    for (key, count) in [
        ("k8/9/R8/9/9/9/9/9/8K w -", 2),
        ("k8/9/RP7/9/9/9/9/9/8K w -", 1),
        ("k8/1G7/RP7/9/9/9/9/9/8K w -", 0),
    ] {
        let moves = legal(key);
        assert_eq!(moves.len(), count);
        let mut r = reading(ROOT, &[("5i4i", 0)], &s);
        r.key = key.into();
        r.multipv = moves
            .iter()
            .map(|mv| Pv {
                mv: mv.clone(),
                cp: 500,
                depth: 8,
            })
            .collect();
        r.bestmove = moves.first().cloned().unwrap_or("resign".into());
        r.validate(&s).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut def = definition(dir.path(), 0);
        std::fs::write(&def.paths, format!("{key}\t1\t\tterminal\n")).unwrap();
        def.depth = 0;
        def.own = "w".into();
        def.extra.clear();
        let mut tree = Tree::load(def, Some(&s)).unwrap();
        let mut cache = BTreeMap::from([(key.into(), r.clone())]);
        if count == 1 {
            let next = child(key, &moves[0]).unwrap();
            assert_eq!(tree.advance(&cache).unwrap(), [(next.clone(), 1)]);
            cache.insert(next.clone(), reading(&next, &[(&legal(&next)[0], 500)], &s));
        }
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.finished);
        assert!(tree.write_outputs().unwrap());
        if count == 0 {
            assert!(tree.negamax(&tree.nodes.keys().cloned().collect()).unwrap()[key].is_empty());
            r.bestmove = "win".into();
            r.validate(&s).unwrap();
        }
    }
}

#[test]
fn replay_locks_before_touching_candidates_or_status_and_not_ready_returns_error() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let def = definition(dir.path(), 0);
    std::fs::create_dir(&def.out).unwrap();
    let toml = dir.path().join("tree.toml");
    std::fs::write(
        &toml,
        "paths='paths.tsv'\nout='out'\ndepth=5\nopp_n=1\nstop=300\nown='b'\nrounds=0\n",
    )
    .unwrap();
    let journal_path = dir.path().join("journal");
    let mut journal = Journal::open(&journal_path, &s.fingerprint).unwrap();
    for r in corpus(&s).into_values() {
        journal.append(r, &s, "fixture".into()).unwrap();
    }
    let replay = || {
        run(TreeArgs {
            command: TreeCommand::Replay(ReplayArgs {
                journal: journal_path.clone(),
                tree: toml.clone(),
                fingerprint: None,
            }),
        })
    };
    std::fs::write(def.out.join("own_nodes.tsv"), "protected").unwrap();
    std::fs::write(def.out.join("STATUS"), "RUNNING\n").unwrap();
    assert!(replay().is_err());
    assert_eq!(std::fs::read_to_string(def.out.join("own_nodes.tsv")).unwrap(), "protected");
    drop(journal);
    let lock = super::journal::LockedFile::open(&def.out.join("tree.lock")).unwrap();
    assert!(replay().is_err());
    assert_eq!(std::fs::read_to_string(def.out.join("STATUS")).unwrap(), "RUNNING\n");
    assert_eq!(std::fs::read_to_string(def.out.join("own_nodes.tsv")).unwrap(), "protected");
    drop(lock);
    assert!(replay().unwrap_err().to_string().contains("登録禁止"));
    assert_eq!(std::fs::read_to_string(def.out.join("STATUS")).unwrap(), "NOT_READY\n");
    assert!(!def.out.join("own_nodes.tsv").exists());
}

#[test]
fn min_failure_is_reported_and_done_follows_all_artifacts() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.depth = 0;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&corpus(&s)).unwrap();
    std::fs::create_dir_all(tree.def.out.join("tree_bp_min.db")).unwrap();
    assert!(tree.write_outputs().unwrap());
    let report = std::fs::read_to_string(tree.def.out.join("report.txt")).unwrap();
    assert!(report.contains("book_backprop (min、参考) が失敗した:"));
    assert!(report.starts_with(&format!("根 {ROOT} 候補 ['5i5h', '5i4i', '5i6i'] 比べる手")));
    assert!(tree.def.out.join("own_nodes.tsv").exists());
    assert_eq!(std::fs::read_to_string(tree.def.out.join("STATUS")).unwrap(), "DONE\n");
}

#[test]
fn opponent_root_expands_opp_n_replies() {
    // 相手の手番の根では MultiPV の上位 opp_n 手を伸ばし、自分の手番の根では 1 位と手順の手だけを伸ばす。
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.depth = 1;
    def.opp_n = 3;
    def.extra = Vec::new();
    def.own = "w".into();
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&corpus(&s)).unwrap();
    assert!(tree.candidates[ROOT].contains(&"5i6i".to_owned()));
    let mut def = definition(dir.path(), 0);
    def.depth = 1;
    def.opp_n = 3;
    def.extra = Vec::new();
    def.out = dir.path().join("out-own");
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&corpus(&s)).unwrap();
    assert!(!tree.candidates[ROOT].contains(&"5i6i".to_owned()));
}

#[test]
fn report_includes_opponent_candidates_and_unexpanded_warning() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.depth = 0;
    def.own = "w".into();
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&corpus(&s)).unwrap();
    tree.write_outputs().unwrap();
    assert!(
        std::fs::read_to_string(tree.def.out.join("report.txt"))
            .unwrap()
            .starts_with(&format!("根 (相手の手番) {ROOT} 伸ばす手"))
    );
    tree.def.own = "b".into();
    tree.candidates.insert(ROOT.into(), vec!["5i6i".into()]);
    tree.write_outputs().unwrap();
    assert!(std::fs::read_to_string(tree.def.out.join("report.txt")).unwrap()
        .contains("警告: 伸ばしていない手の読みの値が、候補の伝播後の 1 位を上回る (その手も伸ばしてから決める): ['5i5h', '5i4i']"));
}

#[test]
fn normalized_output_paths_reject_protected_files_and_overlapping_trees() {
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    let journal = dir.path().join("journal");
    let state = dir.path().join("state");
    let reject = |d: &Definition, j: &Path| super::paths::reject_collisions(j, Some(&state), &[d]);
    for name in ["d0.jsonl", "own_nodes.tsv", "tree.lock", "unused/sub/file"] {
        assert!(reject(&def, &def.out.join(name)).is_err());
    }
    for out in [&state, &state.join("child"), dir.path()] {
        def.out = out.to_owned();
        assert!(reject(&def, &journal).is_err());
    }
    def.out = dir.path().join("out");
    for name in ["paths.tsv", "lock", "inbox/paths.tsv"] {
        def.paths = state.join(name);
        assert!(reject(&def, &journal).is_err());
    }
    def.paths = def.out.join("new/../paths.tsv");
    assert!(reject(&def, &journal).is_err());
    def.paths = dir.path().join("paths.tsv");
    assert!(reject(&def, &def.paths).is_err());
    let mut other = def.clone();
    for out in [
        def.out.clone(),
        def.out.join("child"),
        dir.path().to_owned(),
    ] {
        other.out = out;
        assert!(super::paths::reject_collisions(&journal, None, &[&def, &other]).is_err());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path(), dir.path().join("alias")).unwrap();
        other.out = dir.path().join("alias/out/new/..");
        assert!(super::paths::reject_collisions(&journal, None, &[&def, &other]).is_err());
        std::fs::create_dir(&def.out).unwrap();
        std::fs::write(&journal, "protected").unwrap();
        std::os::unix::fs::symlink(&journal, def.out.join("d0.jsonl")).unwrap();
        assert!(super::paths::reject_collisions(&journal, None, &[&def]).is_err());
        std::fs::remove_file(def.out.join("d0.jsonl")).unwrap();
        std::os::unix::fs::symlink(&journal, def.out.join("STATUS")).unwrap();
        assert!(super::paths::reject_collisions(&journal, None, &[&def]).is_err());
        std::fs::remove_file(def.out.join("STATUS")).unwrap();
    }
    other.out = dir.path().join("other");
    other.paths = def.out.join("d0.jsonl");
    assert!(super::paths::reject_collisions(&journal, None, &[&def, &other]).is_err());
    other.paths = def.paths.clone();
    super::paths::reject_collisions(&journal, Some(&state), &[&def, &other]).unwrap();
}

#[test]
fn replay_rejects_journal_and_paths_collisions_before_changing_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let def = definition(dir.path(), 0);
    std::fs::create_dir(&def.out).unwrap();
    std::fs::write(def.out.join("own_nodes.tsv"), "protected").unwrap();
    let toml = dir.path().join("tree.toml");
    std::fs::write(
        &toml,
        "paths='paths.tsv'\nout='out'\ndepth=0\nopp_n=1\nstop=300\nown='b'\nrounds=0\n",
    )
    .unwrap();
    for journal in [
        def.out.join("d0.jsonl"),
        def.out.join("tree.lock"),
        def.paths.clone(),
    ] {
        std::fs::write(&journal, "protected").unwrap();
        let error = run(TreeArgs {
            command: TreeCommand::Replay(ReplayArgs {
                journal: journal.clone(),
                tree: toml.clone(),
                fingerprint: None,
            }),
        })
        .unwrap_err();
        assert!(error.to_string().contains("衝突"));
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), "protected");
        assert_eq!(std::fs::read_to_string(def.out.join("own_nodes.tsv")).unwrap(), "protected");
    }
}

pub(super) fn serve_args(
    state: &Path,
    journal: &Path,
    out_root: &Path,
    engine: &Path,
) -> ServeArgs {
    ServeArgs {
        skip_gap: None,
        skip_nodes: 1_000_000,
        accept_fingerprint: Vec::new(),
        state: state.to_owned(),
        journal: Some(journal.to_owned()),
        imported_journal: None,
        reading: ReadingArgs {
            engine: engine.to_owned(),
            engine_options: vec![format!("EvalFile={}", engine.display())],
            nodes: 100,
            multipv: 3,
            hash: 16,
            threads: 1,
        },
        workers: 0,
        stall_secs: 1,
        prefetch: false,
        prefetch_workers: None,
        prefetch_preempt_below: 0.25,
        prefetch_work: super::model::PREFETCH_WORK,
        speculate_at: None,
        speculate_priority: None,
        max_restarts: 0,
        out_root: out_root.to_owned(),
        opp_n: 2,
        stop: 300,
        rounds: 3,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        draw: 0,
        trace_dir: None,
        pending_secs: None,
    }
}

#[test]
fn serve_startup_rejects_old_checkpoints_and_out_root_collisions_before_changing_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let def = definition(dir.path(), 0);
    let out_root = dir.path().join("trees");
    let journal = dir.path().join("journal.jsonl");
    std::fs::write(&journal, "protected").unwrap();
    for inside in [state.clone(), state.join("trees")] {
        let error = service::serve(serve_args(&state, &journal, &inside, &def.paths)).unwrap_err();
        assert!(error.to_string().contains("衝突"), "{error:#}");
    }
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), "protected");
    assert!(!state.join("targets.status.json").exists());
    let journal = dir.path().join("fresh.jsonl");
    std::fs::write(state.join("accepted.json"), "[]").unwrap();
    let error = service::serve(serve_args(&state, &journal, &out_root, &def.paths)).unwrap_err();
    assert!(error.to_string().contains("inbox 受付の state"), "{error:#}");
    assert!(!journal.exists());
    assert!(!state.join("targets.status.json").exists());
}

#[test]
fn serve_startup_rejects_trace_dir_on_state_out_root_or_journal() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let def = definition(dir.path(), 0);
    let out_root = dir.path().join("trees");
    let journal = dir.path().join("journal.jsonl");
    for trace in [
        state.join("stop"),
        state.join("restart"),
        state.join("trace"),
        state.clone(),
        out_root.join("trace"),
        journal.clone(),
    ] {
        let mut args = serve_args(&state, &journal, &out_root, &def.paths);
        args.trace_dir = Some(trace.clone());
        let error = service::serve(args).unwrap_err();
        assert!(error.to_string().contains("trace-dir と保護パスが衝突"), "{trace:?}: {error:#}");
        assert!(!state.join("stop").exists());
        assert!(!state.join("trace").exists());
        assert!(!out_root.exists());
        assert!(!journal.exists());
        assert!(!state.join("targets.status.json").exists());
    }
}

#[cfg(unix)]
#[test]
fn serve_startup_rejects_symlinked_trace_dir() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let def = definition(dir.path(), 0);
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let trace = dir.path().join("trace");
    std::os::unix::fs::symlink(&real, &trace).unwrap();
    let journal = dir.path().join("journal.jsonl");
    let mut args = serve_args(&state, &journal, &dir.path().join("trees"), &def.paths);
    args.trace_dir = Some(trace);
    let error = service::serve(args).unwrap_err();
    assert!(error.to_string().contains("シンボリックリンク"), "{error:#}");
    assert!(std::fs::read_dir(&real).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn managed_paths_reject_live_and_dangling_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let def = definition(dir.path(), 0);
    let journal = dir.path().join("journal");
    let state = dir.path().join("state");
    std::fs::create_dir_all(state.join("restart")).unwrap();
    std::fs::create_dir(&def.out).unwrap();
    for exists in [false, true] {
        let target = dir.path().join("target");
        if exists {
            std::fs::write(&target, "preserve").unwrap();
        }
        for path in [
            journal.clone(),
            state.join("lock"),
            state.join("accepted.json"),
            def.out.join("d0.jsonl"),
            def.out.join("STATUS"),
        ] {
            symlink(&target, &path).unwrap();
            let error =
                super::paths::reject_collisions(&journal, Some(&state), &[&def]).unwrap_err();
            assert!(error.to_string().contains("シンボリックリンク"), "{error:#}");
            std::fs::remove_file(path).unwrap();
        }
        for path in [&def.out, &state.join("restart"), &state] {
            std::fs::remove_dir_all(path).unwrap();
            symlink(&target, path).unwrap();
            assert!(super::paths::reject_collisions(&journal, Some(&state), &[&def]).is_err());
            std::fs::remove_file(path).unwrap();
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(state.join("restart")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn definitions_reject_symlinks_and_protect_real_path_from_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let source = out.join("tree.toml");
    let link = dir.path().join("link.toml");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    assert!(Definition::load(&link).unwrap_err().to_string().contains("シンボリックリンク"));
    std::fs::write(
        &source,
        "paths='../paths.tsv'\nout='.'\ndepth=0\nopp_n=1\nstop=300\nown='b'\nrounds=0\n",
    )
    .unwrap();
    assert!(Definition::load(&link).is_err());
    let def = Definition::load(&source).unwrap();
    let journal = dir.path().join("journal");
    assert!(super::paths::reject_collisions(&journal, None, &[&def]).is_err());
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&out, &alias).unwrap();
    let def = Definition::load(&alias.join("tree.toml")).unwrap();
    assert!(super::paths::reject_collisions(&journal, None, &[&def]).is_err());
    let mut without_source = def.clone();
    without_source.source = None;
    super::paths::reject_collisions(&journal, None, &[&without_source]).unwrap();
}

#[test]
fn single_pv_win_is_a_leaf_and_mixed_win_rows_are_rejected() {
    let s = settings();
    let mut collector = super::service::Collector::default();
    collector
        .info(
            "info depth 1 seldepth 0 multipv 1 score mate 0 nodes 0 time 0 nps 0 hashfull 0 pv win",
        )
        .unwrap();
    let mut r = reading(ROOT, &[], &s);
    r.bestmove = "win".into();
    (r.multipv, r.nodes) = collector.finish();
    r.validate(&s).unwrap();
    assert!(r.lines().is_empty());
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    std::fs::write(&def.paths, format!("{ROOT}\t1\t\n")).unwrap();
    def.extra.clear();
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    tree.advance(&BTreeMap::from([(ROOT.into(), r.clone())])).unwrap();
    assert!(tree.finished);
    assert!(tree.write_outputs().unwrap());
    assert!(tree.raw_rows(ROOT).is_empty());
    r.multipv.push(Pv {
        mv: "5i4i".into(),
        cp: 0,
        depth: 1,
    });
    assert!(r.validate(&s).is_err());
    r.multipv.remove(0);
    assert!(r.validate(&s).is_err());
    let mut collector = super::service::Collector::default();
    assert!(collector.info("info depth 1 multipv 2 score mate 0 pv win").is_err());
}

#[cfg(unix)]
#[test]
fn bw_line_is_rejected_whole_when_one_side_cannot_be_built() {
    use sha2::Digest;
    let dir = tempfile::tempdir().unwrap();
    let out_root = dir.path().join("trees");
    std::fs::create_dir_all(out_root.join("x")).unwrap();
    std::os::unix::fs::symlink(dir.path(), out_root.join("x/w")).unwrap();
    let checkpoint = targets::Checkpoint::new(out_root, "fp".into());
    let defaults = targets::Defaults {
        skip: None,
        opp_n: 2,
        stop: 300,
        rounds: 3,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        draw: 0,
        multipv: 3,
        nodes: 100,
    };
    let lines = format!(
        "{}\n{}\n",
        serde_json::json!({"id":"x","root":format!("sfen {ROOT} 1"),"own":"bw","depth":2}),
        serde_json::json!({"id":"y","root":format!("sfen {ROOT} 1"),"own":"bw","depth":2})
    );
    let (next, built) = checkpoint.apply(lines.as_bytes(), &defaults, &sha2::Sha256::new(), &[]);
    assert_eq!(next.rejected.len(), 1);
    assert_eq!(next.rejected[0].id.as_deref(), Some("x"));
    assert!(next.rejected[0].reason.contains("シンボリックリンク"));
    let accepted: Vec<_> =
        next.targets.iter().map(|t| (t.id.as_str(), t.own.as_str(), t.order)).collect();
    assert_eq!(accepted, [("y", "b", 0), ("y", "w", 0)]);
    assert_eq!(built.len(), 2);
    assert_eq!(next.processed_bytes, lines.len() as u64);
}

#[test]
fn node_moves_lists_both_sides_with_propagated_values() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut tree = Tree::load(definition(dir.path(), 3), Some(&s)).unwrap();
    let cache = corpus(&s);
    while !tree.finished {
        assert!(tree.advance(&cache).unwrap().is_empty() || tree.finished);
    }
    let parent = ["5i5h", "5a5b", "5h4i"]
        .iter()
        .fold(ROOT.to_owned(), |key, mv| child(&key, mv).unwrap());
    let destination = child(&parent, "5b4a").unwrap();
    assert!(tree.edge.get_mut(&parent).unwrap().remove("5b4a"));
    assert!(tree.reach(&tree.edge).contains(&destination));
    assert!(tree.write_outputs().unwrap());
    let text = std::fs::read_to_string(tree.def.out.join("node_moves.tsv")).unwrap();
    let nodes =
        super::register::parse_node_moves(&text, 0, Some(&tree.nodes.keys().cloned().collect()))
            .unwrap();
    let values = reference_values(&tree);
    assert!(nodes.keys().any(|k| side(k) == "w"));
    assert!(nodes.keys().any(|k| side(k) == "b"));
    let mut joined = 0;
    let mut single = 0;
    for (key, node) in &nodes {
        let expected: Vec<_> = tree.rank(key, &values[key], values[key].keys().cloned());
        let got: Vec<_> = node.moves.iter().map(|m| m.mv.clone()).collect();
        assert_eq!(got, expected, "{key}");
        for m in &node.moves {
            assert_eq!(m.value, values[key][&m.mv], "{key} {}", m.mv);
            let destination = child(key, &m.mv).unwrap();
            if let Some(child_node) = nodes.get(&destination) {
                assert_eq!(m.value_kind, format!("tree:{}", child_node.remaining + 1));
                if !tree.edge.get(key).is_some_and(|edges| edges.contains(&m.mv)) {
                    joined += 1;
                }
            } else if tree.nodes.contains_key(&destination) {
                assert_eq!(m.value_kind, "unknown");
            } else {
                assert_eq!(m.value_kind, "single");
                single += 1;
            }
        }
        assert_eq!(node.remaining, tree.def.depth - tree.level[key]);
    }
    assert!(joined > 0);
    assert!(single > 0);
}

#[test]
fn registration_fingerprint_requires_uniform_reading_provenance() {
    struct Cache<'a> {
        rows: &'a BTreeMap<String, Reading>,
        fingerprint: Option<&'a str>,
    }
    impl journal::Readings for Cache<'_> {
        fn get(&self, key: &str) -> Option<&Reading> {
            self.rows.get(key)
        }
        fn get_preferred(&self, key: &str, _: Option<&str>) -> Option<&Reading> {
            self.get(key)
        }
        fn condition(&self, _: &str, _: Option<&str>) -> Option<&str> {
            self.fingerprint
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let rows = corpus(&settings);
    for mixed in [false, true] {
        let mut tree = Tree::load(definition(dir.path(), 2), Some(&settings)).unwrap();
        let partial = BTreeMap::from([(ROOT.to_owned(), rows[ROOT].clone())]);
        tree.advance(&Cache {
            rows: &partial,
            fingerprint: Some(&settings.fingerprint),
        })
        .unwrap();
        let other = "b".repeat(64);
        let cache = Cache {
            rows: &rows,
            fingerprint: Some(if mixed { &other } else { &settings.fingerprint }),
        };
        while !tree.finished {
            assert!(tree.advance(&cache).unwrap().is_empty());
        }
        tree.write_outputs().unwrap();
        let status: serde_json::Value = serde_json::from_slice(
            &std::fs::read(tree.def.out.join("registration_status.json")).unwrap(),
        )
        .unwrap();
        if mixed {
            assert!(status.get("fingerprint").is_none());
        } else {
            assert_eq!(status["fingerprint"], settings.fingerprint);
        }
        assert!(status.get("ready").is_some() && status.get("unresolved").is_some());
    }
}

#[test]
fn simulation_serial_bound_and_completion_order_preserve_tree() {
    use super::simulation::{Sample, Timing, preflight, simulate};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let def = definition(dir.path(), 3);
    let cache = corpus(&settings);
    let mut expected = Tree::load(def.clone(), Some(&settings)).unwrap();
    assert!(expected.advance(&cache).unwrap().is_empty());
    assert!(expected.finished && !expected.force.is_empty());
    let lines = std::fs::read_to_string(&def.paths)
        .unwrap()
        .lines()
        .map(|line| {
            let cols: Vec<_> = line.split('\t').collect();
            (
                cols[0].into(),
                cols[1].parse().unwrap(),
                cols[2].split_whitespace().map(str::to_owned).collect(),
            )
        })
        .collect::<Vec<_>>();
    for reversed in [false, true] {
        let mut answers = cache.clone();
        let len = answers.len();
        for (i, reading) in answers.values_mut().enumerate() {
            reading.sec = if reversed { len - i } else { i + 1 } as f64;
        }
        let mut sample = Sample {
            params: def.params(),
            lines: lines.clone(),
            answers: Arc::new(answers),
            structural_overrides: BTreeMap::new(),
            requested: BTreeSet::new(),
            fingerprint: "condition-a".into(),
            priority: 100,
            order: 0,
        };
        preflight(&mut sample).unwrap();
        for workers in [1, 4] {
            for timing in [Timing::Maximum, Timing::Mean] {
                let result = simulate(&[&sample], workers, timing).unwrap();
                assert!(result.elapsed + 1e-9 >= result.lower);
                if workers == 1 {
                    let sum = match timing {
                        Timing::Maximum => {
                            expected.nodes.keys().map(|key| sample.answers[key].sec).sum::<f64>()
                        }
                        Timing::Mean => {
                            sample.requested.iter().map(|key| sample.answers[key].sec).sum::<f64>()
                                / sample.requested.len() as f64
                                * expected.nodes.len() as f64
                        }
                    };
                    assert!((result.elapsed - sum).abs() < 1e-9);
                    assert!((result.elapsed - result.lower).abs() < 1e-9);
                    assert!(result.utilization.iter().all(|u| (u - 1.0).abs() < 1e-9));
                }
                let actual = &result.trees[0];
                assert_eq!(
                    actual.nodes.keys().collect::<Vec<_>>(),
                    expected.nodes.keys().collect::<Vec<_>>()
                );
                for (key, reading) in &actual.nodes {
                    assert_eq!(
                        serde_json::to_value(reading).unwrap(),
                        serde_json::to_value(&sample.answers[key]).unwrap()
                    );
                }
                assert_eq!(actual.edge, expected.edge);
                assert_eq!(actual.force, expected.force);
                assert_eq!(result.count, actual.nodes.len());
            }
        }
    }
}

#[test]
fn simulation_shared_keys_use_each_trees_answers_and_maximum_duration() {
    use super::simulation::{Sample, Timing, preflight, simulate};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let mut params = definition(dir.path(), 0).params();
    params.depth = 0;
    let mut a = reading(ROOT, &[("5i5h", 30)], &settings);
    a.sec = 2.0;
    let mut b = reading(ROOT, &[("5i4i", 90)], &settings);
    b.sec = 5.0;
    let samples: Vec<_> = [a, b]
        .into_iter()
        .enumerate()
        .map(|(i, answer)| {
            let mut sample = Sample {
                params: params.clone(),
                lines: vec![(ROOT.into(), 1, vec![])],
                answers: Arc::new(BTreeMap::from([(ROOT.into(), answer)])),
                structural_overrides: BTreeMap::new(),
                requested: BTreeSet::new(),
                fingerprint: format!("condition-{i}"),
                priority: 100,
                order: i as u64,
            };
            preflight(&mut sample).unwrap();
            sample
        })
        .collect();
    for selected in [[&samples[0], &samples[1]], [&samples[1], &samples[0]]] {
        let result = simulate(&selected, 2, Timing::Maximum).unwrap();
        assert_eq!(result.count, 1);
        assert_eq!(result.elapsed, 5.0);
        assert_eq!(result.lower, 2.5);
        assert_eq!(result.mixed, 1);
        let mean = simulate(&selected, 2, Timing::Mean).unwrap();
        assert_eq!(mean.elapsed, 5.0);
        assert_eq!(mean.lower, 5.0);
        for (tree, sample) in result.trees.iter().zip(selected) {
            assert_eq!(
                serde_json::to_value(&tree.nodes[ROOT]).unwrap(),
                serde_json::to_value(&sample.answers[ROOT]).unwrap()
            );
        }
    }
    let absent = Sample {
        answers: Arc::new(BTreeMap::new()),
        ..samples.into_iter().next().unwrap()
    };
    assert!(simulate(&[&absent], 2, Timing::Maximum).is_err());
    assert!(simulate(&[], 0, Timing::Maximum).is_err());
}

#[test]
fn simulation_later_demand_waits_for_busy_key_and_ignores_unused_answers() {
    use super::simulation::{Sample, Timing, preflight, simulate};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let shared = child(ROOT, "5i5h").unwrap();
    let mut root_answer = reading(ROOT, &[("5i5h", 30)], &settings);
    root_answer.sec = 1.0;
    let mut shared_answer = reading(&shared, &[("5a5b", 30)], &settings);
    shared_answer.sec = 5.0;
    let mut params = definition(dir.path(), 0).params();
    params.depth = 0;
    params.extra.clear();
    params.own = "w".into();
    let mut unused_root = root_answer.clone();
    unused_root.sec = 100.0;
    let unused_key = child(ROOT, "5i4i").unwrap();
    let mut unused_answer = reading(&unused_key, &[("5a5b", 30)], &settings);
    unused_answer.sec = 1000.0;
    let mut first = Sample {
        params: params.clone(),
        lines: vec![(shared.clone(), 2, vec![])],
        answers: Arc::new(BTreeMap::from([
            (shared.clone(), shared_answer.clone()),
            (ROOT.into(), unused_root),
            (unused_key.clone(), unused_answer),
        ])),
        structural_overrides: BTreeMap::new(),
        requested: BTreeSet::new(),
        fingerprint: "first".into(),
        priority: 100,
        order: 0,
    };
    params.depth = 1;
    shared_answer.sec = 2.0;
    let mut second = Sample {
        params,
        lines: vec![(ROOT.into(), 1, vec![])],
        answers: Arc::new(BTreeMap::from([
            (ROOT.into(), root_answer),
            (shared.clone(), shared_answer),
        ])),
        structural_overrides: BTreeMap::new(),
        requested: BTreeSet::new(),
        fingerprint: "second".into(),
        priority: 100,
        order: 1,
    };
    preflight(&mut first).unwrap();
    preflight(&mut second).unwrap();
    assert_eq!(first.requested, BTreeSet::from([shared.clone()]));
    assert_eq!(second.requested, BTreeSet::from([ROOT.into(), shared.clone()]));
    for selected in [[&first, &second], [&second, &first]] {
        let result = simulate(&selected, 2, Timing::Maximum).unwrap();
        assert_eq!(result.elapsed, 5.0);
        assert_eq!(result.lower, 3.0);
        assert_eq!(result.count, 2);
        assert_eq!(result.mixed, 1);
        assert!((result.utilization.iter().sum::<f64>() / 20.0 - 0.6).abs() < 1e-9);
        for (tree, sample) in result.trees.iter().zip(selected) {
            assert_eq!(tree.nodes.keys().cloned().collect::<BTreeSet<_>>(), sample.requested);
            assert_eq!(tree.nodes[&shared].sec, sample.answers[&shared].sec);
        }
        let mean = simulate(&selected, 2, Timing::Mean).unwrap();
        assert_eq!(mean.elapsed, 3.0);
        assert_eq!(mean.lower, 3.0);
        assert_eq!(mean.count, 2);
    }
}

#[test]
fn top_group_keeps_the_last_full_group_from_multipv_one() {
    let mut group = super::service::TopGroup::new(3);
    let mut feed = |index: usize, mv: &str| {
        group.push(
            index,
            &Pv {
                mv: mv.into(),
                cp: 0,
                depth: 5,
            },
        )
    };
    feed(1, "5i4i");
    feed(2, "5i6i");
    feed(3, "5i5h");
    let moves = |group: &super::service::TopGroup| -> Vec<String> {
        group.complete.as_ref().unwrap().iter().map(|p| p.mv.clone()).collect()
    };
    assert_eq!(moves(&group), ["5i4i", "5i6i", "5i5h"]);
    // 1 位から続かない組は捨て、揃った前の組を保つ。
    let mut feed = |index: usize, mv: &str| {
        group.push(
            index,
            &Pv {
                mv: mv.into(),
                cp: 0,
                depth: 6,
            },
        )
    };
    feed(1, "5i6i");
    feed(3, "5i4i");
    feed(2, "5i5h");
    assert_eq!(moves(&group), ["5i4i", "5i6i", "5i5h"]);
}

#[test]
fn speculation_follows_tops_and_readings_within_depth_and_skips_tree_positions() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut def = definition(dir.path(), 0);
    def.depth = 2;
    let mut tree = Tree::load(def, Some(&s)).unwrap();
    let mut cache = BTreeMap::new();
    tree.advance(&cache).unwrap();
    let a = child(ROOT, "5i4i").unwrap();
    let b = child(ROOT, "5i6h").unwrap();
    let c = child(ROOT, "5i5h").unwrap();
    let mut tops = BTreeMap::new();
    tops.insert(ROOT.to_owned(), (vec!["5i6h".to_owned(), "5i4i".to_owned()], 10, s.multipv));
    tops.insert(b.clone(), (vec!["5a5b".to_owned()], 400, s.multipv));
    tops.insert(a.clone(), (vec!["5a5b".to_owned()], 0, s.multipv));
    cache.insert(c.clone(), reading(&c, &[("5a4a", 0), ("5a5b", -10)], &s));
    let found: BTreeMap<_, _> = tree
        .speculate(&tops, &cache, 1000)
        .into_iter()
        .map(|c| (c.key, (c.level, c.ply)))
        .collect();
    // 根の途中の上位の手と実戦の手 (5i5h) の子。c は読み済みなので挙げずに、相手の手番の
    // opp_n (1) 手と実戦の手 (5a5b) で辿る。値が stop 以上の b は辿らない。a は途中の手と実戦の手で辿る。
    let mut expected = BTreeMap::from([(a.clone(), (1, 2)), (b.clone(), (1, 2))]);
    for (parent, mv) in [(&a, "5a5b"), (&a, "5a4a"), (&c, "5a4a"), (&c, "5a5b")] {
        expected.insert(child(parent, mv).unwrap(), (2, 3));
    }
    assert_eq!(found, expected);
    let mismatched = tops
        .iter()
        .map(|(key, (moves, best, multipv))| (key.clone(), (moves.clone(), *best, multipv + 1)))
        .collect();
    assert!(tree.speculate(&mismatched, &cache, 1000).is_empty());
    let limited = tree.speculate(&tops, &cache, 1);
    assert!(limited.iter().all(|c| c.level == 1) && limited.len() == 2, "浅い段から打ち切る");
    // 根を読み終えたら根の子は木の局面なので挙げない。
    cache.insert(ROOT.to_owned(), reading(ROOT, &[("5i4i", 10)], &s));
    assert!(tree.speculate(&tops, &cache, 1000).is_empty());
    tree.advance(&cache).unwrap();
    let after: BTreeSet<_> =
        tree.speculate(&tops, &cache, 1000).into_iter().map(|c| c.key).collect();
    assert!(after.iter().all(|key| !tree.level.contains_key(key)));
    assert!(after.contains(&child(&a, "5a5b").unwrap()));
}

#[test]
fn speculation_reaches_a_merged_position_at_its_shallowest_level() {
    let s = settings();
    let dir = tempfile::tempdir().unwrap();
    let mut tree = Tree::load(definition(dir.path(), 0), Some(&s)).unwrap();
    tree.advance(&BTreeMap::new()).unwrap();
    let path = |moves: &[&str]| moves.iter().fold(ROOT.to_owned(), |k, m| child(&k, m).unwrap());
    let shallow = path(&["5i4i"]);
    let deep = path(&["5i5h", "5a4a", "5h4i"]);
    tree.level.insert(shallow.clone(), 1);
    tree.ply.insert(shallow.clone(), 2);
    tree.level.insert(deep.clone(), 3);
    tree.ply.insert(deep.clone(), 4);
    let merged = child(&shallow, "5a5b").unwrap();
    assert_eq!(merged, child(&deep, "4a5b").unwrap());
    let tops = BTreeMap::from([
        (shallow.clone(), (vec!["5a5b".to_owned()], 0, s.multipv)),
        (deep.clone(), (vec!["4a5b".to_owned()], 0, s.multipv)),
        (merged.clone(), (vec!["4i3i".to_owned()], 0, s.multipv)),
    ]);
    let found: BTreeMap<_, _> = tree
        .speculate(&tops, &BTreeMap::new(), 1000)
        .into_iter()
        .map(|c| (c.key, (c.level, c.ply)))
        .collect();
    assert_eq!(found[&merged], (2, 3));
    assert_eq!(found[&child(&merged, "4i3i").unwrap()], (3, 4));
}

#[test]
fn serve_startup_rejects_speculate_options_without_their_prerequisites() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let def = definition(dir.path(), 0);
    let out_root = dir.path().join("trees");
    let journal = dir.path().join("journal.jsonl");
    let mut args = serve_args(&state, &journal, &out_root, &def.paths);
    args.prefetch = true;
    args.speculate_priority = Some(0);
    let error = service::serve(args).unwrap_err();
    assert!(error.to_string().contains("speculate-priority"), "{error:#}");
    let mut args = serve_args(&state, &journal, &out_root, &def.paths);
    args.speculate_at = Some(0.25);
    let error = service::serve(args).unwrap_err();
    assert!(error.to_string().contains("speculate-at"), "{error:#}");
    assert!(!journal.exists());
}

fn import_file(path: &Path, settings: &Settings, readings: &[Reading]) {
    let mut journal = Journal::open(path, &settings.fingerprint).unwrap();
    for reading in readings {
        journal.append(reading.clone(), settings, "fixture".into()).unwrap();
    }
}

fn drain_import(inbox: &mut super::live_import::Inbox, journal: &mut Journal) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut messages = Vec::new();
    loop {
        assert!(std::time::Instant::now() < deadline, "{}", inbox.status());
        if let Some(message) = inbox.poll(journal).unwrap() {
            messages.push(message);
        }
        if matches!(inbox.status()["state"].as_str(), Some("done" | "failed")) {
            return messages;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn split_journal_keeps_engine_rows_apart_from_imported_rows_and_reloads_both() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let mut inbox = super::live_import::Inbox::new(&state).unwrap();
    let settings = settings();
    let own = reading(ROOT, &[("5i5h", 10)], &settings);
    let other_key = child(ROOT, "5i5h").unwrap();
    let imported = reading(&other_key, &[], &settings);
    let late_key = child(ROOT, "5i4h").unwrap();
    let late = reading(&late_key, &[], &settings);
    let engine_path = dir.path().join("engine.jsonl");
    let imported_path = dir.path().join("imported.jsonl");
    let lines = |path: &Path| -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    {
        let mut journal =
            Journal::open_split(&engine_path, Some(&imported_path), &settings.fingerprint, None)
                .unwrap();
        journal.append(own.clone(), &settings, "engine".into()).unwrap();
        let source = dir.path().join("source.jsonl");
        import_file(&source, &settings, &[own.clone(), imported.clone()]);
        // エンジンで読んだ局面の先読みの印も、取り込みの側に書く。
        let marked: String = std::fs::read_to_string(&source)
            .unwrap()
            .lines()
            .map(|line| {
                let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
                if record["reading"]["key"] == ROOT {
                    record["prefetch"] = true.into();
                }
                format!("{record}\n")
            })
            .collect();
        std::fs::write(state.join("import/01.tmp"), marked).unwrap();
        std::fs::rename(state.join("import/01.tmp"), state.join("import/01.jsonl")).unwrap();
        assert!(drain_import(&mut inbox, &mut journal).is_empty());
        assert_eq!(inbox.status()["counts"]["appended"], 1);
        assert!(
            inbox
                .complete_worker(&mut journal, &settings, late.clone(), false, |_| ())
                .unwrap()
        );
        // 取り込み済みの局面の後着結果は、どちらのファイルにも足さない。
        assert!(
            !inbox
                .complete_worker(&mut journal, &settings, imported.clone(), false, |_| ())
                .unwrap()
        );
    }
    let engine_rows = lines(&engine_path);
    assert_eq!(
        engine_rows
            .iter()
            .map(|r| r["reading"]["key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [ROOT, late_key.as_str()]
    );
    assert!(engine_rows.iter().all(|r| r["provenance"] == "engine"));
    let imported_rows = lines(&imported_path);
    assert_eq!(
        imported_rows
            .iter()
            .map(|r| (r["reading"]["key"].as_str().unwrap(), r["prefetch"] == true))
            .collect::<Vec<_>>(),
        [(ROOT, true), (other_key.as_str(), false)]
    );
    assert!(
        imported_rows
            .iter()
            .all(|r| r["provenance"].as_str().unwrap().starts_with("journal:"))
    );

    // 末尾の書きかけは、どちらのファイルでも切り詰める。
    for path in [&engine_path, &imported_path] {
        let mut bytes = std::fs::read(path).unwrap();
        bytes.extend(b"{\"kind\"");
        std::fs::write(path, bytes).unwrap();
    }
    let journal =
        Journal::open_split(&engine_path, Some(&imported_path), &settings.fingerprint, None)
            .unwrap();
    for key in [ROOT, other_key.as_str(), late_key.as_str()] {
        assert!(journal.get(key).is_some(), "{key}");
    }
    assert_eq!(journal.prefetched.iter().collect::<Vec<_>>(), [ROOT]);
    assert_eq!(lines(&engine_path).len(), 2);
    assert_eq!(lines(&imported_path).len(), 2);
    drop(journal);

    // 両方のファイルにある同じ条件・同じ局面は、エンジンで読んだ行を残す。
    let mut conflict = own.clone();
    conflict.multipv[0].cp += 1;
    let conflict_path = dir.path().join("conflict.jsonl");
    import_file(&conflict_path, &settings, &[conflict]);
    let mut bytes = std::fs::read(&imported_path).unwrap();
    bytes.extend(std::fs::read(&conflict_path).unwrap());
    std::fs::write(&imported_path, bytes).unwrap();
    let journal =
        Journal::open_split(&engine_path, Some(&imported_path), &settings.fingerprint, None)
            .unwrap();
    assert_eq!(journal.get(ROOT).unwrap().multipv[0].cp, 10);
    assert_eq!(
        serde_json::to_value(&journal.skipped_rows).unwrap()[&settings.fingerprint]["conflicting"],
        1
    );
}

#[test]
fn serve_startup_rejects_imported_journal_on_journal_state_or_out_root() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let def = definition(dir.path(), 0);
    let out_root = dir.path().join("trees");
    let journal = dir.path().join("journal.jsonl");
    for imported in [
        journal.clone(),
        state.join("stop"),
        state.join("import"),
        out_root.clone(),
    ] {
        let mut args = serve_args(&state, &journal, &out_root, &def.paths);
        args.imported_journal = Some(imported.clone());
        let error = service::serve(args).unwrap_err();
        assert!(
            error.to_string().contains("衝突") || error.to_string().contains("別のファイル"),
            "{}: {error:#}",
            imported.display()
        );
        assert!(!state.join("targets.status.json").exists());
    }
    let mut args = serve_args(&state, &journal, &out_root, &def.paths);
    args.imported_journal = Some(dir.path().join("missing/imported.jsonl"));
    let error = service::serve(args).unwrap_err();
    assert!(error.to_string().contains("親 dir がありません"), "{error:#}");
    assert!(!dir.path().join("missing").exists());
    // serve が作る dir (台帳の dir・出力の根・state) を親にはできない。
    let missing = dir.path().join("missing");
    for (state, journal, out_root) in [
        (state.clone(), missing.join("journal.jsonl"), out_root.clone()),
        (state.clone(), journal.clone(), missing.clone()),
        (missing.clone(), journal.clone(), out_root.clone()),
    ] {
        let mut args = serve_args(&state, &journal, &out_root, &def.paths);
        args.imported_journal = Some(missing.join("imported.jsonl"));
        let error = service::serve(args).unwrap_err();
        assert!(error.to_string().contains("親 dir がありません"), "{error:#}");
        assert!(!missing.exists());
    }
    let imported = dir.path().join("imported.jsonl");
    let mut args = serve_args(&state, &journal, &out_root, &def.paths);
    args.imported_journal = Some(imported.clone());
    args.trace_dir = Some(imported.clone());
    let error = service::serve(args).unwrap_err();
    assert!(error.to_string().contains("trace-dir と保護パスが衝突"), "{error:#}");
    assert!(!imported.exists());
}

#[test]
fn live_import_appends_filters_duplicates_conflicts_and_satisfies_tree() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let mut inbox = super::live_import::Inbox::new(&state).unwrap();
    let settings = settings();
    let existing = reading(ROOT, &[("5i5h", 10)], &settings);
    let other_key = child(ROOT, "5i5h").unwrap();
    let added = reading(&other_key, &[], &settings);
    let mut conflict = existing.clone();
    conflict.multipv[0].cp += 1;
    let dst = dir.path().join("dst.jsonl");
    let mut journal = Journal::open(&dst, &settings.fingerprint).unwrap();
    journal.append(existing.clone(), &settings, "engine".into()).unwrap();
    let source = dir.path().join("source.jsonl");
    import_file(&source, &settings, &[conflict, added.clone()]);
    let same = dir.path().join("same.jsonl");
    import_file(&same, &settings, std::slice::from_ref(&existing));
    // 同じ値の重複と食い違いは別の受付ファイルで扱う。
    let first = state.join("import/01.jsonl");
    std::fs::copy(&same, &first).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["skipped_same"], 1);
    let mut foreign = settings.clone();
    foreign.nodes += 1;
    foreign.fingerprint = foreign.computed_fingerprint().unwrap();
    let foreign_path = dir.path().join("foreign.jsonl");
    import_file(&foreign_path, &foreign, &[reading(ROOT, &[], &foreign)]);
    let mut combined = Vec::new();
    for line in std::fs::read_to_string(&source).unwrap().lines() {
        let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
        record["prefetch"] = true.into();
        combined.extend(serde_json::to_vec(&record).unwrap());
        combined.push(b'\n');
    }
    combined.extend_from_within(..);
    combined.extend(std::fs::read(&foreign_path).unwrap());
    std::fs::write(state.join("import/02.jsonl"), combined).unwrap();
    let tree_dir = dir.path().join("tree");
    std::fs::create_dir(&tree_dir).unwrap();
    let mut def = definition(&tree_dir, 0);
    def.depth = 0;
    def.extra.clear();
    std::fs::write(&def.paths, format!("{other_key}\t2\t\n")).unwrap();
    let mut tree = Tree::load(def, Some(&settings)).unwrap();
    let missing = tree.advance(&journal).unwrap();
    assert!(missing.iter().any(|(key, _)| key == &other_key));
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["appended"], 2);
    assert_eq!(inbox.status()["counts"]["conflicts"], 2);
    assert_eq!(inbox.status()["counts"]["skipped_same"], 1);
    assert_eq!(inbox.status()["counts"]["skipped_condition"], 0);
    assert!(state.join("import/done/02.jsonl").exists());
    assert_eq!(journal.get(ROOT), Some(&existing));
    assert!(journal.get_exact(ROOT, &foreign.fingerprint).is_some());
    assert_eq!(journal.get(&other_key), Some(&added));
    assert!(journal.prefetched.contains(&other_key));
    assert!(!journal.prefetched.contains(ROOT));
    let tsv = std::fs::read_to_string(state.join("import/done/02.jsonl.conflicts.tsv")).unwrap();
    assert_eq!(tsv.lines().count(), 3);
    assert_eq!(tsv.lines().nth(1), tsv.lines().nth(2));
    assert!(tsv.contains("existing_bestmove"));
    tree.advance(&journal).unwrap();
    assert!(tree.finished);
    let size = std::fs::metadata(&dst).unwrap().len();
    let mut late = added.clone();
    late.multipv[0].cp += 50;
    let mut alerts = Vec::new();
    assert!(
        !inbox
            .complete_worker(&mut journal, &settings, late, true, |m| alerts.push(m.to_owned()))
            .unwrap()
    );
    assert_eq!(alerts.len(), 1);
    assert!(alerts[0].contains(&other_key));
    assert!(
        !inbox
            .complete_worker(&mut journal, &settings, added.clone(), true, |_| panic!("同じ値"))
            .unwrap()
    );
    assert_eq!(inbox.status()["discarded_worker"], 2);
    assert_eq!(std::fs::metadata(&dst).unwrap().len(), size);
    std::fs::copy(state.join("import/done/02.jsonl"), state.join("import/03.jsonl")).unwrap();
    drain_import(&mut inbox, &mut journal);
    assert_eq!(inbox.status()["counts"]["appended"], 0);
    assert_eq!(std::fs::metadata(&dst).unwrap().len(), size);
}

#[test]
fn live_import_rejects_whole_invalid_file_and_ignores_unpublished_files() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    let dst = dir.path().join("journal.jsonl");
    let mut journal = Journal::open(&dst, &settings.fingerprint).unwrap();
    let good = dir.path().join("good.jsonl");
    import_file(&good, &settings, &[reading(ROOT, &[], &settings)]);
    let mut bad = std::fs::read(&good).unwrap();
    bad.extend(b"not json\n");
    std::fs::write(dir.path().join("import/01.jsonl"), bad).unwrap();
    std::fs::write(dir.path().join("import/writing.tmp"), "not json").unwrap();
    let messages = drain_import(&mut inbox, &mut journal);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("取り込み失敗"));
    assert!(dir.path().join("import/failed/01.jsonl").exists());
    assert_eq!(std::fs::metadata(&dst).unwrap().len(), 0);
    std::fs::copy(&good, dir.path().join("import/02.jsonl")).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    inbox.poll(&mut journal).unwrap();
    assert!(dir.path().join("import/writing.tmp").exists());
    assert!(!dir.path().join("import/failed/writing.tmp").exists());
}

#[test]
fn live_import_restarts_after_partial_append_without_duplicate_records() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    let source = dir.path().join("import/01.jsonl");
    let row = |col| match col {
        0 => "K8".to_owned(),
        8 => "8K".to_owned(),
        n => format!("{n}K{}", 8 - n),
    };
    let mut readings = Vec::new();
    for white in 0..9 {
        for black in 0..9 {
            let key = format!("{}/9/9/9/9/9/9/9/{} b -", row(white).to_lowercase(), row(black));
            readings.push(reading(&key, &[], &settings));
        }
    }
    import_file(&source, &settings, &readings);
    let dst = dir.path().join("journal.jsonl");
    let mut journal = Journal::open(&dst, &settings.fingerprint).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        assert!(std::time::Instant::now() < deadline);
        inbox.poll_short(&mut journal).unwrap();
        if inbox.status()["state"] == "appending" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(inbox.status()["counts"]["appended"].as_u64().unwrap() < 81);
    assert!(source.exists());
    drop(inbox);
    drop(journal);
    // 周回の途中で、完全な行と次の行の一部だけが永続化された状態を再現する。
    let persisted = std::fs::read_to_string(&dst).unwrap().lines().count();
    let source_bytes = std::fs::read_to_string(&source).unwrap();
    let rows: Vec<_> = source_bytes.split_inclusive('\n').collect();
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&dst).unwrap();
        file.write_all(rows[persisted].as_bytes()).unwrap();
        let tail = rows[persisted + 1].as_bytes();
        file.write_all(&tail[..tail.len() / 2]).unwrap();
        file.sync_data().unwrap();
    }
    let mut journal = Journal::open(&dst, &settings.fingerprint).unwrap();
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    drain_import(&mut inbox, &mut journal);
    for reading in &readings {
        assert_eq!(journal.get(&reading.key), Some(reading));
    }
    assert_eq!(std::fs::read_to_string(&dst).unwrap().lines().count(), 81);
}

#[test]
fn live_import_skips_source_conflicts_and_invalid_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let good = dir.path().join("good.jsonl");
    let original = reading(ROOT, &[], &settings);
    import_file(&good, &settings, std::slice::from_ref(&original));
    let first = std::fs::read(&good).unwrap();
    let mut rec: serde_json::Value = serde_json::from_slice(&first).unwrap();
    rec["reading"]["multipv"][0]["cp"] = 12345.into();
    let mut conflict = first.clone();
    conflict.extend(serde_json::to_vec(&rec).unwrap());
    conflict.push(b'\n');
    let mut forged: serde_json::Value = serde_json::from_slice(&first).unwrap();
    forged["settings"]["fingerprint"] = "forged".into();
    let mut forged = serde_json::to_vec(&forged).unwrap();
    forged.push(b'\n');
    for (i, bytes) in [conflict, forged].into_iter().enumerate() {
        let state = dir.path().join(i.to_string());
        let mut inbox = super::live_import::Inbox::new(&state).unwrap();
        let dst = state.join("journal.jsonl");
        let mut journal = Journal::open(&dst, &settings.fingerprint).unwrap();
        std::fs::write(state.join("import/01.jsonl"), bytes).unwrap();
        assert!(drain_import(&mut inbox, &mut journal).is_empty());
        assert_eq!(journal.get_exact(&original.key, &settings.fingerprint).is_some(), i == 0);
        assert_eq!(inbox.status()["counts"]["skipped_conflicting"], usize::from(i == 0));
        assert_eq!(inbox.status()["counts"]["skipped_invalid"], usize::from(i == 1));
    }
}

#[test]
fn live_import_accepts_other_binaries_regardless_of_source_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut dst = settings();
    dst.engine_version = Some("stable-source".into());
    let mut src = dst.clone();
    src.engine_sha256 = "other-cpu-build".into();
    src.fingerprint = src.computed_fingerprint().unwrap();
    let path = dir.path().join("compatible.jsonl");
    import_file(&path, &src, &[reading(ROOT, &[], &src)]);
    let staged = super::journal::stage_live_source(&path).unwrap();
    assert!(staged.file.metadata().unwrap().len() > 0);
    assert_eq!(staged.skipped_condition, 0);
    src.engine_version = Some("different-source".into());
    let path = dir.path().join("incompatible.jsonl");
    import_file(&path, &src, &[reading(ROOT, &[], &src)]);
    assert_eq!(super::journal::stage_live_source(&path).unwrap().skipped_condition, 0);
}

#[test]
fn live_import_accepts_rows_with_known_and_unrecorded_versions() {
    let dir = tempfile::tempdir().unwrap();
    let mut dst = settings();
    dst.engine_version = Some("stable-source".into());
    let mut src = dst.clone();
    src.engine_sha256 = "other-cpu-build".into();
    src.fingerprint = src.computed_fingerprint().unwrap();
    let path = dir.path().join("source.jsonl");
    import_file(&path, &src, &[reading(ROOT, &[], &src)]);
    let known = std::fs::read_to_string(&path).unwrap();
    let mut old: serde_json::Value = serde_json::from_str(&known).unwrap();
    old["settings"]["engine_version"] = serde_json::Value::Null;
    let old = format!("{old}\n");
    for bytes in [format!("{old}{known}"), format!("{known}{old}")] {
        std::fs::write(&path, bytes).unwrap();
        let staged = super::journal::stage_live_source(&path).unwrap();
        assert_eq!(staged.skipped_condition, 0);
        assert_eq!(std::io::BufRead::lines(std::io::BufReader::new(staged.file)).count(), 2);
    }
}

#[test]
fn live_import_batch_keeps_first_duplicate_metadata() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    let first = reading(ROOT, &[], &settings);
    let source = dir.path().join("source.jsonl");
    import_file(&source, &settings, std::slice::from_ref(&first));
    let bytes = std::fs::read_to_string(source).unwrap();
    let mut later: serde_json::Value = serde_json::from_str(&bytes).unwrap();
    later["reading"]["sec"] = 99.into();
    later["reading"]["ply"] = 20.into();
    later["prefetch"] = true.into();
    std::fs::write(dir.path().join("import/duplicates.jsonl"), format!("{bytes}{later}\n"))
        .unwrap();
    let mut journal =
        Journal::open(&dir.path().join("journal.jsonl"), &settings.fingerprint).unwrap();
    drain_import(&mut inbox, &mut journal);
    assert_eq!(journal.get(ROOT), Some(&first));
    assert!(journal.prefetched.contains(ROOT));
    assert_eq!(inbox.status()["counts"]["appended"], 1);
    assert_eq!(inbox.status()["counts"]["skipped_same"], 1);
}

#[test]
fn live_import_preserves_prefetch_from_duplicate_in_later_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings();
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    let first = reading(ROOT, &[], &settings);
    let source = dir.path().join("source.jsonl");
    import_file(&source, &settings, std::slice::from_ref(&first));
    let bytes = std::fs::read_to_string(source).unwrap();
    let mut later: serde_json::Value = serde_json::from_str(&bytes).unwrap();
    later["prefetch"] = true.into();
    let incoming = format!("{}{later}\n", bytes.repeat(1024));
    std::fs::write(dir.path().join("import/duplicates.jsonl"), incoming).unwrap();
    let path = dir.path().join("journal.jsonl");
    let mut journal = Journal::open(&path, &settings.fingerprint).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert!(journal.prefetched.contains(ROOT));
    assert_eq!(inbox.status()["counts"]["appended"], 1);
    assert_eq!(inbox.status()["counts"]["skipped_same"], 1024);
    drop(journal);
    let journal = Journal::open(&path, &settings.fingerprint).unwrap();
    assert!(journal.prefetched.contains(ROOT));
    assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 1);
}

#[test]
fn accepted_fingerprints_are_repeatable_and_validated_on_both_commands() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        tree: TreeArgs,
    }
    let fp = "0123456789abcdef".repeat(4);
    let other = "f".repeat(64);
    for command in ["import-journal", "serve"] {
        let mut base = vec!["test", command, "--engine", "engine", "--nodes", "100"];
        if command == "serve" {
            base.extend(["--state", "state", "--out-root", "out"]);
        } else {
            base.extend(["--from-journal", "source", "--journal", "destination"]);
        }
        let mut valid = base.clone();
        valid.extend(["--accept-fingerprint", &fp, "--accept-fingerprint", &other]);
        let parsed = Cli::try_parse_from(valid).unwrap();
        if let TreeCommand::Serve(args) = parsed.tree.command {
            assert_eq!(args.accept_fingerprint, [fp.clone(), other.clone()]);
        }
        for invalid in [
            "".into(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
        ] {
            let mut args = base.clone();
            args.extend(["--accept-fingerprint", &invalid]);
            let err = Cli::try_parse_from(args).err().unwrap().to_string();
            assert!(err.contains("64 桁の小文字の 16 進数"), "{err}");
        }
    }
}

#[test]
fn live_import_accepts_all_foreign_nets_and_keeps_source_settings() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let dst = settings();
    let mut src = dst.clone();
    src.content_sha256.insert("EvalFile".into(), "a".repeat(64));
    src.fingerprint = src.computed_fingerprint().unwrap();
    assert_ne!(src.fingerprint, dst.fingerprint);
    let mut unlisted = src.clone();
    unlisted.content_sha256.insert("EvalFile".into(), "b".repeat(64));
    unlisted.fingerprint = unlisted.computed_fingerprint().unwrap();
    let other_key = child(ROOT, "5i5h").unwrap();
    for accept in [false, true] {
        let state = dir.path().join(accept.to_string());
        let mut inbox = super::live_import::Inbox::new(&state).unwrap();
        let path = state.join("journal.jsonl");
        let mut journal = Journal::open(&path, &dst.fingerprint).unwrap();
        let source = state.join("import/source.jsonl");
        import_file(&source, &src, &[reading(ROOT, &[], &src)]);
        import_file(&source, &unlisted, &[reading(&other_key, &[], &unlisted)]);
        assert!(drain_import(&mut inbox, &mut journal).is_empty());
        assert_eq!(inbox.status()["counts"]["appended"], 2);
        assert_eq!(inbox.status()["counts"]["skipped_condition"], 0);
        assert!(journal.get(ROOT).is_some());
        assert!(journal.get(&other_key).is_some());
        let records: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["settings"], serde_json::to_value(&src).unwrap());
        assert_eq!(records[1]["settings"], serde_json::to_value(&unlisted).unwrap());
        let provenance = records[0]["provenance"].as_str().unwrap();
        assert!(provenance.contains(&format!("fingerprint={}:force=false", src.fingerprint)));
        assert!(!provenance.contains("accepted=true"));
    }
}

#[test]
fn live_import_accepts_all_condition_changes_and_continues() {
    use super::journal::Readings;
    let dst = settings();
    for field in [
        "nodes",
        "hash",
        "multipv",
        "DrawValueBlack",
        "DrawValueWhite",
        "option",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut src = dst.clone();
        match field {
            "nodes" => src.nodes += 1,
            "hash" => {
                src.hash += 1;
                src.options.insert("USI_Hash".into(), src.hash.to_string());
            }
            "multipv" => {
                src.multipv -= 1;
                src.options.insert("MultiPV".into(), src.multipv.to_string());
            }
            "option" => {
                src.options.insert("SlowMover".into(), "50".into());
            }
            key => {
                src.options.insert(key.into(), "0".into());
            }
        }
        src.fingerprint = src.computed_fingerprint().unwrap();
        let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
        let path = dir.path().join("journal.jsonl");
        let mut journal = Journal::open(&path, &dst.fingerprint).unwrap();
        let existing = reading(ROOT, &[], &dst);
        journal.append(existing, &dst, "fixture".into()).unwrap();
        let other_key = child(ROOT, "5i5h").unwrap();
        let source = dir.path().join("import/01.jsonl");
        import_file(&source, &dst, &[reading(&other_key, &[], &dst)]);
        let mut incoming = reading(ROOT, &[], &src);
        incoming.multipv.truncate(src.multipv);
        import_file(&source, &src, &[incoming]);
        assert!(drain_import(&mut inbox, &mut journal).is_empty(), "{field}");
        assert_eq!(inbox.status()["counts"]["appended"], 2, "{field}");
        assert_eq!(inbox.status()["counts"]["skipped_condition"], 0, "{field}");
        assert!(dir.path().join("import/done/01.jsonl").exists());
        assert!(journal.get_exact(ROOT, &src.fingerprint).is_some(), "{field}");
        assert!(journal.get_exact(ROOT, &dst.fingerprint).is_some(), "{field}");
        import_file(&dir.path().join("import/02.jsonl"), &dst, &[reading(&other_key, &[], &dst)]);
        assert!(drain_import(&mut inbox, &mut journal).is_empty());
        assert!(dir.path().join("import/done/02.jsonl").exists());
        assert!(journal.get(&other_key).is_some());
    }
}

#[test]
fn replay_mixed_conditions_prefers_cli_then_definition_else_ranked() {
    let first = settings();
    let second = first.with_overrides(first.multipv, first.nodes + 1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let journal_path = dir.path().join("journal");
    let mut journal = Journal::open(&journal_path, &first.fingerprint).unwrap();
    for (cond, mv, cp) in [(&second, "5i5h", 200), (&first, "5i4i", 100)] {
        journal
            .append(reading(ROOT, &[(mv, cp)], cond), cond, "fixture".into())
            .unwrap();
    }
    drop(journal);
    std::fs::write(dir.path().join("paths.tsv"), format!("{ROOT}\t1\t\tfixture\n")).unwrap();
    let definition_path = dir.path().join("tree.toml");
    for (cli, definition_fp, expected) in [
        (None, None, &second.fingerprint),
        (Some(first.fingerprint.clone()), None, &first.fingerprint),
        (None, Some(first.fingerprint.clone()), &first.fingerprint),
        (
            Some(second.fingerprint.clone()),
            Some(first.fingerprint.clone()),
            &second.fingerprint,
        ),
    ] {
        let mut definition =
            "paths='paths.tsv'\nout='out'\ndepth=0\nopp_n=1\nstop=300\nown='b'\nrounds=0\n"
                .to_owned();
        if let Some(fp) = definition_fp {
            definition.push_str(&format!("fingerprint='{fp}'\n"));
        }
        std::fs::write(&definition_path, definition).unwrap();
        let result = run(TreeArgs {
            command: TreeCommand::Replay(ReplayArgs {
                journal: journal_path.clone(),
                tree: definition_path.clone(),
                fingerprint: cli,
            }),
        });
        assert!(result.is_ok() || result.unwrap_err().to_string().contains("登録禁止"));
        let status: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("out/registration_status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["fingerprint"].as_str(), Some(expected.as_str()));
    }
}

#[test]
fn live_import_preserves_prefetch_for_later_condition_of_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let mut inbox = super::live_import::Inbox::new(&state).unwrap();
    let a = settings();
    let b = a.with_overrides(a.multipv, a.nodes + 1).unwrap();
    let source = state.join("import/mixed.jsonl");
    {
        let mut journal = Journal::open(&source, &a.fingerprint).unwrap();
        journal
            .append_marked(reading(ROOT, &[], &a), &a, "fixture".into(), false)
            .unwrap();
        journal
            .append_marked(reading(ROOT, &[], &b), &b, "fixture".into(), true)
            .unwrap();
    }
    let read_source = journal::read_source(&source, None, |_| true).unwrap();
    assert_eq!(read_source.prefetched, BTreeSet::from([(b.fingerprint.clone(), ROOT.into())]));
    let imported_path = dir.path().join("imported.jsonl");
    {
        let mut imported = Journal::open(&imported_path, &a.fingerprint).unwrap();
        imported
            .merge_records(
                read_source
                    .readings
                    .into_iter()
                    .zip(read_source.reading_settings)
                    .map(|(reading, settings)| (reading, settings, "fixture".into()))
                    .collect(),
                journal::OnConflict::Reject,
                &mut journal::NoConflictList,
                &read_source.prefetched,
            )
            .unwrap();
    }
    let imported: Vec<serde_json::Value> = std::fs::read_to_string(&imported_path)
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert!(!imported[0]["prefetch"].as_bool().unwrap_or(false));
    assert_eq!(imported[1]["prefetch"], true);
    let dst = dir.path().join("dst.jsonl");
    let mut journal = Journal::open(&dst, &a.fingerprint).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["appended"], 2);
    assert!(journal.prefetched.contains(ROOT));
    let records: Vec<serde_json::Value> = std::fs::read_to_string(&dst)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(!records[0]["prefetch"].as_bool().unwrap_or(false));
    assert_eq!(records[1]["prefetch"], true);
    drop(journal);
    assert!(Journal::open(&dst, &a.fingerprint).unwrap().prefetched.contains(ROOT));
}

#[test]
fn live_import_two_conditions_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let mut inbox = super::live_import::Inbox::new(&state).unwrap();
    let a = settings();
    let b = a.with_overrides(a.multipv, a.nodes + 1).unwrap();
    let source = dir.path().join("source");
    {
        let mut journal = Journal::open(&source, &a.fingerprint).unwrap();
        for key in [ROOT, &model::child(ROOT, "5i4i").unwrap()] {
            for cond in [&a, &b] {
                journal.append(reading(key, &[], cond), cond, "fixture".into()).unwrap();
            }
        }
    }
    let destination = dir.path().join("destination");
    let mut journal = Journal::open(&destination, &a.fingerprint).unwrap();
    std::fs::copy(&source, state.join("import/first.jsonl")).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["appended"], 4);
    let bytes = std::fs::read(&destination).unwrap();
    std::fs::copy(&source, state.join("import/second.jsonl")).unwrap();
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["appended"], 0);
    assert_eq!(inbox.status()["counts"]["skipped_same"], 4);
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
}

#[test]
fn live_import_preserves_versions_and_adds_missing_prefetch_on_existing_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut dst = settings();
    dst.engine_version = Some("destination".into());
    let mut src = dst.clone();
    src.engine_version = Some("source".into());
    let path = dir.path().join("journal.jsonl");
    let mut journal = Journal::open(&path, &dst.fingerprint).unwrap();
    let existing = reading(ROOT, &[], &dst);
    journal.append(existing.clone(), &dst, "fixture".into()).unwrap();
    let added = reading(&child(ROOT, "5i5h").unwrap(), &[], &src);
    let mut inbox = super::live_import::Inbox::new(dir.path()).unwrap();
    let source_path = dir.path().join("import/01.jsonl");
    let mut source = Journal::open(&source_path, &src.fingerprint).unwrap();
    source.append_marked(existing.clone(), &src, "fixture".into(), true).unwrap();
    source.append(added.clone(), &src, "fixture".into()).unwrap();
    drop(source);
    assert!(drain_import(&mut inbox, &mut journal).is_empty());
    assert_eq!(inbox.status()["counts"]["appended"], 1);
    assert_eq!(inbox.status()["counts"]["skipped_same"], 1);
    assert!(journal.prefetched.contains(ROOT));
    drop(journal);
    let journal = Journal::open(&path, &dst.fingerprint).unwrap();
    assert_eq!(journal.get_exact(ROOT, &dst.fingerprint), Some(&existing));
    assert_eq!(journal.get_exact(&added.key, &src.fingerprint), Some(&added));
    assert!(journal.prefetched.contains(ROOT));
    assert!(journal.skipped_rows.is_empty());
}

#[test]
fn toml_extend_rounds_defaults_and_range() {
    let text =
        "paths='paths.tsv'\nout='out'\ndepth=1\nextend=20\nopp_n=1\nstop=300\nown='b'\nrounds=3\n";
    let def: Definition = toml::from_str(text).unwrap();
    assert_eq!(def.params().extend_rounds, 1);
    for rounds in [0, 1, 10, 11] {
        let def: Definition = toml::from_str(&format!("{text}extend_rounds={rounds}\n")).unwrap();
        assert_eq!(def.params().extend_rounds, rounds);
        assert_eq!(Tree::build(def.params(), &[(ROOT.into(), 1, vec![])]).is_ok(), rounds <= 10);
    }
    assert!(toml::from_str::<Definition>(&format!("{text}extend_rounds=-1\n")).is_err());
}

#[test]
fn settle_zero_preserves_outputs_and_toml_range() {
    let dir = tempfile::tempdir().unwrap();
    let text = "paths='paths.tsv'\nout='out'\ndepth=1\nextend=3\nextend_rounds=0\nopp_n=1\nstop=300\nown='b'\nrounds=0\n";
    let (_, cache, keys) = super::model::prefetch_tests::extended_fixture(10);
    let mut outputs = Vec::new();
    for suffix in ["", "settle_rounds=0\n"] {
        let definition: Definition = toml::from_str(&format!("{text}{suffix}")).unwrap();
        assert_eq!(definition.settle_rounds, 0);
        let mut tree =
            Tree::build(definition.params(), &[(keys[0].clone(), 1, vec!["5i4i".into()])]).unwrap();
        tree.def.out = dir.path().join(outputs.len().to_string());
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.write_outputs().unwrap());
        let files: BTreeMap<_, _> = std::fs::read_dir(&tree.def.out)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), std::fs::read(entry.path()).unwrap())
            })
            .collect();
        assert!(
            !String::from_utf8_lossy(&files[std::ffi::OsStr::new("registration_status.json")])
                .contains("settle")
        );
        outputs.push(files);
    }
    assert_eq!(outputs[0], outputs[1]);
    for rounds in [1, 80, 499, 500] {
        let definition: Definition =
            toml::from_str(&format!("{text}settle_rounds={rounds}\n")).unwrap();
        assert_eq!(
            Tree::build(definition.params(), &[(keys[0].clone(), 1, vec![])]).is_ok(),
            rounds <= 499
        );
    }
}

pub(super) const SINGLE_LEGAL: &str = "8k/8R/6K2/9/9/9/9/9/7L1 w -";

pub(super) fn single_legal_tree(dir: &Path, depth: usize, extend: usize) -> Tree {
    let mut def = definition(dir, 0);
    def.depth = depth;
    def.extend = extend;
    def.own = "w".into();
    def.extra.clear();
    Tree::build(def.params(), &[(SINGLE_LEGAL.into(), 1, Vec::new())]).unwrap()
}

#[test]
fn single_legal_root_skips_reads_and_always_propagates_the_child() {
    let s = settings();
    assert_eq!(legal(SINGLE_LEGAL), ["1a1b"]);
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    for (depth, extend, stop, settle) in
        [(0, 0, 300, 0), (0, 0, 0, 0), (0, 1, 300, 0), (4, 0, 0, 1)]
    {
        let dir = tempfile::tempdir().unwrap();
        let mut tree = single_legal_tree(dir.path(), depth, extend);
        tree.def.stop = stop;
        tree.settle_rounds_used = settle;
        let mut cache = BTreeMap::new();
        assert_eq!(tree.advance(&cache).unwrap(), [(next.clone(), 1)]);
        assert_eq!(tree.reading_counts(), (0, 1));
        assert_eq!(tree.edge[SINGLE_LEGAL], BTreeSet::from(["1a1b".into()]));
        let mv = legal(&next)[0].clone();
        cache.insert(next.clone(), reading(&next, &[(&mv, 456)], &s));
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.finished);
        assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[SINGLE_LEGAL]["1a1b"], -456);
        assert!(tree.write_outputs().unwrap());
        let own = std::fs::read_to_string(tree.def.out.join("own_nodes.tsv")).unwrap();
        assert!(own.contains("1a1b\t-456"));
        let text = std::fs::read_to_string(tree.def.out.join("node_moves.tsv")).unwrap();
        let known = tree.nodes.keys().cloned().collect();
        let parsed = super::register::parse_node_moves(&text, 0, Some(&known)).unwrap();
        assert_eq!(parsed[SINGLE_LEGAL].nodes, 0);
        assert_eq!(parsed[SINGLE_LEGAL].moves[0].value, -456);
        assert!(parsed[SINGLE_LEGAL].moves[0].value_kind.starts_with("tree:"));
        let db = crate::book_db::BookDb::read(&tree.def.out.join("tree.db")).unwrap();
        assert_eq!(db.entries[SINGLE_LEGAL].moves[0].value, -456);
        let structural: Reading = serde_json::from_str(
            std::fs::read_to_string(tree.def.out.join("d0.jsonl")).unwrap().trim(),
        )
        .unwrap();
        assert_eq!(structural.forced_move.as_deref(), Some("1a1b"));
        assert!(structural.multipv.is_empty());
        assert!(structural.validate(&s).is_err());
    }
}

#[test]
fn single_legal_replay_ignores_old_reading_without_changing_journal_or_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let path = dir.path().join("journal.jsonl");
    let mut journal = Journal::open(&path, &s.fingerprint).unwrap();
    journal
        .append(reading(SINGLE_LEGAL, &[("1a1b", 999)], &s), &s, "fixture".into())
        .unwrap();
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    journal
        .append(reading(&next, &[(&legal(&next)[0], 456)], &s), &s, "fixture".into())
        .unwrap();
    drop(journal);
    let before = std::fs::read(&path).unwrap();
    std::fs::write(dir.path().join("paths.tsv"), format!("{SINGLE_LEGAL}\t1\t\n")).unwrap();
    let toml = dir.path().join("tree.toml");
    std::fs::write(
        &toml,
        "paths='paths.tsv'\nout='out'\ndepth=0\nopp_n=1\nstop=300\nown='w'\nrounds=0\n",
    )
    .unwrap();
    run(TreeArgs {
        command: TreeCommand::Replay(ReplayArgs {
            journal: path.clone(),
            tree: toml,
            fingerprint: None,
        }),
    })
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), before);
    let status: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("out/registration_status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status["fingerprint"], s.fingerprint);
    let report = std::fs::read_to_string(dir.path().join("out/report.txt")).unwrap();
    assert!(report.contains("唯一の合法手 (読みなし)"));
    assert!(report.contains("読んだ局面 1 |"));
}

#[test]
fn single_legal_at_normal_depth_extension_cap_stop_and_speculation() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let root = "8k/7R1/6K2/9/9/9/9/9/7L1 b -";
    assert_eq!(child(root, "2b1b").unwrap(), SINGLE_LEGAL);
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    for (depth, extend, stop) in [(3, 0, 300), (1, 0, 300), (0, 1, 300), (3, 0, 0)] {
        let mut params = single_legal_tree(dir.path(), depth, extend).def;
        params.stop = stop;
        params.own = "w".into();
        let mut tree = Tree::build(params, &[(root.into(), 1, Vec::new())]).unwrap();
        let mut cache = BTreeMap::new();
        assert_eq!(tree.advance(&cache).unwrap(), [(root.into(), 0)]);
        let tops = BTreeMap::from([(root.into(), (vec!["2b1b".into()], 0, 3))]);
        let speculative = tree.speculate(&tops, &cache, 100);
        assert!(speculative.iter().all(|c| c.key != SINGLE_LEGAL));
        assert!(speculative.iter().any(|c| c.key == next));
        cache.insert(root.into(), reading(root, &[("2b1b", 10)], &s));
        assert_eq!(tree.advance(&cache).unwrap(), [(next.clone(), 2)]);
        assert_eq!(tree.nodes[SINGLE_LEGAL].forced_move.as_deref(), Some("1a1b"));
        cache.insert(next.clone(), reading(&next, &[(&legal(&next)[0], 456)], &s));
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[root]["2b1b"], 456);
    }
}

#[test]
fn consecutive_single_legal_positions_extend_past_cap_without_a_read() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let root = "3s1K1kr/7R1/9/9/9/9/9/9/9 w -";
    assert_eq!(legal(root), ["2a2b"]);
    let middle = child(root, "2a2b").unwrap();
    assert_eq!(legal(&middle), ["4a4b"]);
    let end = child(&middle, "4a4b").unwrap();
    assert!(legal(&end).len() > 1);
    let params = single_legal_tree(dir.path(), 0, 0).def;
    let mut tree = Tree::build(params, &[(root.into(), 1, Vec::new())]).unwrap();
    let mut cache = BTreeMap::new();
    assert_eq!(tree.advance(&cache).unwrap(), [(end.clone(), 2)]);
    assert_eq!(tree.reading_counts(), (0, 1));
    assert_eq!(tree.edge[&middle], BTreeSet::from(["4a4b".into()]));
    cache.insert(end.clone(), reading(&end, &[(&legal(&end)[0], 234)], &s));
    assert!(tree.advance(&cache).unwrap().is_empty());
    let values = tree.negamax(&tree.reach(&tree.edge)).unwrap();
    assert_eq!(values[root]["2a2b"], 234);
    assert_eq!(values[&middle]["4a4b"], -234);
    assert!(tree.write_outputs().unwrap());
}

#[test]
fn single_legal_prefetch_shadow_requests_only_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let mut tree = single_legal_tree(dir.path(), 1, 0);
    tree.def.rounds = 1;
    let cache = BTreeMap::<String, Reading>::new();
    tree.advance(&cache).unwrap();
    let candidates =
        tree.prefetch(&[(SINGLE_LEGAL.into(), 1, vec![])], &cache, false, 1000).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].key, child(SINGLE_LEGAL, "1a1b").unwrap());
}

#[test]
fn single_legal_propagates_declaration_or_resignation_with_legal_moves() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    assert!(!legal(&next).is_empty());
    for (best, expected) in [("win", -30000), ("resign", 0)] {
        let mut tree = single_legal_tree(dir.path(), 0, 0);
        let mut terminal = reading(&next, &[], &s);
        terminal.bestmove = best.into();
        terminal.multipv = if best == "win" {
            vec![Pv {
                mv: "win".into(),
                cp: 30000,
                depth: 0,
            }]
        } else {
            vec![]
        };
        terminal.validate(&s).unwrap();
        assert!(tree.advance(&BTreeMap::from([(next.clone(), terminal)])).unwrap().is_empty());
        assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[SINGLE_LEGAL]["1a1b"], expected);
        assert!(tree.write_outputs().unwrap());
        let text = std::fs::read_to_string(tree.def.out.join("node_moves.tsv")).unwrap();
        let known = tree.nodes.keys().cloned().collect();
        let parsed = super::register::parse_node_moves(&text, 0, Some(&known)).unwrap();
        assert_eq!(parsed[SINGLE_LEGAL].moves[0].value_kind, "tree:1");
    }
}

#[test]
fn single_legal_mate_is_read_at_parent() {
    let root = "3s1K1kr/7R1/5g3/9/9/9/9/9/9 w -";
    assert_eq!(legal(root), ["2a2b"]);
    let end = child(root, "2a2b").unwrap();
    assert!(legal(&end).is_empty());
    assert!(crate::book_db::position_from_sfen(&format!("{end} 1")).unwrap().in_check());
    assert_eq!(model::single_legal_move(root).unwrap(), None);
    let dir = tempfile::tempdir().unwrap();
    let params = single_legal_tree(dir.path(), 0, 0).def;
    let mut tree = Tree::build(params, &[(root.into(), 1, vec![])]).unwrap();
    assert_eq!(tree.advance(&BTreeMap::<String, Reading>::new()).unwrap(), [(root.into(), 0)]);
    let answer = reading(root, &[("2a2b", 29999)], &settings());
    assert!(tree.advance(&BTreeMap::from([(root.into(), answer)])).unwrap().is_empty());
    assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[root]["2a2b"], 29999);
    assert!(!tree.nodes.contains_key(&end));
}

#[test]
fn single_legal_child_outside_multipv_keeps_game_and_extra_db_edges() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let root = "8k/7R1/6K2/9/9/9/9/9/7L1 b -";
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    for game in [false, true] {
        let mut params = single_legal_tree(dir.path(), 1, 0).def;
        params.extra = if game { vec![] } else { vec!["2b1b".into()] };
        let moves = if game { vec!["2b1b".into()] } else { vec![] };
        let mut tree = Tree::build(params, &[(root.into(), 1, moves)]).unwrap();
        let mut parent = reading(root, &[("2b2c", 10)], &s);
        parent.multipv.truncate(1);
        let other = child(&child(root, "2b2c").unwrap(), "1a1b").unwrap();
        let cache = BTreeMap::from([
            (root.into(), parent),
            (other.clone(), reading(&other, &[(&legal(&other)[0], 100)], &s)),
            (next.clone(), reading(&next, &[(&legal(&next)[0], 456)], &s)),
        ]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.write_outputs().unwrap());
        for name in ["tree.db", "tree_rule.db"] {
            let db = crate::book_db::BookDb::read(&tree.def.out.join(name)).unwrap();
            assert!(
                db.entries[root]
                    .moves
                    .iter()
                    .any(|row| row.move_usi.as_deref() == Some("2b1b") && row.value == 456),
                "{name}"
            );
        }
    }
}

#[test]
fn single_legal_simulations_count_only_engine_reads() {
    use super::simulation::{
        PrefetchOptions, Sample, Timing, preflight, simulate, simulate_prefetch,
    };
    let dir = tempfile::tempdir().unwrap();
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    let answers = std::sync::Arc::new(BTreeMap::from([(
        next.clone(),
        reading(&next, &[(&legal(&next)[0], 456)], &settings()),
    )]));
    let mut samples = Vec::new();
    for order in 0..2 {
        let mut sample = Sample {
            params: single_legal_tree(dir.path(), 0, 0).def,
            lines: vec![(SINGLE_LEGAL.into(), 1, vec![])],
            answers: answers.clone(),
            structural_overrides: BTreeMap::new(),
            requested: BTreeSet::new(),
            fingerprint: format!("condition-{order}"),
            priority: 100,
            order,
        };
        preflight(&mut sample).unwrap();
        assert_eq!(sample.requested, BTreeSet::from([next.clone()]));
        samples.push(sample);
    }
    let refs = samples.iter().collect::<Vec<_>>();
    for timing in [Timing::Maximum, Timing::Mean] {
        let result = simulate(&refs, 2, timing).unwrap();
        assert_eq!(result.count, 1);
        assert_eq!(result.mixed, 1);
        assert_eq!(result.elapsed, 0.1);
        let result = simulate_prefetch(
            &refs,
            2,
            PrefetchOptions {
                fallback: timing,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.wait_count, 1);
        assert_eq!(result.trees_done, 0.1);
        assert!(result.trees.iter().all(|tree| tree.finished));
    }
}

#[test]
fn single_legal_structure_is_rejected_by_legacy_reader() {
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
    struct LegacyReading {
        pub tag: String,
        pub ply: u32,
        pub key: String,
        pub nodes_limit: u64,
        pub nodes: Option<u64>,
        pub sec: f64,
        pub threads: usize,
        pub hash: u32,
        pub draw: BTreeMap<String, String>,
        pub multipv: Vec<Pv>,
        pub bestmove: String,
    }

    let dir = tempfile::tempdir().unwrap();
    let mut tree = single_legal_tree(dir.path(), 0, 0);
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    let answer = reading(&next, &[(&legal(&next)[0], 456)], &settings());
    tree.advance(&BTreeMap::from([(next, answer.clone())])).unwrap();
    tree.write_outputs().unwrap();
    let structural = std::fs::read_to_string(tree.def.out.join("d0.jsonl")).unwrap();
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct LegacyInventoryReading {
        key: String,
        nodes: Option<u64>,
        sec: f64,
    }
    let error = serde_json::from_str::<LegacyInventoryReading>(structural.trim()).unwrap_err();
    assert!(error.to_string().contains("missing field `sec`"));
    let error = serde_json::from_str::<LegacyReading>(structural.trim()).unwrap_err();
    assert!(error.to_string().contains("missing field `sec`"));
    let mut expected = tree.nodes[SINGLE_LEGAL].clone();
    expected.tag = "d0_0001".into();
    assert_eq!(serde_json::from_str::<Reading>(structural.trim()).unwrap(), expected);
    let ordinary = serde_json::to_value(&answer).unwrap();
    let legacy: LegacyReading = serde_json::from_value(ordinary.clone()).unwrap();
    assert_eq!(serde_json::to_value(legacy).unwrap(), ordinary);
    let mut broken = ordinary;
    broken.as_object_mut().unwrap().remove("sec");
    assert!(serde_json::from_value::<Reading>(broken).is_err());
}

#[test]
fn single_legal_cycle_terminates_and_uses_draw_value() {
    let root = "6R1k/9/6K1p/9/9/9/9/9/7L1 w -";
    assert_eq!(legal(root), ["1a1b"]);
    let moves = ["1a1b", "3a3b", "1b1a", "3b3a"];
    let mut key = root.to_owned();
    let mut cache = BTreeMap::new();
    let s = settings();
    for (i, mv) in moves.iter().enumerate() {
        if i % 2 == 1 {
            let mut answer = reading(&key, &[(mv, 0)], &s);
            answer.multipv.truncate(1);
            cache.insert(key.clone(), answer);
        }
        key = child(&key, mv).unwrap();
    }
    assert_eq!(key, root);
    let dir = tempfile::tempdir().unwrap();
    let mut params = single_legal_tree(dir.path(), 6, 0).def;
    params.draw = 37;
    let mut tree = Tree::build(params, &[(root.into(), 1, vec![])]).unwrap();
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert!(tree.finished);
    assert_eq!(tree.nodes.len(), 4);
    assert_eq!(tree.reading_counts(), (2, 2));
    assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[root]["1a1b"], -37);
    tree.write_outputs().unwrap();
}

#[test]
fn single_legal_settle_crosses_extension_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let s = settings();
    let root = "8k/7R1/6K2/9/9/9/9/9/7L1 b -";
    let next = child(SINGLE_LEGAL, "1a1b").unwrap();
    let other = child(&child(root, "2b2c").unwrap(), "1a1b").unwrap();
    let mut params = single_legal_tree(dir.path(), 0, 2).def;
    params.extend_rounds = 0;
    params.settle_rounds = 1;
    let lines = vec![(root.into(), 1, vec!["2b1b".into()])];
    let mut tree = Tree::build(params.clone(), &lines).unwrap();
    let mut parent = reading(root, &[("2b2c", 10), ("2b1b", 0)], &s);
    parent.multipv.truncate(2);
    let mut cache = BTreeMap::from([
        (root.into(), parent),
        (other.clone(), reading(&other, &[(&legal(&other)[0], -600)], &s)),
    ]);
    assert_eq!(tree.advance(&cache).unwrap(), [(next.clone(), 2)]);
    assert_eq!(tree.settle_rounds_used, 1);
    assert_eq!(tree.nodes[SINGLE_LEGAL].forced_move.as_deref(), Some("1a1b"));
    assert_eq!(tree.level[SINGLE_LEGAL], 1);
    assert_eq!(tree.advance(&cache).unwrap(), [(next.clone(), 2)]);
    cache.insert(next.clone(), reading(&next, &[(&legal(&next)[0], 456)], &s));
    assert!(tree.advance(&cache).unwrap().is_empty());
    assert!(tree.finished);
    let mut replay = Tree::build(params, &lines).unwrap();
    assert!(replay.advance(&cache).unwrap().is_empty());
    assert_eq!(tree.edge, replay.edge);
    assert_eq!(tree.negamax(&tree.reach(&tree.edge)).unwrap()[root]["2b1b"], 456);
    assert_eq!(replay.settle_rounds_used, 1);
}

pub(super) fn skip_fixture(
    dir: &Path,
    first: i32,
    second: i32,
) -> (Tree, Journal, Settings, String) {
    let settings = settings();
    let short = settings.for_shallow(10).unwrap();
    let mut params = definition(dir, 0).params();
    params.depth = 1;
    params.opp_n = 1;
    params.own = "w".into();
    params.extra.clear();
    params.skip = Some(model::Skip {
        gap: 500,
        nodes: 10,
    });
    let mut tree = Tree::build(params, &[(ROOT.into(), 1, vec![])]).unwrap();
    tree.set_condition(&settings);
    tree.configure_skip(&settings).unwrap();
    let key = child(ROOT, "5i4i").unwrap();
    let mut journal =
        Journal::open(&dir.join("skip-journal.jsonl"), &settings.fingerprint).unwrap();
    let mut root = reading(ROOT, &[("5i4i", 0)], &settings);
    root.multipv.truncate(1);
    journal.append(root, &settings, "engine".into()).unwrap();
    let mut probe = reading(&key, &[("5a4a", first), ("5a6a", second)], &short);
    probe.tag = "serve:shallow".into();
    probe.multipv.truncate(2);
    journal.append(probe, &short, "engine".into()).unwrap();
    (tree, journal, settings, key)
}

#[test]
fn shallow_skip_boundaries_and_full_read_precedence() {
    for (first, second, stop, skip) in [
        (0, -499, 300, false),
        (0, -500, 300, true),
        (299, -201, 300, true),
        (300, -200, 300, false),
        (-299, -799, 300, true),
        (-300, -800, 300, false),
        (0, -29999, 300, false),
        (29999, 0, 30000, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut tree, journal, _, key) = skip_fixture(dir.path(), first, second);
        tree.def.stop = stop;
        let missing = tree.advance(&journal).unwrap();
        assert_eq!(
            tree.nodes.get(&key).is_some_and(|r| r.skipped.is_some()),
            skip,
            "first={first} second={second} stop={stop}"
        );
        let expected = if skip {
            child(&key, "5a4a").unwrap()
        } else {
            key
        };
        assert_eq!(missing[0].0, expected);
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    let full = reading(&key, &[("5a6a", 400)], &settings);
    journal.append(full.clone(), &settings, "engine".into()).unwrap();
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert_eq!(tree.nodes[&key], full);
}

#[test]
fn shallow_skip_root_forced_and_incomplete_probe() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    let short = settings.for_shallow(10).unwrap();
    let mut root = Tree::build(tree.def.clone(), &[(key.clone(), 1, vec![])]).unwrap();
    root.configure_skip(&settings).unwrap();
    assert_eq!(root.requested_fingerprint(&journal, &key), Some(settings.fingerprint.clone()));
    assert_eq!(root.advance(&journal).unwrap(), [(key.clone(), 0)]);
    let mut forced = Tree::build(tree.def.clone(), &[(SINGLE_LEGAL.into(), 1, vec![])]).unwrap();
    forced.configure_skip(&settings).unwrap();
    let missing = forced.advance(&journal).unwrap();
    assert_eq!(forced.nodes[SINGLE_LEGAL].forced_move.as_deref(), Some("1a1b"));
    assert_eq!(missing[0].0, child(SINGLE_LEGAL, "1a1b").unwrap());
    // 別条件の本読み候補を短い読みの代わりに使わない。
    tree.skip_condition = Some(settings.for_shallow(11).unwrap());
    assert_eq!(tree.advance(&journal).unwrap()[0].0, key);
    let mut incomplete = reading(&key, &[("5a4a", 0)], tree.skip_condition.as_ref().unwrap());
    incomplete.tag = "serve:shallow".into();
    incomplete.multipv.truncate(1);
    journal
        .append(incomplete, tree.skip_condition.as_ref().unwrap(), "engine".into())
        .unwrap();
    assert_eq!(tree.advance(&journal).unwrap()[0].0, key);
    assert_eq!(tree.requested_fingerprint(&journal, &key), Some(settings.fingerprint));
    assert_ne!(short.fingerprint, tree.skip_condition.unwrap().fingerprint);
}

#[test]
fn shallow_skip_output_propagation_game_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    tree.def.depth = 2;
    tree.game.insert(key.clone(), BTreeSet::from(["5a6a".into()]));
    for (mv, cp) in [("5a4a", 456), ("5a6a", 700)] {
        let next = child(&key, mv).unwrap();
        journal
            .append(
                reading(&next, &[(&legal(&next)[0], cp)], &settings),
                &settings,
                "engine".into(),
            )
            .unwrap();
    }
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert!(tree.finished);
    assert_eq!(tree.reading_counts(), (3, 3));
    assert!(tree.write_outputs().unwrap());
    assert_eq!(tree.edge[&key], BTreeSet::from(["5a4a".into(), "5a6a".into()]));
    assert_eq!(tree.rule[&key], BTreeSet::from(["5a4a".into()]));
    for file in ["tree.db", "tree_rule.db"] {
        let db = crate::book_db::BookDb::read(&tree.def.out.join(file)).unwrap();
        assert!(
            db.entries[&key]
                .moves
                .iter()
                .any(|m| m.move_usi.as_deref() == Some("5a4a") && m.value == -456)
        );
    }
    let raw = std::fs::read_to_string(tree.def.out.join("d1.jsonl")).unwrap();
    let value: serde_json::Value = serde_json::from_str(raw.trim()).unwrap();
    assert_eq!(value["skipped"]["gap"], 500);
    assert!(value.get("sec").is_none());
    assert!(value.get("forced_move").is_none());
    let structural: Reading = serde_json::from_str(raw.trim()).unwrap();
    assert!(structural.validate(&settings).is_err());
    let table = std::fs::read_to_string(tree.def.out.join("node_moves.tsv")).unwrap();
    let known = tree.nodes.keys().cloned().collect();
    let parsed = register::parse_node_moves(&table, 0, Some(&known)).unwrap();
    assert_eq!(parsed[&key].nodes, 0);
    assert!(parsed[&key].moves.iter().all(|m| m.value_kind.starts_with("tree:")));
    assert!(parsed[&key].moves.iter().any(|m| m.value == -456));
    let mut replay = Tree::build(tree.def.clone(), &[(ROOT.into(), 1, vec![])]).unwrap();
    replay.configure_skip(&settings).unwrap();
    replay.game = tree.game.clone();
    assert!(replay.advance(&journal).unwrap().is_empty());
    assert_eq!(tree.nodes, replay.nodes);
    assert_eq!(tree.edge, replay.edge);
}

#[test]
fn shallow_skip_simulation_shares_journal_and_replays_tree_overrides() -> anyhow::Result<()> {
    use super::simulation::{PrefetchOptions, Timing, load_samples, simulate, simulate_prefetch};
    use super::targets::{CHECKPOINT, Checkpoint, Defaults, QUEUE, STATUS_FILE, StatusFile};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    let dir = tempfile::tempdir()?;
    let state = dir.path();
    let (fixture, mut journal, settings, key) = skip_fixture(state, 0, -500);
    let end = child(&key, "5a4a")?;
    journal.append(
        reading(&end, &[(&legal(&end)[0], 456)], &settings),
        &settings,
        "engine".into(),
    )?;

    let defaults = Defaults {
        skip: fixture.def.skip,
        multipv: settings.multipv,
        nodes: settings.nodes,
        opp_n: 1,
        stop: 300,
        rounds: 0,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        draw: 17,
    };
    let ids = ["skip-a", "skip-b", "full"];
    let mut queue = Vec::new();
    for (id, root, depth) in [
        (ids[0], ROOT, 1),
        (ids[1], ROOT, 1),
        (ids[2], key.as_str(), 0),
    ] {
        serde_json::to_writer(
            &mut queue,
            &serde_json::json!({
                "id": id, "root": format!("sfen {root} 1"), "own": "w", "depth": depth,
            }),
        )?;
        queue.push(b'\n');
    }
    let checkpoint = Checkpoint::new(state.join("trees"), settings.fingerprint.clone());
    let (checkpoint, trees) = checkpoint.apply(&queue, &defaults, &Sha256::new(), &[]);
    assert_eq!(trees.len(), ids.len(), "{:?}", checkpoint.rejected);
    for (_, mut tree) in trees.into_iter().filter(|(index, _)| *index < 2) {
        tree.set_condition(&settings);
        tree.configure_skip(&settings)?;
        assert!(tree.advance(&journal)?.is_empty());
        assert!(tree.nodes[&key].skipped.is_some());
        tree.write_outputs()?;
    }

    // 後から台帳に本読みが入り、先に完成した木だけが短い読みの接続を使う。
    let full = reading(&key, &[("5a6a", 400)], &settings);
    journal.append(full.clone(), &settings, "engine".into())?;

    let mut status = StatusFile::resuming("simulation", &checkpoint);
    for target in &mut status.targets {
        target.state = "DONE".into();
    }
    std::fs::write(state.join(QUEUE), queue)?;
    std::fs::write(state.join(CHECKPOINT), serde_json::to_vec(&checkpoint)?)?;
    std::fs::write(state.join(STATUS_FILE), serde_json::to_vec(&status)?)?;
    let journal_path = state.join("skip-journal.jsonl");
    let input = state.join("samples.tsv");
    let tsv: String = ids
        .iter()
        .map(|id| format!("{}\t{}\t{id}\n", state.display(), journal_path.display()))
        .collect();
    std::fs::write(&input, tsv)?;

    let samples = load_samples(&input)?;
    assert_eq!(samples.len(), ids.len());
    for sample in &samples {
        assert!(Arc::ptr_eq(&samples[0].answers, &sample.answers));
        assert_eq!(sample.answers[&key], full);
    }
    for sample in &samples[..2] {
        assert_eq!(sample.requested, BTreeSet::from([ROOT.into(), end.clone()]));
    }
    assert_eq!(samples[2].requested, BTreeSet::from([key.clone()]));

    let selected = samples.iter().collect::<Vec<_>>();
    let result = simulate(&selected, 1, Timing::Maximum)?;
    assert_eq!(result.count, 3);
    assert!((result.elapsed - 0.3).abs() < 1e-9);
    let prefetched = simulate_prefetch(&selected, 1, PrefetchOptions::default())?;
    assert_eq!(prefetched.wait_count, 3);
    assert_eq!(prefetched.trees_done, result.elapsed);
    for (tree, prefetched) in result.trees.iter().zip(&prefetched.trees) {
        assert_eq!(tree.nodes, prefetched.nodes);
        assert_eq!(tree.edge, prefetched.edge);
    }
    for tree in &result.trees[..2] {
        assert_eq!(tree.nodes[&key].structural_move(), Some("5a4a"));
        assert!(tree.nodes.contains_key(&end));
    }
    assert_eq!(result.trees[2].nodes[&key], full);
    Ok(())
}

#[test]
fn shallow_skip_keeps_declaration_positions_for_engine() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, mut journal, settings, _) = skip_fixture(dir.path(), 0, -500);
    let key = "3K5/9/9/9/9/9/9/9/4k4 b -";
    let pos = crate::book_db::position_from_sfen(&format!("{key} 1")).unwrap();
    assert_ne!(
        pos.declaration_win(rshogi_core::types::EnteringKingRule::TryRule),
        rshogi_core::types::Move::NONE
    );
    let moves = legal(key);
    let short = tree.skip_condition.as_ref().unwrap();
    let mut probe = reading(key, &[(&moves[0], 0), (&moves[1], -500)], short);
    probe.tag = "serve:shallow".into();
    probe.multipv.truncate(2);
    journal.append(probe, short, "engine".into()).unwrap();
    assert!(tree.skipped(&journal, key).is_none());
    assert_eq!(tree.requested_fingerprint(&journal, key), Some(settings.fingerprint));
}

#[test]
fn shallow_skip_speculation_does_not_request_full_for_qualified_probe() {
    use super::journal::Readings;
    for gap in [499, 500] {
        let dir = tempfile::tempdir().unwrap();
        let (tree, journal, settings, key) = skip_fixture(dir.path(), 0, -gap);
        let short = tree.skip_condition.as_ref().unwrap();
        let mut cache =
            Journal::open(&dir.path().join("short-only.jsonl"), &settings.fingerprint).unwrap();
        cache
            .append(
                journal.shallow(&key, &short.fingerprint).unwrap().clone(),
                short,
                "engine".into(),
            )
            .unwrap();
        let tops = BTreeMap::from([(ROOT.into(), (vec!["5i4i".into()], 0, 3))]);
        let candidates = tree.speculate(&tops, &cache, 100);
        assert_eq!(candidates.iter().any(|c| c.key == key), gap == 499);
    }
}

#[test]
fn shallow_skip_rejects_deteriorated_child_and_uses_full_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    let next = child(&key, "5a4a").unwrap();
    journal
        .append(
            reading(&next, &[(&legal(&next)[0], 501)], &settings),
            &settings,
            "engine".into(),
        )
        .unwrap();
    assert_eq!(tree.advance(&journal).unwrap(), vec![(key.clone(), 1)]);
    assert!(tree.skipped(&journal, &key).is_none());
    assert_eq!(tree.requested_fingerprint(&journal, &key), Some(settings.fingerprint.clone()));
    journal
        .append(reading(&key, &[("5a6a", 0)], &settings), &settings, "engine".into())
        .unwrap();
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert!(tree.nodes[&key].skipped.is_none());
}

#[test]
fn shallow_skip_extension_does_not_add_game() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    tree.game.insert(key.clone(), BTreeSet::from(["5a6a".into()]));
    let next = child(&key, "5a4a").unwrap();
    journal
        .append(
            reading(&next, &[(&legal(&next)[0], 500)], &settings),
            &settings,
            "engine".into(),
        )
        .unwrap();
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert_eq!(tree.edge[&key], BTreeSet::from(["5a4a".into()]));
    journal
        .append(reading(&key, &[("5a6a", 0)], &settings), &settings, "engine".into())
        .unwrap();
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert!(tree.nodes[&key].skipped.is_none());
}

#[test]
fn shallow_skip_without_skip_is_missing_and_fallback_preserves_full_reads() {
    use super::journal::Readings;
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    assert!(journal.get(&key).is_none());
    assert!(
        journal
            .get_preferred(&key, Some(&tree.skip_condition.as_ref().unwrap().fingerprint))
            .is_none()
    );
    assert_eq!(journal.durations.len(), 1);
    tree.def.skip = None;
    assert_eq!(tree.advance(&journal).unwrap(), vec![(key.clone(), 1)]);
    let other = settings.with_overrides(3, settings.nodes + 1).unwrap();
    journal
        .append(reading(&key, &[("5a6a", 0)], &other), &other, "engine".into())
        .unwrap();
    tree.def.skip = Some(model::Skip {
        gap: 500,
        nodes: 10,
    });
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert!(tree.nodes[&key].skipped.is_none());
}

#[test]
fn shallow_skip_full_speculation_accepts_existing_probe() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tree, journal, settings, key) = skip_fixture(dir.path(), 0, -499);
    tree.def.depth = 3;
    tree.advance(&journal).unwrap();
    let tops = BTreeMap::from([(key.clone(), (vec!["5a4a".into()], 0, settings.multipv))]);
    assert!(
        tree.speculate(&tops, &journal, 100)
            .iter()
            .any(|c| c.key == child(&key, "5a4a").unwrap())
    );
}

#[test]
fn shallow_and_full_identical_limits_survive_append_import_and_reload() {
    use super::journal::Readings;
    for imported in [false, true] {
        for different_values in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let full = settings().with_overrides(2, 10).unwrap();
            let short = full.for_shallow(10).unwrap();
            assert_ne!(full.fingerprint, short.fingerprint);
            let mut probe = reading(ROOT, &[("5i4i", 0), ("5i6i", -500)], &short);
            probe.multipv.truncate(2);
            probe.tag = "serve:shallow".into();
            let mut main = probe.clone();
            main.tag = "serve".into();
            if different_values {
                main.multipv[0].cp = 100;
            }
            let path = dir.path().join("journal.jsonl");
            let mut journal = Journal::open(&path, &full.fingerprint).unwrap();
            journal.append(probe.clone(), &short, "engine".into()).unwrap();
            let mut params = definition(dir.path(), 0).params();
            params.depth = 0;
            params.extend = 0;
            params.extra.clear();
            let mut tree = Tree::build(params, &[(ROOT.into(), 1, vec![])]).unwrap();
            tree.set_condition(&full);
            tree.def.skip = Some(model::Skip {
                gap: 500,
                nodes: 10,
            });
            tree.configure_skip(&full).unwrap();
            assert_eq!(tree.skip_condition.as_ref().unwrap().fingerprint, short.fingerprint);
            tree.def.skip = None;
            assert_eq!(tree.advance(&journal).unwrap(), [(ROOT.into(), 0)]);
            if imported {
                let state = dir.path().join("state");
                let mut inbox = super::live_import::Inbox::new(&state).unwrap();
                import_file(&state.join("import/01.jsonl"), &full, &[main.clone()]);
                assert!(drain_import(&mut inbox, &mut journal).is_empty());
                assert_eq!(inbox.status()["counts"]["appended"], 1);
            } else {
                journal.append(main.clone(), &full, "engine".into()).unwrap();
            }
            assert!(tree.advance(&journal).unwrap().is_empty());
            assert!(tree.finished && !tree.failed);
            assert!(tree.advance(&journal).unwrap().is_empty());
            assert_eq!(journal.get(ROOT), Some(&main));
            assert_eq!(journal.shallow(ROOT, &short.fingerprint), Some(&probe));
            drop(journal);
            let journal = Journal::open(&path, &full.fingerprint).unwrap();
            assert_eq!(journal.get(ROOT), Some(&main));
            assert_eq!(journal.shallow(ROOT, &short.fingerprint), Some(&probe));
        }
    }
}

#[test]
fn shallow_skip_settle_expands_forced_game_in_extension() {
    let dir = tempfile::tempdir().unwrap();
    let (base, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
    let mut params = base.def;
    params.extend = 2;
    params.extend_rounds = 0;
    params.settle_rounds = 3;
    let games = vec![(ROOT.into(), 1, vec!["5i4i".into(), "5a6a".into()])];
    let mut tree = Tree::build(params.clone(), &games).unwrap();
    tree.configure_skip(&settings).unwrap();
    let next = child(&key, "5a4a").unwrap();
    journal
        .append(
            reading(&next, &[(&legal(&next)[0], 300)], &settings),
            &settings,
            "engine".into(),
        )
        .unwrap();
    let forced = child(&key, "5a6a").unwrap();
    assert_eq!(tree.advance(&journal).unwrap(), [(forced.clone(), 2)]);
    assert_eq!(tree.settle_rounds_used, 1);
    assert!(tree.nodes[&key].skipped.is_some());
    assert_eq!(tree.edge[&key], BTreeSet::from(["5a4a".into(), "5a6a".into()]));
    assert_eq!(tree.advance(&journal).unwrap(), [(forced.clone(), 2)]);
    journal
        .append(
            reading(&forced, &[(&legal(&forced)[0], 300)], &settings),
            &settings,
            "engine".into(),
        )
        .unwrap();
    assert!(tree.advance(&journal).unwrap().is_empty());
    assert!(tree.finished && !tree.failed);
    assert_eq!(tree.settle_rounds_used, 1);
    assert!(super::lines::unsettled(&tree).unwrap().is_empty());
    let mut replay = Tree::build(params, &games).unwrap();
    replay.configure_skip(&settings).unwrap();
    assert!(replay.advance(&journal).unwrap().is_empty());
    assert_eq!(replay.edge, tree.edge);
}
