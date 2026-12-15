use super::*;

thread_local! {
    pub(super) static OPENING_DRAW: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
    pub(super) static ELAPSED: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

struct Constant {
    value: f32,
    fail: bool,
}
impl Evaluator for Constant {
    fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
        Some(rshogi_dl::InputFormat::Basic)
    }

    fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
        anyhow::ensure!(!self.fail, "evaluation failed");
        logits.fill(0.0);
        Ok(self.value)
    }
}

fn root() -> (Position, History) {
    let mut pos = Position::new();
    pos.set_hirate();
    let history = History::new(&pos);
    (pos, history)
}

fn run_generation(
    search: &mut Search,
    pos: &mut Position,
    history: &mut History,
    generation: u64,
    visits: u64,
) -> Result<SearchResult> {
    search.reuse_for_next_run(generation);
    search.run(
        pos,
        history,
        &mut Hashed { capacity: Some(4) },
        Limits { visits, time: None },
        &AtomicBool::new(false),
    )
}

#[test]
fn unvisited_legal_reply_competes_by_puct_after_the_first_visit() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            root_forced_visits_coeff: 1.0,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_sfen("k8/9/9/9/9/9/2b6/9/K8 b - 1")?;
        let mut history = History::new(&pos);
        run_generation(&mut search, &mut pos, &mut history, 0, 1)?;
        assert_eq!(search.nodes[0].edge_count, 2);
        search.edges[0].prior = 0.9999;
        search.edges[1].prior = 0.0001;
        for visits in [1, 2] {
            run_generation(&mut search, &mut pos, &mut history, 0, 1)?;
            assert_eq!((search.edges[0].visits, search.edges[1].visits), (visits, 0));
        }
    }
    Ok(())
}

#[test]
fn prior_boost_deductions_follow_the_retained_root() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            root_prior_boost_permille: 200,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
        let votes = search.root_policy_visits();
        assert_ne!(votes, search.root_move_visits().collect::<Vec<_>>());
        run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!(votes, search.root_policy_visits());
        let mv = result.pv[0];
        pos.do_move(mv, pos.gives_check(mv));
        history.push(&pos);
        run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert!(search.inherited_visits > 0);
        assert_eq!(search.root_policy_visits(), search.root_move_visits().collect::<Vec<_>>());
        assert!(search.root_prior_boost.as_ref().unwrap().extra_visits.iter().all(|&n| n == 0));
    }
    Ok(())
}

#[test]
fn prior_sort_preserves_equal_prior_order_and_remaps_the_touched_prefix() -> Result<()> {
    let mut search = Search::new(Config {
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    search.push_node();
    let moves = ["7g7f", "2g2f", "5g5f", "8g8f"].map(|text| Move::from_usi(text).unwrap());
    for (mv, prior) in moves.into_iter().zip([0.1, 0.4, 0.4, 0.1]) {
        search.edges.push(Edge {
            mv,
            prior,
            child: None,
            visits: 0,
            value_sum: 0.0,
        });
    }
    search.nodes[0].edge_count = moves.len();
    for offset in 0..2 {
        search.edges[offset].child = Some(search.nodes.len());
        search.push_node();
        search.nodes[0].touch(offset);
    }
    search.sort_edges_by_prior(0);
    assert_eq!(
        search.edges.iter().map(|edge| edge.mv).collect::<Vec<_>>(),
        [moves[1], moves[2], moves[0], moves[3]]
    );
    assert_eq!(search.nodes[0].touched_end, 3);
    Ok(())
}

#[test]
fn dirichlet_weight_mixes_normalized_noise_at_concentration_limits() -> Result<()> {
    let priors = |weight, concentration| -> Result<Vec<f32>> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            root_dirichlet_weight: weight,
            root_dirichlet_total_concentration: concentration,
            ..Config::default()
        })?;
        search.seed_root_dirichlet_noise(23);
        let (mut pos, mut history) = root();
        run_generation(&mut search, &mut pos, &mut history, 0, 1)?;
        let mut priors: Vec<_> =
            search.root_move_diagnostics().map(|(mv, p, _, _)| (mv, p)).collect();
        priors.sort_unstable_by_key(|(mv, _)| mv.raw());
        Ok(priors.into_iter().map(|(_, p)| p).collect())
    };
    let base = priors(0.0, 10.83)?;
    let mut samples = Vec::new();
    for concentration in [0.001, 10.83, 10000.0] {
        let noise = priors(1.0, concentration)?;
        assert!((noise.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        let mixed = priors(0.25, concentration)?;
        for ((p, n), actual) in base.iter().zip(&noise).zip(mixed) {
            assert!((actual - (0.75 * p + 0.25 * n)).abs() < 1e-7);
        }
        samples.push(noise);
    }
    assert!(samples.windows(2).all(|pair| pair[0] != pair[1]));
    Ok(())
}

#[test]
fn dirichlet_noise_follows_the_root_in_scalar_and_batch_search() -> Result<()> {
    let priors = |search: &Search, node: Node| {
        search.edges[node.first_edge..node.first_edge + node.edge_count]
            .iter()
            .map(|edge| edge.prior)
            .collect::<Vec<_>>()
    };
    let mut first_priors = None;
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            root_dirichlet_weight: 0.25,
            ..Config::default()
        })?;
        search.seed_root_dirichlet_noise(17);
        let (mut pos, mut history) = root();
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
        let original = priors(&search, search.nodes[0]);
        assert!((original.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert_eq!(first_priors.get_or_insert_with(|| original.clone()), &original);
        run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!(priors(&search, search.nodes[0]), original);

        let mv = result.pv[0];
        let child = search.nodes[search.child_after(0, mv).unwrap()];
        let before = priors(&search, child);
        pos.do_move(mv, pos.gives_check(mv));
        history.push(&pos);
        run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        let mixed = priors(&search, search.nodes[0]);
        assert_eq!(mixed.len(), before.len());
        assert_ne!(mixed, before);
        assert!((mixed.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(mixed.iter().zip(before).all(|(&p, base)| p >= 0.75 * base));
    }
    Ok(())
}

#[test]
fn played_subtree_preserves_statistics_and_counts_only_new_work() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            outcome_bounds: true,
            immediate_cache_hits: true,
            immediate_known_leaves: true,
            stdev_scale: 0.2,
            fpu_mode: FpuMode::Cumulative,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        let first = run_generation(&mut search, &mut pos, &mut history, 0, 400)?;
        assert_eq!(first.visits, 400);
        assert!(first.pv.len() >= 2);
        let mut index = 0;
        for &mv in &first.pv[..2] {
            let node = &search.nodes[index];
            index = search.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .find(|edge| edge.mv == mv)
                .unwrap()
                .child
                .unwrap();
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
        }
        let node = search.nodes[index];
        assert!(node.visits > 0);
        search.proofs.as_mut().unwrap()[index].lower = 0;
        search.proofs.as_mut().unwrap()[index].distance = 7;
        let priors = search.selected_prior.as_ref().unwrap()[index];
        let squares = search.centered_squares.as_ref().unwrap()[index];
        let children = |search: &Search, node: Node| {
            search.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .map(|e| {
                    (
                        e.mv,
                        e.visits,
                        e.prior,
                        e.value_sum,
                        e.child.map(|c| (search.nodes[c].visits, search.nodes[c].value_sum)),
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected = children(&search, node);
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!((result.visits, result.evaluations), (0, 0));
        assert!(result.hashfull < first.hashfull);
        assert_eq!(search.nodes[0].visits, node.visits);
        assert_eq!(search.nodes[0].touched_end, node.touched_end);
        assert_eq!(search.nodes[0].value_sum, node.value_sum);
        let proofs = search.proofs.as_ref().unwrap();
        assert_eq!(proofs.len(), search.nodes.len());
        assert_eq!((proofs[0].lower, proofs[0].upper, proofs[0].distance), (0, 1, 7));
        assert_eq!(search.selected_prior.as_ref().unwrap()[0], priors);
        assert_eq!(search.centered_squares.as_ref().unwrap()[0], squares);
        assert_eq!(children(&search, search.nodes[0]), expected);
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 11)?;
        assert_eq!(result.visits, 11);
        assert_eq!(search.nodes[0].visits, node.visits + 11);
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 10_000)?;
        assert!(result.memory_full && result.hashfull <= 1000 && result.visits < 10_000);
        assert!(search.nodes.len() <= search.node_limit && search.edges.len() <= search.edge_limit);
        run_generation(&mut search, &mut pos, &mut history, 1, 0)?;
        let proofs = search.proofs.as_ref().unwrap();
        assert_eq!(proofs.len(), 1);
        assert_eq!((proofs[0].lower, proofs[0].upper, proofs[0].distance), (-1, 1, 0));
    }
    Ok(())
}

#[test]
fn expired_go_budget_skips_compaction_and_inference() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            ..Default::default()
        })?;
        let (mut pos, mut history) = root();
        let first = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
        play(&mut pos, &mut history, &first.best_move.to_usi());
        search.reuse_for_next_run(0);
        search.start_next_run_at(Instant::now() - Duration::from_secs(1));
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Hashed { capacity: Some(4) },
            Limits {
                visits: 128,
                time: Some(Duration::from_millis(1)),
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!((search.inherited_visits, result.visits, result.evaluations), (0, 0, 0));
        assert!(search.reuse_diagnostics().contains("discard_time=1"));
        assert_eq!(run_generation(&mut search, &mut pos, &mut history, 0, 8)?.visits, 8);
    }
    Ok(())
}

#[test]
fn compaction_leaves_time_to_search_and_observes_stop_without_a_deadline() -> Result<()> {
    for (move_path_subtree_reuse, batch_size) in [(false, 1), (false, 4), (true, 1), (true, 4)] {
        for stopped in [false, true] {
            let mut search = Search::new(Config {
                batch_size,
                move_path_subtree_reuse,
                ..Default::default()
            })?;
            let (mut pos, mut history) = root();
            let first = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
            play(&mut pos, &mut history, &first.best_move.to_usi());
            search.reuse_for_next_run(0);
            ELAPSED.set(Some(Duration::from_millis(6)));
            let result = search.run(
                &mut pos,
                &mut history,
                &mut Hashed { capacity: Some(4) },
                Limits {
                    visits: 4,
                    time: (!stopped).then_some(Duration::from_millis(10)),
                },
                &AtomicBool::new(stopped),
            );
            ELAPSED.set(None);
            let result = result?;
            assert_eq!(search.inherited_visits, 0);
            assert_eq!(result.visits, if stopped { 0 } else { 4 });
            let reason = if stopped {
                "discard_stop=1"
            } else {
                "discard_time=1"
            };
            assert!(search.reuse_diagnostics().contains(reason));
        }
    }
    Ok(())
}

#[test]
fn run_without_generation_neither_inherits_nor_passes_on_the_tree() -> Result<()> {
    let mut search = Search::new(Config::default())?;
    let (mut pos, mut history) = root();
    run_generation(&mut search, &mut pos, &mut history, 0, 32)?;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Hashed { capacity: None },
        Limits {
            visits: 4,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!((result.visits, search.nodes[0].visits), (4, 4));
    run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
    assert_eq!(search.nodes[0].visits, 0);
    Ok(())
}

#[test]
fn retained_tree_must_leave_half_of_each_arena_free() -> Result<()> {
    for nodes in [false, true] {
        for excess in [false, true] {
            let mut search = Search::new(Config::default())?;
            let (mut pos, mut history) = root();
            let first = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
            if nodes {
                search.node_limit = 2 * search.nodes.len() - usize::from(excess);
            } else {
                search.edge_limit = 2 * search.edges.len() - usize::from(excess);
            }
            let result = run_generation(&mut search, &mut pos, &mut history, 0, 4)?;
            assert_eq!(search.inherited_visits, if excess { 0 } else { first.visits });
            assert_eq!(result.visits, 4);
            assert!(!result.memory_full);
        }
    }
    Ok(())
}

#[test]
fn batch_ponderhit_continues_at_root_and_multipv_reports_only_new_visits() -> Result<()> {
    let mut search = Search::new(Config {
        batch_size: 4,
        reuse_subtree_max_nodes: 1,
        ..Default::default()
    })?;
    search.set_variation_count(4);
    let (mut pos, mut history) = root();
    let first = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
    search.continue_ponder_at_root(0);
    let hit = run_generation(&mut search, &mut pos, &mut history, 0, 8)?;
    assert_eq!((hit.visits, search.inherited_visits), (8, first.visits));
    assert_eq!(search.root_move_stats().map(|s| s.new_visits).sum::<u64>(), 8);
    search.continue_ponder_at_root(0);
    let idle = run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
    assert_eq!(idle.best_move, hit.best_move);
    assert!(idle.variations.iter().all(|(s, _)| s.visits > 0 && s.new_visits == 0));
    Ok(())
}

#[test]
fn root_visit_limit_combines_with_new_visits_in_serial_and_shared_search() -> Result<()> {
    fn check(mut search: Search, mut evaluator: impl Evaluator) -> Result<()> {
        let (mut pos, mut history) = root();
        let stop = AtomicBool::new(false);
        let mut run = |search: &mut Search, visits| {
            search.run(&mut pos, &mut history, &mut evaluator, Limits { visits, time: None }, &stop)
        };
        search.reuse_for_next_run(1);
        let initial = run(&mut search, 64)?;
        assert_eq!(initial.visits, 64);
        assert!(!initial.pv.is_empty());

        for limit in [0, 63, 64] {
            search.continue_ponder_at_root(1);
            search.set_next_run_root_visit_limit(limit);
            let result = run(&mut search, 7)?;
            assert_eq!(search.inherited_visits, 64);
            assert_eq!(search.view().root_node().visits, 64);
            assert_eq!((result.visits, result.evaluations), (0, 0));
            assert_eq!((result.best_move, &result.pv), (initial.best_move, &initial.pv));
        }

        search.continue_ponder_at_root(1);
        assert_eq!(run(&mut search, 4)?.visits, 4);

        search.continue_ponder_at_root(1);
        search.set_ponder_deadline(Arc::new(OnceLock::new()));
        search.set_next_run_root_visit_limit(72);
        assert_eq!(run(&mut search, 7)?.visits, 4);
        assert_eq!(search.view().root_node().visits, 72);

        search.continue_ponder_at_root(1);
        search.set_next_run_root_visit_limit(100);
        assert_eq!(run(&mut search, 3)?.visits, 3);
        assert_eq!(search.view().root_node().visits, 75);

        search.continue_ponder_at_root(1);
        search.set_next_run_root_visit_limit(77);
        assert_eq!(run(&mut search, u64::MAX)?.visits, 2);
        assert_eq!(search.view().root_node().visits, 77);
        Ok(())
    }

    for batch_size in [1, 4] {
        check(
            Search::new(Config {
                batch_size,
                tree_memory_mb: 1,
                ..Config::default()
            })?,
            Hashed { capacity: Some(4) },
        )?;
    }
    for (threads, worker_batches) in [(1, 2), (2, 1), (2, 2)] {
        let slots =
            rshogi_dl::inference::InferenceSlots::new(2, || Ok(Hashed { capacity: Some(4) }))?;
        check(
            Search::new(Config {
                threads,
                worker_batches,
                batch_size: 4,
                tree_memory_mb: 1,
                discard_pending_leaf_collisions: true,
                ..Config::default()
            })?,
            slots,
        )?;
    }
    Ok(())
}

#[test]
fn reuse_inherits_visits_when_a_history_window_repetition_remains_in_the_subtree() -> Result<()> {
    for move_path_subtree_reuse in [false, true] {
        let mut search = Search::new(Config {
            move_path_subtree_reuse,
            history_window_repetition: true,
            outgoing_visit_stats: true,
            fpu_mode: FpuMode::Cumulative,
            stdev_scale: 0.1,
            leaf_mate_plies: 1,
            prefer_mate_distance: true,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        for mv in ["5i6i", "5a6a"] {
            play(&mut pos, &mut history, mv);
        }
        let mut evaluator = batched_constant(None);
        let played = pos.to_move(Move::from_usi("6i5i").unwrap()).unwrap();
        evaluator.preferred.push(make_move_label(played, Color::Black));
        let mut following = pos.clone();
        following.do_move(played, false);
        let repeated = following.to_move(Move::from_usi("6a5a").unwrap()).unwrap();
        evaluator.preferred.push(make_move_label(repeated, Color::White));
        let stop = AtomicBool::new(false);
        search.reuse_for_next_run(0);
        search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 16,
                time: None,
            },
            &stop,
        )?;
        let child = search.child_after(0, played).unwrap();
        let leaf = search.child_after(child, repeated).unwrap();
        let inherited = search.nodes[child].visits;
        let prior = search.selected_prior.as_ref().unwrap()[child];
        assert!(inherited > 0 && prior > 0.0);
        assert_eq!(search.nodes[leaf].outcome, Some(Outcome::Draw));
        play(&mut pos, &mut history, "6i5i");
        let result = run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!((result.visits, search.inherited_visits), (0, inherited));
        assert_eq!(search.selected_prior.as_ref().unwrap()[0], prior);
        let leaf = search.child_after(0, repeated).unwrap();
        assert_eq!(search.nodes[leaf].outcome, Some(Outcome::Draw));
        search.centered_squares.as_mut().unwrap()[leaf] = 0.25;
        search.selected_prior.as_mut().unwrap()[leaf] = 0.5;
        search.proofs.as_mut().unwrap()[leaf].distance = 3;
        search.leaf_mate.as_mut().unwrap().records[leaf] = mate::Record::NoMate;

        play(&mut pos, &mut history, "6a5a");
        let fresh = run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!(fresh.outcome, None);
        assert_eq!(search.inherited_visits, 0);
        assert_eq!(search.centered_squares.as_ref().unwrap(), &[0.0]);
        assert_eq!(search.selected_prior.as_ref().unwrap(), &[0.0]);
        let proof = search.proofs.as_ref().unwrap()[0];
        assert_eq!((proof.lower, proof.upper, proof.distance), (-1, 1, 0));
        assert!(matches!(
            search.leaf_mate.as_ref().unwrap().records.as_slice(),
            [mate::Record::Unsearched]
        ));
    }
    Ok(())
}

#[test]
fn reuse_rechecks_try_win_when_a_child_was_closed_by_the_move_limit() -> Result<()> {
    for (move_path_subtree_reuse, batch_size) in [(false, 1), (true, 4)] {
        let config = Config {
            move_path_subtree_reuse,
            batch_size,
            history_window_repetition: true,
            max_game_ply: 11,
            entering_king_rule: EnteringKingRule::TryRule,
            ..Config::default()
        };
        let mut search = Search::new(config.clone())?;
        let mut pos = Position::new();
        pos.set_sfen("5K3/9/9/9/9/9/9/9/4k4 w - 11")?;
        let mut history = History::new(&pos);
        let mv = pos.to_move(Move::from_usi("5i4i").unwrap()).unwrap();
        let mut evaluator = batched_constant(Some(batch_size));
        evaluator.preferred.push(make_move_label(mv, pos.side_to_move()));
        search.reuse_for_next_run(0);
        search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 50,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        let child = search.child_after(0, mv).unwrap();
        assert_eq!(search.nodes[child].outcome, Some(Outcome::Draw));
        assert!(search.nodes[child].visits > 0);

        play(&mut pos, &mut history, "5i4i");
        let reused = run_generation(&mut search, &mut pos, &mut history, 0, 50)?;
        let fresh = run_generation(&mut Search::new(config)?, &mut pos, &mut history, 0, 50)?;
        assert_eq!(search.inherited_visits, 0);
        assert_eq!(reused.outcome, Some(Outcome::Win));
        assert_eq!(reused.best_move.to_usi(), "4a5a");
        assert_eq!((reused.outcome, reused.best_move), (fresh.outcome, fresh.best_move));
    }
    Ok(())
}

#[test]
fn move_path_reuse_retains_past_half_capacity_and_drops_a_full_tree() -> Result<()> {
    let mut search = Search::new(Config {
        move_path_subtree_reuse: true,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    let (mut pos, mut history) = root();
    let first = run_generation(&mut search, &mut pos, &mut history, 0, 64)?;
    let edge_limit = search.edge_limit;
    search.edge_limit = search.edges.len() + 1;
    let full = run_generation(&mut search, &mut pos, &mut history, 0, 4)?;
    assert_eq!(search.inherited_visits, first.visits);
    assert!(full.memory_full);
    assert!(full.visits < 4);
    assert!(search.edges.len() <= search.edge_limit);
    search.edge_limit = edge_limit;
    let fresh = run_generation(&mut search, &mut pos, &mut history, 0, 4)?;
    assert_eq!(search.inherited_visits, 0);
    assert_eq!(fresh.visits, 4);
    Ok(())
}

#[test]
fn move_path_reuse_rejects_a_different_starting_ply_in_the_same_generation() -> Result<()> {
    let mut search = Search::new(Config {
        move_path_subtree_reuse: true,
        max_game_ply: 11,
        ..Config::default()
    })?;
    let (mut pos, mut history) = root();
    assert_eq!(run_generation(&mut search, &mut pos, &mut history, 0, 8)?.visits, 8);
    let sfen = pos.to_sfen();
    pos.set_sfen(&format!("{} 12", sfen.rsplit_once(' ').unwrap().0))?;
    let mut history = History::new(&pos);
    let result = run_generation(&mut search, &mut pos, &mut history, 0, 4)?;
    assert_eq!(result.outcome, Some(Outcome::Draw));
    assert_eq!(search.inherited_visits, 0);
    assert!(search.reuse_diagnostics().contains("discard_history=1"));
    Ok(())
}

#[test]
fn ponderhit_deadline_can_interrupt_untimed_tree_preparation() -> Result<()> {
    let mut search = Search::new(Config::default())?;
    let (mut pos, mut history) = root();
    let first = run_generation(&mut search, &mut pos, &mut history, 0, 128)?;
    play(&mut pos, &mut history, &first.best_move.to_usi());
    search.set_ponder_deadline(Arc::new(OnceLock::from(Some(Instant::now()))));
    run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
    assert_eq!(search.inherited_visits, 0);
    assert!(search.reuse_diagnostics().contains("discard_time=1"));
    Ok(())
}

#[test]
fn changed_generation_divergent_history_and_repetition_options_start_empty() -> Result<()> {
    for config in [
        Config {
            twofold_repetition: true,
            ..Config::default()
        },
        Config {
            draw_value_mode: DrawValueMode::Mover,
            ..Config::default()
        },
        Config {
            hand_repetition: HandRepetitionMode::Proven,
            ..Config::default()
        },
    ] {
        let (mut pos, mut history) = root();
        let mut search = Search::new(config)?;
        run_generation(&mut search, &mut pos, &mut history, 0, 16)?;
        run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
        assert_eq!(search.nodes[0].visits, 0);
    }
    let mut search = Search::new(Config::default())?;
    let (mut pos, mut history) = root();
    run_generation(&mut search, &mut pos, &mut history, 0, 32)?;
    run_generation(&mut search, &mut pos, &mut history, 1, 1)?;
    assert_eq!(search.nodes[0].visits, 1);
    play(&mut pos, &mut history, "7g7f");
    run_generation(&mut search, &mut pos, &mut history, 1, 32)?;
    assert_eq!(search.inherited_visits, 0);
    let (mut pos, mut history) = root();
    play(&mut pos, &mut history, "2g2f");
    run_generation(&mut search, &mut pos, &mut history, 1, 32)?;
    assert_eq!(search.inherited_visits, 0);
    let (mut pos, mut history) = root();
    run_generation(&mut search, &mut pos, &mut history, 1, 32)?;
    assert_eq!(search.inherited_visits, 0);
    let sfen = pos.to_sfen();
    pos.set_sfen(&format!("{} 3", sfen.rsplit_once(' ').unwrap().0))?;
    let mut history = History::new(&pos);
    run_generation(&mut search, &mut pos, &mut history, 1, 0)?;
    assert_eq!(search.nodes[0].visits, 0);
    Ok(())
}

#[test]
fn repetition_proof_in_retained_branch_forces_fresh_root() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        for mv in ["5i6i", "5a6a", "6i5i", "6a5a"].into_iter().cycle().take(10) {
            play(&mut pos, &mut history, mv);
        }
        let mut evaluator = batched_constant(Some(4));
        let mut replay = pos.clone();
        for text in ["6i5i", "6a5a"] {
            let mv = replay.to_move(Move::from_usi(text).unwrap()).unwrap();
            evaluator.preferred.push(make_move_label(mv, replay.side_to_move()));
            replay.do_move(mv, replay.gives_check(mv));
        }
        search.reuse_for_next_run(0);
        search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 32,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert!(search.nodes.iter().any(|n| {
            n.terminal_scope == TerminalScope::GameRepetition && n.outcome == Some(Outcome::Draw)
        }));
        play(&mut pos, &mut history, "6i5i");
        search.reuse_for_next_run(0);
        search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 0,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(search.nodes.len(), 1);
        assert_eq!(search.inherited_visits, 0);
    }
    Ok(())
}

#[test]
fn bishop_underpromotion_follows_move_generation_setting_in_scalar_and_batch() -> Result<()> {
    for batch_size in [1, 4] {
        for generate_all_legal_moves in [true, false] {
            let (mut pos, mut history) = root();
            for usi in ["7g7f", "3c3d"] {
                play(&mut pos, &mut history, usi);
            }
            let mut search = Search::new(Config {
                generate_all_legal_moves,
                batch_size,
                ..Config::default()
            })?;
            search.run(
                &mut pos,
                &mut history,
                &mut Hashed {
                    capacity: Some(batch_size),
                },
                Limits {
                    visits: 1,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            let moves: Vec<_> = search.edges.iter().map(|edge| edge.mv.to_usi()).collect();
            assert!(moves.iter().any(|mv| mv == "8h2b+"));
            assert_eq!(moves.iter().any(|mv| mv == "8h2b"), generate_all_legal_moves);
        }
    }
    Ok(())
}

#[test]
fn backups_change_perspective_and_restore_history() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let mut search = Search::new(Config::default())?;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.2,
            fail: false,
        },
        Limits {
            visits: 2,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(result.visits, 2);
    assert_eq!(result.evaluations, 2);
    assert!((result.best_move_value.unwrap() - 0.8).abs() < 1e-6);
    assert!((result.value - 0.5).abs() < 1e-6);
    assert_eq!(search.root_move_visits().collect::<Vec<_>>(), [(result.best_move, 1)]);
    assert!((search.edges.iter().map(|e| e.value_sum).sum::<f64>() - 0.8).abs() < 1e-6);
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    Ok(())
}

#[test]
fn zero_visits_and_stop_need_no_inference() -> Result<()> {
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config::default())?;
    for (visits, stop) in [(0, false), (100, true)] {
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Constant {
                value: 0.5,
                fail: true,
            },
            Limits { visits, time: None },
            &AtomicBool::new(stop),
        )?;
        assert_eq!(result.visits, 0);
        assert_ne!(result.best_move, Move::NONE);
    }
    Ok(())
}

#[test]
fn evaluation_error_restores_position() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    struct FailsSecond(usize);
    impl Evaluator for FailsSecond {
        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            self.0 += 1;
            logits.fill(0.0);
            anyhow::ensure!(self.0 < 2, "failure");
            Ok(0.5)
        }
    }
    let mut search = Search::new(Config::default())?;
    assert!(
        search
            .run(
                &mut pos,
                &mut history,
                &mut FailsSecond(0),
                Limits {
                    visits: 10,
                    time: None
                },
                &AtomicBool::new(false)
            )
            .is_err()
    );
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    Ok(())
}

#[test]
fn fourfold_repetition_uses_complete_history() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
    let mut history = History::new(&pos);
    for round in 0..3 {
        for usi in ["5i6i", "5a6a", "6i5i", "6a5a"] {
            let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
        }
        assert_eq!(
            history.outcome(),
            if round == 2 {
                Some(Outcome::Draw)
            } else {
                None
            }
        );
    }
    let mover = Config {
        draw_value_mode: DrawValueMode::Mover,
        mover_draw_values: [0.6, 0.8],
        ..Config::default()
    };
    for (config, expected) in [(Config::default(), 0.5), (mover, 0.6)] {
        let result = Search::new(config)?.run(
            &mut pos,
            &mut history,
            &mut Constant {
                value: 0.5,
                fail: true,
            },
            Limits {
                visits: 10,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.outcome, Some(Outcome::Draw));
        assert_eq!(result.evaluations, 0);
        assert_eq!(result.value, expected);
    }
    Ok(())
}

pub(super) fn play(pos: &mut Position, history: &mut History, text: &str) {
    let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
    let mut legal = MoveList::new();
    generate_legal_all(pos, &mut legal);
    assert!(legal.contains(mv), "illegal {text}");
    pos.do_move(mv, pos.gives_check(mv));
    history.push(pos);
}

#[test]
fn repetition_beyond_short_search_window_is_still_terminal() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
    let mut history = History::new(&pos);
    let cycle = [
        "5i6i", "5a6a", "6i7i", "6a7a", "7i8i", "7a8a", "8i9i", "8a9a", "9i9h", "9a9b", "9h8h",
        "9b8b", "8h7h", "8b7b", "7h6h", "7b6b", "6h5h", "6b5b", "5h5i", "5b5a",
    ];
    for _ in 0..3 {
        for text in cycle {
            play(&mut pos, &mut history, text);
        }
        assert_eq!(history.tree_repetition(cycle.len()), None);
    }
    assert_eq!(pos.repetition_state(0), rshogi_core::types::RepetitionState::None);
    assert_eq!(history.outcome(), Some(Outcome::Draw));
    Ok(())
}

#[test]
fn continuous_check_repetition_loses_for_checking_side() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/5R3/9/9/9/9/9/9/K8 b - 1")?;
    let mut history = History::new(&pos);
    for _ in 0..3 {
        for text in ["4b5b", "5a4a", "5b4b", "4a5a"] {
            play(&mut pos, &mut history, text);
        }
    }
    assert_eq!(history.outcome(), Some(Outcome::Loss));
    Ok(())
}

#[test]
fn mate_is_propagated_and_root_declaration_needs_no_inference() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    struct MatePolicy(usize);
    impl Evaluator for MatePolicy {
        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            logits.fill(-100.0);
            logits[self.0] = 100.0;
            Ok(0.5)
        }
    }
    let mate_move = pos.to_move(Move::from_usi("G*1b").unwrap()).unwrap();
    let label = make_move_label(mate_move, pos.side_to_move());
    let mut search = Search::new(Config::default())?;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut MatePolicy(label),
        Limits {
            visits: 10,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(result.outcome, Some(Outcome::Win));
    assert_eq!(result.best_move, mate_move);
    assert_eq!(result.visits, 2);
    assert_eq!(result.evaluations, 1);
    search.set_variation_count(3);
    let edge = search.best_edge(0).unwrap();
    search.edges[edge].value_sum = 4.0;
    search.edges[edge].visits = 5;
    let result = search.snapshot(Move::NONE, false);
    assert_eq!(result.outcome, Some(Outcome::Win));
    assert_eq!(result.best_move_value, Some(1.0));
    assert_eq!(result.variations[0].0.mv, mate_move);
    assert_eq!(result.variations[0].0.value, Some(1.0));
    pos.set_sfen("+B+N4R+Pl/KBG2g2l/P+P2P+N3/6p2/2p3s2/4S2L1/G8/7p+l/7+pk b G2S4Pr2n6p 1")?;
    let mut history = History::new(&pos);
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: true,
        },
        Limits {
            visits: 10,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(result.best_move, Move::WIN);
    assert_eq!(result.evaluations, 0);
    assert_eq!(search.root_move_visits().count(), 0);
    Ok(())
}

#[test]
fn multipv_orders_nonfinite_priors_consistently_with_best_move() -> Result<()> {
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config::default())?;
    search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: false,
        },
        Limits {
            visits: 1,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    search.edges[1].prior = f32::NAN;
    search.set_variation_count(3);
    let result = search.snapshot(Move::NONE, false);
    assert_eq!(result.variations[0].0.mv, result.best_move);
    assert_eq!(result.best_move, search.edges[0].mv);
    assert!(result.variations[1].0.prior.is_nan());
    Ok(())
}

#[test]
fn full_arena_returns_completed_work_and_restores_root() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let mut search = Search::new(Config::default())?;
    search.node_limit = 1;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: false,
        },
        Limits {
            visits: 1000,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert!(result.memory_full);
    assert_eq!(result.hashfull, 1000);
    assert!(search.edges.len() < search.edge_limit);
    assert_eq!(result.visits, 1);
    assert_ne!(result.best_move, Move::NONE);
    assert_eq!(pos.to_sfen(), original);
    Ok(())
}

#[test]
fn try_rule_returns_the_winning_king_move_even_without_visits() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("3K5/9/9/9/9/9/9/9/4k4 b 2r2b4g4s4n4l18p 1")?;
    let mut history = History::new(&pos);
    let config = Config {
        entering_king_rule: EnteringKingRule::TryRule,
        ..Config::default()
    };
    let mut search = Search::new(config)?;
    search.set_variation_count(3);
    for visits in [0, 16] {
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Constant {
                value: 0.5,
                fail: true,
            },
            Limits { visits, time: None },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.best_move.to_usi(), "6a5a");
        assert!(result.variations.is_empty());
        assert_eq!(result.outcome, Some(Outcome::Win));
        assert_eq!(result.evaluations, 0);
    }
    Ok(())
}

#[test]
fn try_rule_win_is_also_recognized_inside_the_tree() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("9/9/9/9/9/9/9/3k5/K8 b - 1")?;
    let mut history = History::new(&pos);
    let config = Config {
        entering_king_rule: EnteringKingRule::TryRule,
        ..Config::default()
    };
    let mut search = Search::new(config)?;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: false,
        },
        Limits {
            visits: 100,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(result.outcome, Some(Outcome::Loss));
    assert_eq!(result.evaluations, 1);
    for edge in &search.edges {
        let child = &search.nodes[edge.child.unwrap()];
        assert_eq!(child.outcome, Some(Outcome::Win));
        assert_eq!(child.declaration_move.to_usi(), "6h5i");
    }
    for edge in &mut search.edges {
        edge.value_sum = 0.8 * edge.visits as f64;
    }
    search.set_variation_count(3);
    let result = search.snapshot(Move::NONE, false);
    assert_eq!(result.best_move_value, Some(0.0));
    assert!(result.variations.iter().all(|(candidate, _)| candidate.value == Some(0.0)));
    Ok(())
}

#[test]
fn checkmate_beyond_the_draw_ply_limit_is_a_loss() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R1G/9/9/9/9/9/9/4K4 w - 100001")?;
    let mut history = History::new(&pos);
    let result = Search::new(Config {
        max_game_ply: 100_000,
        ..Config::default()
    })?
    .run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: true,
        },
        Limits {
            visits: 1,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(result.outcome, Some(Outcome::Loss));
    Ok(())
}

#[test]
fn history_window_draw_limit_precedes_leaf_mate() -> Result<()> {
    for (leaf_mate_plies, leaf_dfpn_nodes_limit) in [(0, 0), (1, 0), (5, 0), (0, 1000)] {
        let mut pos = Position::new();
        pos.set_sfen("9/6R1k/6N2/7G1/9/9/9/9/4K4 w G 10")?;
        let mut history = History::new(&pos);
        let result = Search::new(Config {
            history_window_repetition: true,
            max_game_ply: 11,
            leaf_mate_plies,
            leaf_dfpn_nodes_limit,
            ..Config::default()
        })?
        .run(
            &mut pos,
            &mut history,
            &mut batched_constant(None),
            Limits {
                visits: 200,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.outcome, Some(Outcome::Draw));
        assert_eq!(result.best_move.to_usi(), "1b1a");
    }
    Ok(())
}

#[test]
fn root_draw_keeps_a_legal_response_for_external_runners() -> Result<()> {
    let (mut pos, mut history) = root();
    play(&mut pos, &mut history, "7g7f");
    let config = Config {
        max_game_ply: 1,
        ..Config::default()
    };
    let mut search = Search::new(config)?;
    let result = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.5,
            fail: true,
        },
        Limits {
            visits: 0,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    assert_eq!(result.outcome, Some(Outcome::Draw));
    assert!(legal.contains(result.best_move));
    assert_eq!(result.evaluations, 0);
    Ok(())
}

#[test]
fn raw_cache_preserves_fixed_visit_search_and_history_terminals() -> Result<()> {
    use rshogi_dl::cache::CachedEvaluator;
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config::default())?;
    let limits = Limits {
        visits: 128,
        time: None,
    };
    let stop = AtomicBool::new(false);
    let baseline = search.run(
        &mut pos,
        &mut history,
        &mut Constant {
            value: 0.3,
            fail: false,
        },
        limits,
        &stop,
    )?;
    let mut cached = CachedEvaluator::new(
        Constant {
            value: 0.3,
            fail: false,
        },
        4,
    )?;
    for _ in 0..2 {
        let result = search.run(&mut pos, &mut history, &mut cached, limits, &stop)?;
        assert_eq!(result.best_move, baseline.best_move);
        assert_eq!(result.pv, baseline.pv);
        assert_eq!(result.value.to_bits(), baseline.value.to_bits());
        assert_eq!(result.visits, baseline.visits);
        assert_eq!(result.evaluations, baseline.evaluations);
        assert_eq!(result.hashfull, baseline.hashfull);
    }
    assert!(cached.stats().hits > 0);
    let mut terminal = Search::new(Config {
        max_game_ply: 1,
        ..Config::default()
    })?;
    play(&mut pos, &mut history, "7g7f");
    cached.reset_stats();
    let result = terminal.run(&mut pos, &mut history, &mut cached, limits, &stop)?;
    assert_eq!(result.outcome, Some(Outcome::Draw));
    assert_eq!(cached.stats().requests, 0);
    Ok(())
}

struct InputDependent(usize);

impl InputDependent {
    fn fill(tokens: &[u8], logits: &mut [f32]) -> f32 {
        let seed = tokens.iter().enumerate().fold(0u32, |seed, (index, &token)| {
            seed.wrapping_mul(31).wrapping_add(u32::from(token) * (index as u32 + 1))
        });
        for (label, logit) in logits.iter_mut().enumerate() {
            *logit =
                (seed.wrapping_add(label as u32).wrapping_mul(2_654_435_761) >> 20) as f32 / 1024.0;
        }
        (seed % 1000) as f32 / 999.0
    }
}

impl Evaluator for InputDependent {
    fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
        Some(rshogi_dl::InputFormat::StmTokensV1)
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(self.0)
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        Ok(Self::fill(&rshogi_dl::tokens::encode(position)?, logits))
    }

    fn evaluate_encoded_batch(
        &mut self,
        inputs: rshogi_dl::EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        for (row, (value, logits)) in values
            .iter_mut()
            .zip(logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
            .enumerate()
        {
            let input = inputs.row(row).expect("row is in range");
            *value = Self::fill(input.tokens().expect("token input"), logits);
        }
        Ok(())
    }
}

#[test]
fn immediate_cache_hits_respect_visit_limits_and_skip_backend_rows() -> Result<()> {
    use rshogi_dl::cache::{CachedEvaluator, PolicyStorage};
    for storage in [PolicyStorage::FullPolicy, PolicyStorage::LegalMoves] {
        let mut cache =
            CachedEvaluator::with_batch_capacity_and_storage(InputDependent(4), 2, 4, storage)?;
        let mut search = Search::new(Config {
            batch_size: 4,
            immediate_cache_hits: true,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        let stop = AtomicBool::new(false);
        for (visits, hits, misses) in [(1, 0, 1), (1, 1, 0), (4, 1, 3)] {
            cache.reset_stats();
            let result = search.run(
                &mut pos,
                &mut history,
                &mut cache,
                Limits { visits, time: None },
                &stop,
            )?;
            assert_eq!(result.visits, visits);
            assert_eq!(result.evaluations, visits);
            assert_eq!(cache.stats().requests, visits);
            assert_eq!(cache.stats().hits, hits);
            assert_eq!(cache.nn_positions(), misses);
            assert!(search.batch.as_ref().unwrap().is_idle());
            assert!(history.matches(&pos));
        }
    }
    Ok(())
}

#[test]
fn legal_move_cache_storage_keeps_fixed_visit_searches_exact() -> Result<()> {
    use rshogi_dl::cache::{CachedEvaluator, PolicyStorage};
    let stop = AtomicBool::new(false);
    let limits = Limits {
        visits: 600,
        time: None,
    };
    for batch_size in [1, 8] {
        let config = Config {
            batch_size,
            ..Config::default()
        };
        let prepare = |mib, storage, ways| {
            if batch_size == 1 {
                CachedEvaluator::with_storage_and_ways(
                    InputDependent(batch_size),
                    mib,
                    storage,
                    ways,
                )
            } else {
                CachedEvaluator::with_batch_capacity_storage_and_ways(
                    InputDependent(batch_size),
                    mib,
                    batch_size,
                    storage,
                    ways,
                )
            }
        };
        let mut uncached = prepare(0, PolicyStorage::FullPolicy, 1)?;
        let mut full = prepare(1, PolicyStorage::FullPolicy, 1)?;
        let mut legal = prepare(1, PolicyStorage::LegalMoves, 1)?;
        let mut full_ways = prepare(1, PolicyStorage::FullPolicy, 8)?;
        let mut legal_ways = prepare(1, PolicyStorage::LegalMoves, 8)?;
        let (mut pos, mut history) = root();
        for text in ["", "7g7f", "3c3d", "8h2b+"] {
            if !text.is_empty() {
                play(&mut pos, &mut history, text);
            }
            let mut search = Search::new(config.clone())?;
            let baseline = search.run(&mut pos, &mut history, &mut uncached, limits, &stop)?;
            assert_eq!(baseline.visits, 600);
            let order = |search: &Search| {
                search
                    .edges
                    .iter()
                    .map(|edge| (edge.mv, edge.child, edge.visits))
                    .collect::<Vec<_>>()
            };
            let expected_order = order(&search);
            for cached in [&mut full, &mut legal, &mut full_ways, &mut legal_ways] {
                let result = search.run(&mut pos, &mut history, cached, limits, &stop)?;
                same_result(&baseline, &result);
                assert_eq!(order(&search), expected_order);
                let visits: Vec<_> = search.root_move_visits().collect();
                search.run(&mut pos, &mut history, &mut uncached, limits, &stop)?;
                assert_eq!(visits, search.root_move_visits().collect::<Vec<_>>());
            }
        }
        assert!(legal.stats().hits > 0);
        assert!(legal.allocated_bytes() <= 1024 * 1024);
        assert!(full_ways.stats().hits > 0 && legal_ways.stats().hits > 0);
        assert!(full_ways.allocated_bytes() <= 1024 * 1024);
        assert!(legal_ways.allocated_bytes() <= 1024 * 1024);
    }
    Ok(())
}

struct BatchedConstant<'a> {
    format: rshogi_dl::InputFormat,
    capacity: Option<usize>,
    scalar_calls: usize,
    batches: Vec<usize>,
    fail_call: Option<usize>,
    invalid_call: Option<usize>,
    stop_after_call: Option<usize>,
    stop: Option<&'a AtomicBool>,
    preferred: Vec<usize>,
}

fn batched_constant<'a>(capacity: Option<usize>) -> BatchedConstant<'a> {
    BatchedConstant {
        format: rshogi_dl::InputFormat::StmTokensV1,
        capacity,
        scalar_calls: 0,
        batches: Vec::new(),
        fail_call: None,
        invalid_call: None,
        stop_after_call: None,
        stop: None,
        preferred: Vec::new(),
    }
}

impl BatchedConstant<'_> {
    fn policy(&self, logits: &mut [f32]) {
        if self.preferred.is_empty() {
            logits.fill(0.0);
        } else {
            logits.fill(-100.0);
            for (rank, &label) in self.preferred.iter().rev().enumerate() {
                logits[label] = rank as f32 * 0.1;
            }
        }
    }
}

impl Evaluator for BatchedConstant<'_> {
    fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
        Some(self.format)
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        self.capacity
    }

    fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
        self.scalar_calls += 1;
        self.policy(logits);
        Ok(0.3)
    }

    fn evaluate_encoded_batch(
        &mut self,
        inputs: rshogi_dl::EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        assert_eq!(inputs.format(), self.format);
        assert!(inputs.len() <= self.capacity.expect("batch support was declared"));
        assert_eq!(values.len(), inputs.len());
        assert_eq!(logits.len(), inputs.len() * MAX_MOVE_LABEL_NUM);
        self.batches.push(inputs.len());
        ensure!(self.fail_call != Some(self.batches.len()), "batch failure");
        values.fill(0.3);
        for row in logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0 {
            self.policy(row);
        }
        if self.invalid_call == Some(self.batches.len()) {
            *logits.last_mut().expect("batch is not empty") = f32::NAN;
        }
        if self.stop_after_call == Some(self.batches.len()) {
            self.stop.expect("stop flag was provided").store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn same_result(want: &SearchResult, got: &SearchResult) {
    assert_eq!(want.best_move, got.best_move);
    assert_eq!(want.value.to_bits(), got.value.to_bits());
    assert_eq!(want.visits, got.visits);
    assert_eq!(want.evaluations, got.evaluations);
    assert_eq!(want.outcome, got.outcome);
    assert_eq!(want.pv, got.pv);
    assert_eq!(want.hashfull, got.hashfull);
    assert_eq!(want.memory_full, got.memory_full);
}

#[test]
fn batch_one_and_unsupported_evaluators_keep_the_scalar_search_exact() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let stop = AtomicBool::new(false);
    let limits = Limits {
        visits: 128,
        time: None,
    };
    let mut search = Search::new(Config::default())?;
    let mut evaluator = batched_constant(Some(8));
    let baseline = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
    assert!(evaluator.batches.is_empty());
    assert_eq!(evaluator.scalar_calls, 128);
    assert_eq!(search.batch_workspace_bytes(), 0);
    for capacity in [None, Some(1)] {
        let mut search = Search::new(Config {
            batch_size: 8,
            ..Config::default()
        })?;
        let mut evaluator = batched_constant(capacity);
        let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        same_result(&baseline, &result);
        assert_eq!(evaluator.scalar_calls, 128);
        assert!(evaluator.batches.is_empty());
        assert_eq!(search.batch_workspace_bytes(), 0);
    }
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    for batch_size in [0, 1025] {
        assert!(
            Search::new(Config {
                batch_size,
                ..Config::default()
            })
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn batched_visits_are_completed_exactly_and_partial_batches_dispatch() -> Result<()> {
    for visits in [1, 3, 4, 5, 6, 9] {
        let (mut pos, mut history) = root();
        let original = pos.to_sfen();
        let mut search = Search::new(Config {
            batch_size: 4,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        let mut evaluator = batched_constant(Some(4));
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits { visits, time: None },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, visits);
        assert_eq!(result.evaluations, visits);
        assert_eq!(evaluator.scalar_calls, 0);
        assert_eq!(evaluator.batches[0], 1);
        assert_eq!(evaluator.batches.iter().sum::<usize>() as u64, visits);
        assert!(evaluator.batches.iter().all(|&count| (1..=4).contains(&count)));
        assert!(search.batch.as_ref().unwrap().is_idle());
        assert!(
            search.batch_workspace_bytes()
                > (search.node_limit + search.edge_limit) * size_of::<u32>()
        );
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 1);
        if visits == 6 {
            assert_eq!(evaluator.batches, vec![1, 4, 1]);
        }
    }
    Ok(())
}

#[test]
fn batch_tree_percent_limits_dispatch_from_the_tree_size_at_collection_start() -> Result<()> {
    for (percent, expected) in [(0, vec![1, 4, 4, 3]), (50, vec![1, 1, 1, 1, 2, 3, 3])] {
        let (mut pos, mut history) = root();
        let mut search = Search::new(Config {
            batch_tree_percent: percent,
            batch_size: 8,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        let mut evaluator = batched_constant(Some(4));
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 12,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(evaluator.batches, expected);
        assert_eq!(result.visits, 12);
        assert_eq!(result.evaluations, 12);
        assert!(search.batch.as_ref().unwrap().is_idle());
    }
    Ok(())
}

#[test]
fn blocked_children_flush_without_repeating_the_same_pending_expansion() -> Result<()> {
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config {
        batch_size: 64,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    let mut evaluator = batched_constant(Some(64));
    let result = search.run(
        &mut pos,
        &mut history,
        &mut evaluator,
        Limits {
            visits: legal.len() as u64 + 3,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!(evaluator.batches[0], 1);
    assert_eq!(evaluator.batches[1], legal.len());
    assert_eq!(evaluator.batches[2], 2);
    assert_eq!(result.visits, legal.len() as u64 + 3);
    assert!(search.batch.as_ref().unwrap().is_idle());
    Ok(())
}

#[test]
fn full_batch_validation_and_errors_cancel_all_reservations_before_reuse() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let mut search = Search::new(Config {
        batch_size: 4,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    let stop = AtomicBool::new(false);
    let limits = Limits {
        visits: 16,
        time: None,
    };
    for invalid in [false, true] {
        let mut evaluator = batched_constant(Some(4));
        if invalid {
            evaluator.invalid_call = Some(2);
        } else {
            evaluator.fail_call = Some(2);
        }
        assert!(search.run(&mut pos, &mut history, &mut evaluator, limits, &stop).is_err());
        assert_eq!(search.nodes[0].visits, 1);
        assert_eq!(search.nodes.iter().filter(|node| node.expanded).count(), 1);
        assert!(search.batch.as_ref().unwrap().is_idle());
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 1);
        let result =
            search.run(&mut pos, &mut history, &mut batched_constant(Some(4)), limits, &stop)?;
        assert_eq!(result.visits, 16);
        assert!(search.batch.as_ref().unwrap().is_idle());
    }
    Ok(())
}

#[test]
fn stop_during_forward_commits_the_valid_completed_batch_and_restores_root() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let stop = AtomicBool::new(false);
    let mut search = Search::new(Config {
        batch_size: 4,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    let mut evaluator = batched_constant(Some(4));
    evaluator.stop = Some(&stop);
    evaluator.stop_after_call = Some(2);
    let result = search.run(
        &mut pos,
        &mut history,
        &mut evaluator,
        Limits {
            visits: 100,
            time: None,
        },
        &stop,
    )?;
    assert_eq!(evaluator.batches, vec![1, 4]);
    assert_eq!(result.visits, 5);
    assert!(search.batch.as_ref().unwrap().is_idle());
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    stop.store(false, Ordering::Relaxed);
    let result = search.run(
        &mut pos,
        &mut history,
        &mut batched_constant(Some(4)),
        Limits {
            visits: 3,
            time: None,
        },
        &stop,
    )?;
    assert_eq!(result.visits, 3);
    Ok(())
}

#[test]
fn synchronous_attempt_batches_release_collisions_on_stop_and_obey_visit_limits() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let stop = AtomicBool::new(false);
    let mut search = Search::new(Config {
        batch_size: 4,
        outgoing_visit_stats: true,
        discard_pending_leaf_collisions: true,
        fpu_mode: FpuMode::Cumulative,
        ..Config::default()
    })?;
    let mut evaluator = batched_constant(Some(4));
    evaluator.stop = Some(&stop);
    evaluator.stop_after_call = Some(2);
    let preferred = pos.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
    evaluator.preferred.push(make_move_label(preferred, Color::Black));
    let result = search.run(
        &mut pos,
        &mut history,
        &mut evaluator,
        Limits {
            visits: 100,
            time: None,
        },
        &stop,
    )?;
    assert!(stop.load(Ordering::Relaxed));
    assert_eq!(evaluator.batches, [1, 1]);
    assert_eq!(result.visits, 1);
    assert_eq!(search.selected_prior.as_ref().unwrap()[0], 4.0);
    assert!(search.batch.as_ref().unwrap().is_idle());
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    stop.store(false, Ordering::Relaxed);
    let result = search.run(
        &mut pos,
        &mut history,
        &mut evaluator,
        Limits {
            visits: 3,
            time: None,
        },
        &stop,
    )?;
    assert_eq!(result.visits, 3);
    assert_eq!(search.root_move_visits().map(|(_, visits)| visits).sum::<u64>(), 3);
    assert!(search.batch.as_ref().unwrap().is_idle());
    Ok(())
}

#[test]
fn pending_edge_reservations_respect_arena_limit_and_commit_a_partial_batch() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let mut search = Search::new(Config {
        batch_size: 4,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    search.edge_limit = 80;
    let mut evaluator = batched_constant(Some(4));
    let result = search.run(
        &mut pos,
        &mut history,
        &mut evaluator,
        Limits {
            visits: 100,
            time: None,
        },
        &AtomicBool::new(false),
    )?;
    assert!(result.memory_full);
    let edge_usage = search.edges.len() * 1000 / search.edge_limit;
    assert!(edge_usage > search.nodes.len() * 1000 / search.node_limit);
    assert_eq!(result.hashfull as usize, edge_usage);
    assert_eq!(result.visits, 2);
    assert_eq!(evaluator.batches, vec![1, 1]);
    assert!(search.edges.len() <= search.edge_limit);
    assert!(search.batch.as_ref().unwrap().is_idle());
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    Ok(())
}

#[test]
fn immediate_mate_cancels_pending_inference_and_returns_the_winning_move() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let original = pos.to_sfen();
    let first = pos.to_move(Move::from_usi("5i6i").unwrap()).unwrap();
    let mate = pos.to_move(Move::from_usi("G*1b").unwrap()).unwrap();
    for immediate_known_leaves in [false, true] {
        let mut evaluator = batched_constant(Some(4));
        evaluator.fail_call = immediate_known_leaves.then_some(2);
        evaluator.preferred = vec![
            make_move_label(first, pos.side_to_move()),
            make_move_label(mate, pos.side_to_move()),
        ];
        let mut search = Search::new(Config {
            immediate_known_leaves,
            batch_size: 4,
            ..Config::default()
        })?;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 100,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.outcome, Some(Outcome::Win));
        assert_eq!(result.best_move, mate);
        if immediate_known_leaves {
            assert_eq!(evaluator.batches, [1]);
            assert_eq!((result.visits, result.evaluations), (2, 1));
        } else {
            assert_eq!(evaluator.batches, [1, 1]);
            assert_eq!((result.visits, result.evaluations), (3, 2));
        }
        assert_eq!(
            search
                .nodes
                .iter()
                .filter(|node| node.outcome == Some(Outcome::Loss))
                .map(|node| node.visits)
                .sum::<u64>(),
            1
        );
        assert!(search.batch.as_ref().unwrap().is_idle());
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 1);
    }
    Ok(())
}

#[test]
fn batch_workspace_is_rebuilt_for_format_and_capacity_changes() -> Result<()> {
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config {
        batch_size: 8,
        tree_memory_mb: 1,
        ..Config::default()
    })?;
    let mut evaluator = batched_constant(Some(4));
    let limits = Limits {
        visits: 3,
        time: None,
    };
    let stop = AtomicBool::new(false);
    search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
    let first_bytes = search.batch_workspace_bytes();
    assert!(search.batch.as_ref().unwrap().matches(rshogi_dl::InputFormat::StmTokensV1, 4));
    evaluator.format = rshogi_dl::InputFormat::Basic;
    evaluator.capacity = Some(2);
    search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
    assert!(search.batch.as_ref().unwrap().matches(rshogi_dl::InputFormat::Basic, 2));
    assert!(search.batch_workspace_bytes() > first_bytes);
    assert!(search.batch.as_ref().unwrap().is_idle());
    Ok(())
}

#[test]
fn same_neural_input_with_repetition_history_bypasses_batched_inference() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
    let input = rshogi_dl::tokens::encode(&pos)?;
    let mut history = History::new(&pos);
    let mut evaluator = batched_constant(Some(4));
    let mut search = Search::new(Config {
        batch_size: 4,
        ..Config::default()
    })?;
    let stop = AtomicBool::new(false);
    let limits = Limits {
        visits: 4,
        time: None,
    };
    let first = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
    assert_eq!(first.visits, 4);
    for _ in 0..3 {
        for usi in ["5i6i", "5a6a", "6i5i", "6a5a"] {
            play(&mut pos, &mut history, usi);
        }
    }
    assert_eq!(input, rshogi_dl::tokens::encode(&pos)?);
    evaluator.batches.clear();
    evaluator.scalar_calls = 0;
    let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
    assert_eq!(result.outcome, Some(Outcome::Draw));
    assert_eq!(result.visits, 0);
    assert_eq!(result.evaluations, 0);
    assert!(evaluator.batches.is_empty());
    assert_eq!(evaluator.scalar_calls, 0);
    assert_eq!(history.len(), 13);
    Ok(())
}

/// 局面の token 列だけから value と policy を決める評価器。
/// logit は 0 と -1000 だけなので softmax が `exp(0)` と 0 に落ち、libm の実装差が結果に出ない。
struct Hashed {
    capacity: Option<usize>,
}

impl Hashed {
    fn fill(tokens: &[u8], logits: &mut [f32]) -> f32 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &token in tokens {
            hash = (hash ^ u64::from(token)).wrapping_mul(0x0100_0000_01b3);
        }
        for (label, logit) in logits.iter_mut().enumerate() {
            let mixed = (hash ^ (label as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                .wrapping_mul(0xff51_afd7_ed55_8ccd);
            *logit = if (mixed >> 32).is_multiple_of(3) {
                -1000.0
            } else {
                0.0
            };
        }
        (hash >> 40) as f32 / 16_777_216.0
    }
}

impl Evaluator for Hashed {
    fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
        Some(rshogi_dl::InputFormat::StmTokensV1)
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        self.capacity
    }

    fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
        Ok(Self::fill(&rshogi_dl::tokens::encode(pos)?, logits))
    }

    fn evaluate_encoded_batch(
        &mut self,
        inputs: rshogi_dl::EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        for (row, (value, logits)) in values
            .iter_mut()
            .zip(logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
            .enumerate()
        {
            let input = inputs.row(row).expect("row is inside the batch");
            *value = Self::fill(input.tokens().expect("token input"), logits);
        }
        Ok(())
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn optional_statistics_keep_tree_layout_and_limits() -> Result<()> {
    assert_eq!(size_of::<Node>(), 48);
    assert_eq!(size_of::<Edge>(), 40);
    for mode in [FpuMode::Fixed, FpuMode::Cumulative, FpuMode::Visited] {
        for scale in [0.0, 1.0] {
            let search = Search::new(Config {
                fpu_mode: mode,
                stdev_scale: scale,
                tree_memory_mb: 1,
                ..Config::default()
            })?;
            assert_eq!(search.node_limit, 1048576 / 4 / 48);
            assert_eq!(search.edge_limit, (1048576 - search.node_limit * 48) / 40);
            assert_eq!(search.selected_prior.is_some(), mode == FpuMode::Cumulative);
            assert_eq!(search.centered_squares.is_some(), scale > 0.0);
        }
    }
    Ok(())
}

#[cfg(target_pointer_width = "64")]
#[test]
fn default_selection_fills_one_mib_at_fixed_visit_counts() -> Result<()> {
    for (batch_size, visits) in [(1, 673), (4, 674)] {
        let (mut pos, mut history) = root();
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        let mut evaluator = Hashed {
            capacity: Some(batch_size),
        };
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 10_000,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert!(result.memory_full);
        assert_eq!(result.visits, visits);
    }
    Ok(())
}

#[test]
fn selection_coefficients_accept_endpoints_and_reject_out_of_range_values() -> Result<()> {
    fn check(min: f32, max: f32, set: impl Fn(&mut Config, f32), message: &str) -> Result<()> {
        let mut config = Config {
            tree_memory_mb: 1,
            ..Config::default()
        };
        for value in [min, max] {
            set(&mut config, value);
            Search::new(config.clone())?;
        }
        for value in [min.next_down(), max.next_up(), f32::MAX, f32::NAN] {
            set(&mut config, value);
            assert_eq!(Search::new(config.clone()).err().unwrap().to_string(), message);
        }
        Ok(())
    }

    check(0.0, 1.0, |c, v| c.fpu_reduction = v, "invalid FPU reduction")?;
    check(0.0, 1.0, |c, v| c.root_fpu_reduction = v, "invalid FPU reduction")?;
    check(0.001, 100.0, |c, v| c.root_cpuct = v, "invalid root cpuct")?;
    let log_error = "invalid cpuct log parameters";
    check(0.0, 100.0, |c, v| c.cpuct_log.factor = v, log_error)?;
    check(0.0, 100.0, |c, v| c.root_cpuct_log.factor = v, log_error)?;
    for root in [false, true] {
        for base in [0, 1, 1_000_000, 1_000_001] {
            let mut config = Config {
                tree_memory_mb: 1,
                ..Config::default()
            };
            if root {
                config.root_cpuct_log.base = base;
            } else {
                config.cpuct_log.base = base;
            }
            let result = Search::new(config);
            if base == 1 || base == 1_000_000 {
                result?;
            } else {
                assert_eq!(result.err().unwrap().to_string(), log_error);
            }
        }
    }
    let stdev_error = "invalid cpuct standard deviation parameters";
    check(0.0, 1.0, |c, v| c.stdev_scale = v, stdev_error)?;
    check(0.001, 1.0, |c, v| c.stdev_prior = v, stdev_error)?;
    check(0.001, 100.0, |c, v| c.stdev_prior_weight = v, stdev_error)
}

#[test]
fn cpuct_log_uses_root_parameters_only_when_enabled() -> Result<()> {
    let mut search = Search::new(Config {
        cpuct_log: CpuctLog {
            factor: 2.0,
            base: 4,
            add_one: false,
        },
        root_cpuct_log: CpuctLog {
            factor: 1.0,
            base: 1,
            add_one: true,
        },
        root_cpuct: 3.0,
        ..Config::default()
    })?;
    search.push_node();
    search.push_node();
    let internal = (1.5 + 2.0 * 2.0_f32.ln()) * 2.0;
    assert_eq!(search.exploration_scale(0, 4), internal);
    search.config.root_has_own_cpuct = true;
    assert_eq!(search.exploration_scale(1, 4), internal);
    assert_eq!(search.exploration_scale(0, 0), 3.0 + 2.0_f32.ln());
    assert_eq!(search.exploration_scale(0, 4), (3.0 + 6.0_f32.ln()) * 2.0);
    Ok(())
}

#[test]
fn value_dispersion_uses_completed_unit_weight_visits() -> Result<()> {
    let mut search = Search::new(Config {
        stdev_scale: 0.5,
        stdev_prior: 0.25,
        stdev_prior_weight: 2.0,
        ..Config::default()
    })?;
    search.push_node();
    search.record_value(0, 0.25);
    assert_eq!(search.exploration_scale(0, 4), 3.0);
    search.record_value(0, 0.75);
    let stdev = (0.25_f64 / 3.0).sqrt();
    let expected = 3.0 * (1.0 + 0.5 * (stdev / 0.25 - 1.0)) as f32;
    assert_eq!(search.exploration_scale(0, 4), expected);
    search.push_node();
    search.record_value(1, 1.0);
    search.record_value(1, 1.0);
    let stdev = (1.125_f64 / 3.0 - 0.25).sqrt();
    let expected = 3.0 * (1.0 + 0.5 * (stdev / 0.25 - 1.0)) as f32;
    assert_eq!(search.exploration_scale(1, 4), expected);
    Ok(())
}

#[test]
fn visited_fpu_changes_root_visits_in_scalar_and_batch_search() -> Result<()> {
    for batch_size in [1, 4] {
        let root_visits = |fpu_mode| -> Result<Vec<_>> {
            let (mut pos, mut history) = root();
            let mut search = Search::new(Config {
                batch_size,
                fpu_mode,
                root_fpu_reduction: 0.75,
                ..Config::default()
            })?;
            let mut evaluator = Hashed {
                capacity: Some(batch_size),
            };
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 64,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 64);
            assert_eq!(search.batch.is_some(), batch_size > 1);
            Ok(search.root_move_visits().collect())
        };
        assert_ne!(root_visits(FpuMode::Visited)?, root_visits(FpuMode::Fixed)?);
    }
    Ok(())
}

#[test]
fn optional_statistics_follow_scalar_and_batch_nodes_across_searches() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            fpu_mode: FpuMode::Cumulative,
            stdev_scale: 0.85,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        let mut evaluator = Hashed {
            capacity: Some(batch_size),
        };
        let mut first = None;
        for _ in 0..2 {
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 64,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            let squares = search.centered_squares.as_ref().unwrap();
            assert_eq!(result.visits, 64);
            assert_eq!(squares.len(), search.nodes.len());
            assert_eq!(search.selected_prior.as_ref().unwrap().len(), search.nodes.len());
            let mut expected = (f64::from(search.nodes[0].static_value) - 0.5).powi(2);
            for edge in &search.edges[..search.nodes[0].edge_count] {
                if let Some(child) = edge.child {
                    expected += squares[child];
                }
            }
            assert!((squares[0] - expected).abs() < 1e-5);
            let signature = (result.best_move, result.value.to_bits(), squares[0].to_bits());
            assert_eq!(*first.get_or_insert(signature), signature);
        }
    }
    Ok(())
}

fn fixed_visit_summary(moves: &[&str], batch_size: usize, hashfull: u32) -> Result<String> {
    let (mut pos, mut history) = root();
    for usi in moves {
        play(&mut pos, &mut history, usi);
    }
    fixed_position_summary(&mut pos, &mut history, batch_size, 400, hashfull)
}

fn fixed_position_summary(
    pos: &mut Position,
    history: &mut History,
    batch_size: usize,
    expected_visits: u64,
    expected_hashfull: u32,
) -> Result<String> {
    let mut search = Search::new(Config {
        batch_size,
        ..Config::default()
    })?;
    let mut evaluator = Hashed {
        capacity: (batch_size > 1).then_some(batch_size),
    };
    let mut run = || -> Result<String> {
        let result = search.run(
            pos,
            history,
            &mut evaluator,
            Limits {
                visits: 400,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, expected_visits);
        let pv = result.pv.iter().map(|mv| mv.to_usi()).collect::<Vec<_>>().join(" ");
        let root = search
            .root_move_visits()
            .map(|(mv, visits)| format!("{}:{visits}", mv.to_usi()))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(search.inherited_visits, 0);
        assert_eq!(result.hashfull, expected_hashfull);
        Ok(format!(
            "bestmove {} value {:08x} evaluations {} pv {pv} root {root}",
            result.best_move.to_usi(),
            result.value.to_bits(),
            result.evaluations
        ))
    };
    let first = run()?;
    assert_eq!(run()?, first);
    Ok(first)
}

#[test]
fn default_selection_keeps_fixed_visit_moves_lines_and_root_visits() -> Result<()> {
    const MIDGAME: &[&str] = &[
        "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b",
    ];
    let expected: [(&[&str], usize, u32, &str); 6] = [
        (
            &[],
            1,
            37,
            "bestmove 2h6h value 3f02e886 evaluations 400 pv 2h6h 1c1d 5g5f 4c4d 1g1f root 1g1f:23 2g2f:15 3g3f:2 4g4f:28 5g5f:28 6g6f:6 7g7f:16 8g8f:12 9g9f:12 9i9h:4 7i7h:24 2h1h:36 2h3h:18 2h4h:12 2h5h:20 2h6h:44 2h7h:19 4i4h:3 5i4h:5 5i5h:3 5i6h:24 6i5h:8 6i6h:37",
        ),
        (
            &[],
            4,
            37,
            "bestmove 2h6h value 3f0376e0 evaluations 400 pv 2h6h 1c1d 5g5f 4c4d 1g1f root 1g1f:27 2g2f:13 3g3f:2 4g4f:10 5g5f:13 6g6f:6 7g7f:16 8g8f:13 9g9f:16 9i9h:4 7i7h:12 2h1h:56 2h3h:20 2h4h:6 2h5h:20 2h6h:62 2h7h:22 4i4h:3 5i4h:7 5i5h:3 5i6h:13 6i5h:17 6i6h:38",
        ),
        (
            &[],
            16,
            37,
            "bestmove 2h6h value 3f0170ed evaluations 400 pv 2h6h 1c1d 1g1f 3c3d root 1g1f:7 2g2f:15 3g3f:2 4g4f:10 5g5f:14 6g6f:7 7g7f:21 8g8f:12 9g9f:12 9i9h:4 7i7h:24 2h1h:38 2h3h:15 2h4h:15 2h5h:12 2h6h:71 2h7h:23 4i4h:3 5i4h:5 5i5h:3 5i6h:24 6i5h:15 6i6h:47",
        ),
        (
            MIDGAME,
            1,
            47,
            "bestmove 9i9h value 3f00da12 evaluations 400 pv 9i9h 6a7b 2e2d 1c1d 1g1f root 2e2d:45 3g3f:1 4g4f:7 5g5f:6 6g6f:2 7f7e:5 8g8f:12 9g9f:8 1i1h:2 9i9h:68 8i7g:42 3i3h:20 3i4h:24 7i6h:5 2h1h:11 2h2f:6 2h3h:21 2h6h:24 8h3c+:1 8h3c:9 8h4d:5 8h5e:4 4i3h:9 4i5h:17 5i4h:14 5i5h:9 5i6h:8 5i6i:3 7h6h:11",
        ),
        (
            MIDGAME,
            4,
            46,
            "bestmove 5i4h value 3eff51fe evaluations 400 pv 5i4h 5a5b 5g5f 1c1d 2e2d root 2e2d:40 3g3f:1 4g4f:15 5g5f:6 6g6f:2 7f7e:4 8g8f:12 9g9f:10 1i1h:2 9i9h:34 8i7g:23 3i3h:19 3i4h:21 7i6h:5 2h1h:11 2h2f:6 2h3h:19 2h6h:26 8h3c+:1 8h3c:11 8h4d:5 8h5e:15 4i3h:10 4i5h:15 5i4h:52 5i5h:10 5i6h:14 5i6i:3 7h6h:7",
        ),
        (
            MIDGAME,
            16,
            46,
            "bestmove 5i4h value 3f00c150 evaluations 400 pv 5i4h 2b3c 2e2d 2c2d root 2e2d:14 3g3f:1 4g4f:7 5g5f:7 6g6f:2 7f7e:6 8g8f:16 9g9f:6 1i1h:2 9i9h:52 8i7g:14 3i3h:29 3i4h:22 7i6h:9 2h1h:13 2h2f:7 2h3h:14 2h6h:31 8h3c+:1 8h3c:2 8h4d:5 8h5e:5 4i3h:17 4i5h:18 5i4h:54 5i5h:9 5i6h:7 5i6i:3 7h6h:26",
        ),
    ];
    for (moves, batch_size, hashfull, summary) in expected {
        assert_eq!(
            fixed_visit_summary(moves, batch_size, hashfull)?,
            summary,
            "batch {batch_size}"
        );
    }
    Ok(())
}

#[test]
fn terminal_and_distinct_neural_rows_keep_fixed_visit_search_exact() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let summary = fixed_position_summary(&mut pos, &mut history, 16, 75, 8)?;
    assert_eq!(
        summary,
        "bestmove G*1b value 3f800000 evaluations 74 pv G*1b root 3b1b+:1 3b2b:1 3b3a+:1 3b3a:1 3b3c+:1 3b3c:1 3b3d+:4 3b3d:4 3b3e+:19 3b3e:1 3b3f:1 3b3h+:1 3b3i+:4 3b3i:1 3b4b+:6 3b6b:17 3b7b+:1 3b8b:2 3b9b:1 5i4h:1 5i4i:1 5i5h:1 5i6h:1 5i6i:1 G*1b:1"
    );
    Ok(())
}

#[test]
fn draw_values_follow_the_mover_or_root_color() -> Result<()> {
    for (mode, black, white) in [
        (DrawValueMode::Fixed, [0.5; 3], [0.5; 3]),
        (DrawValueMode::Mover, [0.25, 0.75, 0.875], [0.125, 0.875, 0.75]),
        (DrawValueMode::Root, [0.375, 0.625, 0.375], [0.75, 0.25, 0.75]),
    ] {
        let mut search = Search::new(Config {
            draw_value_mode: mode,
            mover_draw_values: [0.25, 0.125],
            root_draw_values: [0.375, 0.75],
            ..Config::default()
        })?;
        for (side, expected) in [(Color::Black, black), (Color::White, white)] {
            search.root_side = side;
            for (depth, value) in expected.into_iter().enumerate() {
                assert_eq!(search.outcome_value(Outcome::Draw, depth), value);
            }
        }
    }
    Ok(())
}

#[test]
fn draw_preference_changes_the_move_completing_fourfold_repetition() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
    let mut history = History::new(&pos);
    for mv in ["5i6i", "5a6a", "6i5i", "6a5a"].into_iter().cycle().take(11) {
        play(&mut pos, &mut history, mv);
    }
    let draw = pos.to_move(Move::from_usi("6a5a").unwrap()).unwrap();
    for batch_size in [1, 4] {
        for mode in [DrawValueMode::Mover, DrawValueMode::Root] {
            for value in [0.0, 1.0] {
                let mut search = Search::new(Config {
                    batch_size,
                    draw_value_mode: mode,
                    mover_draw_values: [0.25, value],
                    root_draw_values: [0.75, value],
                    ..Config::default()
                })?;
                let result = search.run(
                    &mut pos,
                    &mut history,
                    &mut batched_constant(Some(4)),
                    Limits {
                        visits: 128,
                        time: None,
                    },
                    &AtomicBool::new(false),
                )?;
                assert_eq!(result.best_move == draw, value == 1.0, "{mode:?} batch {batch_size}");
            }
        }
    }
    Ok(())
}

#[test]
fn hand_repetition_can_score_a_leaf_without_proving_it() -> Result<()> {
    for (hand, line, outcome) in [
        ("P", &["P*5b", "5a5b", "5i5h", "5b4a", "5h5i", "4a5a"][..], Outcome::Loss),
        (
            "p",
            &[
                "5i5h", "P*5g", "5h5g", "5a5b", "5g5h", "5b4a", "5h5i", "4a5a",
            ][..],
            Outcome::Win,
        ),
    ] {
        let mut pos = Position::new();
        pos.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 b {hand} 1"))?;
        let mut history = History::new(&pos);
        let (last, prefix) = line.split_last().unwrap();
        for mv in prefix {
            play(&mut pos, &mut history, mv);
        }
        let mv = pos.to_move(Move::from_usi(last).unwrap()).unwrap();
        let label = make_move_label(mv, pos.side_to_move());
        for batch_size in [1, 4] {
            for mode in [
                HandRepetitionMode::Disabled,
                HandRepetitionMode::LeafValue,
                HandRepetitionMode::Proven,
            ] {
                let mut evaluator = batched_constant(Some(4));
                evaluator.preferred.push(label);
                let mut search = Search::new(Config {
                    batch_size,
                    hand_repetition: mode,
                    ..Config::default()
                })?;
                let result = search.run(
                    &mut pos,
                    &mut history,
                    &mut evaluator,
                    Limits {
                        visits: 2,
                        time: None,
                    },
                    &AtomicBool::new(false),
                )?;
                let child = &search.nodes[1];
                assert_eq!(child.outcome, (mode == HandRepetitionMode::Proven).then_some(outcome));
                assert_eq!(
                    result.evaluations,
                    if mode == HandRepetitionMode::Disabled {
                        2
                    } else {
                        1
                    }
                );
                if mode != HandRepetitionMode::Disabled {
                    assert_eq!(child.value_sum, if outcome == Outcome::Win { 1.0 } else { 0.0 });
                }
                assert_eq!(
                    result.outcome,
                    (mode == HandRepetitionMode::Proven && outcome == Outcome::Loss)
                        .then_some(Outcome::Win)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn optional_promotion_pruning_matches_legal_move_sets() -> Result<()> {
    let search = Search::new(Config {
        generate_all_legal_moves: false,
        ..Config::default()
    })?;
    for (sfen, expected) in [
        (
            "k8/9/9/2BPLSR2/9/9/9/9/4K4 b - 1",
            "3d1d 3d2d 3d3a+ 3d3b+ 3d3c+ 3d3e 3d3f 3d3g 3d3h 3d3i 4d3c 4d3c+ 4d3e \
             4d4c 4d4c+ 4d5c 4d5c+ 4d5e 5d5a+ 5d5b+ 5d5c 5d5c+ 5i4h 5i4i 5i5h 5i6h 5i6i \
             6d6c+ 7d2i 7d3h 7d4a+ 7d4g 7d5b+ 7d5f 7d6c+ 7d6e 7d8c+ 7d8e 7d9b+ 7d9f",
        ),
        (
            "k8/9/r3K4/1LBP1SR2/9/9/9/9/9 b G 1",
            "5c4b 5c5b 5c5d 5c6b 6d6c+ 7d6c+ 7d8c+ 8d8c 8d8c+ G*6c G*7c G*8c",
        ),
    ] {
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
        let mut moves = MoveList::new();
        search.generate_moves(&pos, &mut moves);
        let mut actual = moves.iter().map(|mv| mv.to_usi()).collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(actual, expected.split_whitespace().collect::<Vec<_>>(), "{sfen}");
    }
    Ok(())
}

#[test]
fn history_window_repetition_adjudicates_new_leaves_across_the_root_boundary() -> Result<()> {
    for (sfen, moves, expected) in [
        ("4k4/9/9/9/9/9/9/9/4K4 b - 1", "5i6i 5a6a 6i5i 6a5a", Outcome::Draw),
        ("4k4/5R3/9/9/9/9/9/9/K8 b - 1", "4b5b 5a4a 5b4b 4a5a", Outcome::Loss),
        ("4k4/4R4/9/9/9/9/9/9/K8 w - 1", "5a4a 5b4b 4a5a 4b5b", Outcome::Win),
        ("4k4/9/9/9/9/9/9/9/4K4 b P 1", "P*5b 5a5b 5i5h 5b4a 5h5i 4a5a", Outcome::Loss),
        (
            "4k4/9/9/9/9/9/9/9/4K4 b p 1",
            "5i5h P*5g 5h5g 5a5b 5g5h 5b4a 5h5i 4a5a",
            Outcome::Win,
        ),
    ] {
        for batch_size in [1, 4] {
            let mut pos = Position::new();
            pos.set_sfen(sfen)?;
            let mut history = History::new(&pos);
            let moves: Vec<_> = moves.split_whitespace().collect();
            let (last, prefix) = moves.split_last().unwrap();
            for mv in prefix {
                play(&mut pos, &mut history, mv);
            }
            let last_move = pos.to_move(Move::from_usi(last).unwrap()).unwrap();
            let mut evaluator = batched_constant(Some(4));
            evaluator.preferred.push(make_move_label(last_move, pos.side_to_move()));
            let mut search = Search::new(Config {
                history_window_repetition: true,
                outgoing_visit_stats: true,
                batch_size,
                ..Config::default()
            })?;
            search.reuse_for_next_run(0);
            let limits = Limits {
                visits: 1,
                time: None,
            };
            let stop = AtomicBool::new(false);
            let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
            let child = search.child_after(0, last_move).unwrap();
            assert_eq!(search.nodes[child].outcome, Some(expected));
            assert_eq!(search.nodes[child].terminal_scope, TerminalScope::NonRoot);
            assert_eq!(result.evaluations, 1);
            play(&mut pos, &mut history, last);
            assert_eq!(history.history_window_repetition(&pos), Some(expected));
            assert_eq!(history.outcome(), None);
            search.reuse_for_next_run(0);
            search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
            assert!(search.nodes[0].expanded);
            assert_eq!(search.nodes[0].terminal_scope, TerminalScope::Position);
            assert!(search.reuse_diagnostics().contains("discard_repetition_result=0"));
        }
    }
    Ok(())
}

#[test]
fn history_window_repetition_uses_the_nearest_comparable_hand_before_an_older_equal_position()
-> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b P 1")?;
    let mut history = History::new(&pos);
    let first_key = pos.key();
    for mv in [
        "P*5b", "5a5b", "5i5h", "5b4a", "5h5i", "4a5a", "5i5h", "P*5g", "5h5g", "5a5b", "5g5h",
        "5b4a", "5h5i", "4a5a",
    ] {
        play(&mut pos, &mut history, mv);
    }
    assert_eq!(pos.key(), first_key);
    assert_eq!(history.history_window_repetition(&pos), Some(Outcome::Win));
    Ok(())
}

#[test]
fn twofold_repetition_respects_root_boundary_and_continuous_checks() -> Result<()> {
    for (sfen, moves, expected) in [
        ("4k4/9/9/9/9/9/9/9/4K4 b - 1", ["5i6i", "5a6a", "6i5i", "6a5a"], Outcome::Draw),
        ("4k4/5R3/9/9/9/9/9/9/K8 b - 1", ["4b5b", "5a4a", "5b4b", "4a5a"], Outcome::Loss),
        ("4k4/4R4/9/9/9/9/9/9/K8 w - 1", ["5a4a", "5b4b", "4a5a", "4b5b"], Outcome::Win),
    ] {
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
        let mut history = History::new(&pos);
        for mv in moves {
            play(&mut pos, &mut history, mv);
        }
        for enabled in [false, true] {
            let mut search = Search::new(Config {
                twofold_repetition: enabled,
                ..Config::default()
            })?;
            search.push_node();
            search.push_node();
            for depth in [0, 3, 4] {
                search.path.resize(depth, 0);
                let index = usize::from(depth != 0);
                search.set_terminal(index, &pos, &history, false);
                assert_eq!(
                    search.nodes[index].outcome,
                    (enabled && depth == 4).then_some(expected)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn search_adjudicates_twofold_only_when_the_cycle_starts_in_the_tree() -> Result<()> {
    for (sfen, moves, prefix, expected) in [
        (
            "4k4/9/9/9/9/9/9/9/4K4 b - 1",
            ["5i6i", "5a4a", "6i5i", "4a5a"],
            0,
            Some(Outcome::Draw),
        ),
        ("4k4/9/9/9/9/9/9/9/4K4 b - 1", ["5i6i", "5a4a", "6i5i", "4a5a"], 1, None),
        (
            "4k4/5R3/9/9/9/9/9/9/K8 b - 1",
            ["4b5b", "5a4a", "5b4b", "4a5a"],
            0,
            Some(Outcome::Loss),
        ),
    ] {
        for batch_size in [1, 4] {
            let mut pos = Position::new();
            pos.set_sfen(sfen)?;
            let mut history = History::new(&pos);
            for text in &moves[..prefix] {
                play(&mut pos, &mut history, text);
            }
            let mut evaluator = batched_constant(Some(4));
            let mut replay = pos.clone();
            let mut line = Vec::new();
            for text in &moves[prefix..] {
                let mv = replay.to_move(Move::from_usi(text).unwrap()).unwrap();
                evaluator.preferred.push(make_move_label(mv, replay.side_to_move()));
                line.push(mv);
                replay.do_move(mv, replay.gives_check(mv));
            }
            let mut search = Search::new(Config {
                twofold_repetition: true,
                draw_value_mode: DrawValueMode::Mover,
                batch_size,
                max_depth: line.len(),
                ..Config::default()
            })?;
            search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 64,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            assert_eq!(search.batch.is_some(), batch_size > 1);
            let mut index = 0;
            let mut parent = 0;
            for mv in line {
                parent = index;
                let node = &search.nodes[index];
                index = search.edges[node.first_edge..node.first_edge + node.edge_count]
                    .iter()
                    .find(|edge| edge.mv == mv)
                    .unwrap()
                    .child
                    .expect("cycle was visited");
            }
            assert_eq!(search.nodes[index].outcome, expected);
            assert_eq!(search.nodes[index].expanded, expected.is_none());
            if expected == Some(Outcome::Loss) {
                assert_eq!(search.nodes[parent].outcome, Some(Outcome::Win));
            }
        }
    }
    Ok(())
}

#[test]
fn twofold_window_includes_the_position_sixteen_plies_back() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
    let mut history = History::new(&pos);
    let cycle = [
        "5i6i", "5a6a", "6i7i", "6a7a", "7i8i", "7a8a", "8i8h", "8a8b", "8h7h", "8b7b", "7h6h",
        "7b6b", "6h5h", "6b5b", "5h5i", "5b5a",
    ];
    for mv in cycle {
        play(&mut pos, &mut history, mv);
    }
    assert_eq!(history.tree_repetition(15), None);
    assert_eq!(history.tree_repetition(16), Some(Outcome::Draw));
    assert_eq!(history.history_window_repetition(&pos), Some(Outcome::Draw));
    history.undo_last_move(&mut pos).unwrap();
    history.undo_last_move(&mut pos).unwrap();
    for mv in ["5h4h", "5b4b", "4h5i", "4b5a"] {
        play(&mut pos, &mut history, mv);
    }
    assert_eq!(pos.game_ply(), 19);
    assert_eq!(history.history_window_repetition(&pos), None);
    Ok(())
}

#[test]
fn visit_lead_respects_the_minimum_and_remaining_visits() {
    let ms = Duration::from_millis;
    let clock = ClockBudget {
        base_time: ms(100),
        remaining: Duration::from_secs(30),
        minimum: ms(30),
        maximum: ms(300),
        deadline: ms(400),
        early_stop: true,
        compare_converging_lines: false,
        lcb_early_stop: false,
        distribution: Default::default(),
        extend: false,
    };
    let mut budget = ClockLimits {
        limits: Limits {
            visits: u64::MAX,
            time: Some(ms(100)),
        },
        clock: Some(clock),
    };
    let edge = |visits| Edge {
        mv: Move::NONE,
        prior: 0.5,
        child: None,
        visits,
        value_sum: 0.0,
    };
    let mut candidates = [edge(90), edge(5), edge(5)];
    candidates[0].child = Some(0);
    let mut lost = Node::new();
    lost.outcome = Some(Outcome::Win);
    assert!(!budget.clock_expired(ms(83), &candidates, &[lost], None, |_, _| false));
    let lead = [edge(350), edge(50)];
    assert!(!budget.clock_expired(ms(30), &lead, &[], Some((100, ms(10))), |_, _| false));
    assert!(budget.clock_expired(ms(30), &lead, &[], Some((100, ms(30))), |_, _| false));
    let leaders = [edge(90), edge(10)];
    assert!(!budget.clock_expired(ms(29), &leaders[..1], &[], None, |_, _| false));
    assert!(budget.clock_expired(ms(30), &leaders[..1], &[], None, |_, _| false));
    assert!(!budget.clock_expired(ms(50), &leaders, &[], None, |_, _| false));
    assert!(budget.clock_expired(ms(60), &leaders, &[], None, |_, _| false));
    assert!(!budget.clock_expired(ms(99), &[edge(50), edge(50)], &[], None, |_, _| false));
}

#[test]
fn close_visits_or_reversed_values_extend_once_within_both_caps() {
    let ms = Duration::from_millis;
    for (second_visits, second_value, maximum, deadline, expected) in [
        (50, 0.4, 250, 300, 200),
        (25, 0.7, 170, 300, 170),
        (50, 0.4, 300, 150, 150),
        (40, 0.4, 300, 300, 100),
        (0, 1.0, 300, 300, 100),
    ] {
        let clock = ClockBudget {
            base_time: ms(100),
            remaining: Duration::from_secs(30),
            minimum: ms(10),
            maximum: ms(maximum),
            deadline: ms(deadline),
            early_stop: false,
            compare_converging_lines: false,
            lcb_early_stop: false,
            distribution: Default::default(),
            extend: true,
        };
        let mut budget = ClockLimits {
            limits: Limits {
                visits: u64::MAX,
                time: Some(ms(100)),
            },
            clock: Some(clock),
        };
        let edge = |visits, mean| Edge {
            mv: Move::NONE,
            prior: 0.5,
            child: None,
            visits,
            value_sum: visits as f64 * mean,
        };
        let edges = [edge(second_visits, second_value), edge(60, 0.5)];
        assert_eq!(budget.clock_expired(ms(100), &edges, &[], None, |_, _| false), expected == 100);
        assert_eq!(budget.limits.time, Some(ms(expected)));
        if expected > 100 {
            assert!(!budget.clock.unwrap().extend);
            assert!(budget.clock_expired(ms(expected), &edges, &[], None, |_, _| false));
        }
    }
}

#[test]
fn forced_reply_stops_after_root_expansion_in_scalar_and_batch_search() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("r8/9/9/9/9/9/2k6/9/K8 b - 1")?;
    let mut history = History::new(&pos);
    let time = Duration::from_secs(60);
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            ..Config::default()
        })?;
        let mut evaluator = Hashed {
            capacity: Some(batch_size),
        };
        let budget = ClockLimits {
            limits: Limits {
                visits: 32,
                time: Some(time),
            },
            clock: Some(ClockBudget {
                base_time: time,
                remaining: Duration::from_secs(30),
                minimum: Duration::ZERO,
                maximum: time,
                deadline: time,
                early_stop: true,
                compare_converging_lines: false,
                lcb_early_stop: false,
                distribution: Default::default(),
                extend: false,
            }),
        };
        let result =
            search.run(&mut pos, &mut history, &mut evaluator, budget, &AtomicBool::new(false))?;
        assert_eq!(result.visits, 1);
        assert_eq!(result.evaluations, 1);
        assert_eq!(result.best_move.to_usi(), "9i8i");
    }
    Ok(())
}

#[test]
fn visit_lead_replay_keeps_the_full_budget_move() -> Result<()> {
    let total = Duration::from_millis(400);
    for moves in [
        &[][..],
        &[
            "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b",
        ],
    ] {
        let (mut pos, mut history) = root();
        for usi in moves {
            play(&mut pos, &mut history, usi);
        }
        let mut search = Search::new(Config::default())?;
        let mut evaluator = Hashed { capacity: None };
        let mut clock = ClockLimits {
            limits: Limits {
                visits: u64::MAX,
                time: Some(total),
            },
            clock: Some(ClockBudget {
                base_time: total,
                remaining: Duration::from_secs(30),
                minimum: Duration::ZERO,
                maximum: total,
                deadline: total,
                early_stop: true,
                compare_converging_lines: false,
                lcb_early_stop: false,
                distribution: Default::default(),
                extend: false,
            }),
        };
        let mut compare = clock;
        compare.clock.as_mut().unwrap().compare_converging_lines = true;
        let mut stopped_with_comparison = None;
        let mut stopped: Option<(u64, Move)> = None;
        for visits in [300, 350, 375, 390, 395, 398, 400] {
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits { visits, time: None },
                &AtomicBool::new(false),
            )?;
            let root = &search.nodes[0];
            let edges = &search.edges[root.first_edge..root.first_edge + root.edge_count];
            if stopped_with_comparison.is_none()
                && compare.clock_expired(
                    Duration::from_millis(visits),
                    edges,
                    &search.nodes,
                    None,
                    |a, b| {
                        search.lines_converge(&mut pos, root.first_edge + a, root.first_edge + b)
                    },
                )
            {
                stopped_with_comparison = Some((visits, result.best_move));
            }
            if visits == 400 {
                let (at, best) = stopped.expect("visit lead before the full budget");
                assert_eq!(best, result.best_move);
                let (compared_at, compared_move) = stopped_with_comparison.unwrap();
                println!(
                    "PV comparison: {compared_at}/400 visits, bestmove {}",
                    compared_move.to_usi()
                );
                assert_eq!(best, compared_move);
                println!("ply {}: {at}/400 visits, bestmove {}", pos.game_ply(), best.to_usi());
            } else if stopped.is_none()
                && clock.clock_expired(
                    Duration::from_millis(visits),
                    edges,
                    &search.nodes,
                    None,
                    |_, _| false,
                )
            {
                stopped = Some((visits, result.best_move));
            }
        }
    }
    Ok(())
}

#[test]
fn converging_lines_use_the_third_move_after_one_eighth() -> Result<()> {
    fn line(search: &mut Search, pos: &mut Position, moves: &[&str]) -> usize {
        let mut first = None;
        let mut previous: Option<usize> = None;
        let mut played = Vec::new();
        for text in moves {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            let index = search.edges.len();
            if let Some(parent) = previous {
                let child = search.nodes.len();
                search.push_node();
                search.nodes[child].first_edge = index;
                search.nodes[child].edge_count = 1;
                search.edges[parent].child = Some(child);
            }
            search.edges.push(Edge {
                mv,
                visits: 1,
                value_sum: 0.5,
                prior: 1.0,
                child: None,
            });
            first.get_or_insert(index);
            previous = Some(index);
            pos.do_move(mv, pos.gives_check(mv));
            played.push(mv);
        }
        for mv in played.into_iter().rev() {
            pos.undo_move(mv);
        }
        first.unwrap()
    }
    let mut search = Search::new(Config::default())?;
    let (mut pos, _) = root();
    let original = pos.to_sfen();
    let a = line(&mut search, &mut pos, &["7g7f", "3c3d", "2g2f", "8c8d"]);
    let b = line(&mut search, &mut pos, &["2g2f", "8c8d", "7g7f", "3c3d"]);
    let c = line(&mut search, &mut pos, &["2g2f", "8c8d"]);
    assert!(search.lines_converge(&mut pos, a, b));
    assert!(!search.lines_converge(&mut pos, a, c));
    assert_eq!(pos.to_sfen(), original);
    let ms = Duration::from_millis;
    let edges = [55, 44, 1].map(|visits| Edge {
        mv: Move::NONE,
        child: None,
        visits,
        value_sum: 0.0,
        prior: 0.3,
    });
    let mut budget = ClockLimits {
        limits: Limits {
            visits: u64::MAX,
            time: Some(ms(100)),
        },
        clock: Some(ClockBudget {
            base_time: ms(100),
            remaining: Duration::from_secs(30),
            minimum: ms(0),
            maximum: ms(200),
            deadline: ms(200),
            early_stop: true,
            extend: false,
            compare_converging_lines: true,
            lcb_early_stop: false,
            distribution: Default::default(),
        }),
    };
    assert!(!budget.clock_expired(ms(11), &edges, &[], None, |_, _| panic!("too early")));
    assert!(!budget.clock_expired(ms(70), &edges, &[], None, |_, _| false));
    assert!(budget.clock_expired(ms(70), &edges, &[], None, |a, b| (a, b) == (0, 1)));
    Ok(())
}

#[test]
fn distribution_clock_samples_completed_visits_and_caps_the_scaled_budget() {
    let ms = Duration::from_millis;
    let clock = ClockBudget {
        base_time: ms(100),
        remaining: Duration::from_secs(30),
        minimum: ms(60),
        maximum: ms(300),
        deadline: ms(200),
        early_stop: false,
        extend: false,
        compare_converging_lines: false,
        lcb_early_stop: false,
        distribution: DistributionClock {
            interval: 10,
            min_gain: 0.0001,
            scale_time: true,
        },
    };
    let mut budget = ClockLimits {
        limits: Limits {
            visits: u64::MAX,
            time: Some(ms(100)),
        },
        clock: Some(clock),
    };
    let mut sample = DistributionSample {
        visits: [0; MAX_MOVES],
        total: 0,
        extended: false,
    };
    let edges = |a, b| {
        [a, b].map(|visits| Edge {
            mv: Move::NONE,
            visits,
            child: None,
            value_sum: 0.0,
            prior: 0.5,
        })
    };
    assert!(!sample.update(&mut budget, clock, &edges(4, 4), ms(10)));
    assert_eq!(budget.limits.time, Some(ms(100)));
    assert!(!sample.update(&mut budget, clock, &edges(10, 0), ms(20)));
    assert_eq!(budget.limits.time, Some(ms(200)));
    assert!(!sample.update(&mut budget, clock, &edges(10, 10), ms(30)));
    assert_eq!(budget.limits.time, Some(ms(60)));
    assert!(!sample.update(&mut budget, clock, &edges(15, 15), ms(50)));
    assert!(sample.update(&mut budget, clock, &edges(20, 20), ms(60)));
}

#[test]
fn distribution_stop_uses_completed_scalar_and_batch_visits() -> Result<()> {
    let (mut pos, mut history) = root();
    let time = Duration::from_secs(60);
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            ..Default::default()
        })?;
        let mut evaluator = Hashed {
            capacity: Some(batch_size),
        };
        let mut budget = ClockLimits {
            limits: Limits {
                visits: 400,
                time: Some(time),
            },
            clock: Some(ClockBudget {
                base_time: time,
                remaining: Duration::from_secs(30),
                minimum: Duration::ZERO,
                maximum: time,
                deadline: time,
                early_stop: false,
                extend: false,
                compare_converging_lines: false,
                lcb_early_stop: false,
                distribution: DistributionClock {
                    interval: 100,
                    min_gain: 1.0,
                    scale_time: false,
                },
            }),
        };
        let stop = AtomicBool::new(false);
        let result = search.run(&mut pos, &mut history, &mut evaluator, budget, &stop)?;
        assert!((201..=207).contains(&result.visits));
        budget.clock = None;
        let full = search.run(&mut pos, &mut history, &mut evaluator, budget, &stop)?;
        assert_eq!(full.visits, 400);
        println!(
            "batch {batch_size}: {}/{} visits, bestmove {} / {}",
            result.visits,
            full.visits,
            result.best_move.to_usi(),
            full.best_move.to_usi()
        );
    }
    Ok(())
}

#[test]
fn extension_uses_remaining_time_at_the_scaled_budget() {
    let secs = Duration::from_secs;
    for (base, prior, scaled, expected) in [(4, 0.01, 16, 16), (16, 0.5, 8, 16)] {
        let clock = ClockBudget {
            base_time: secs(base),
            remaining: secs(30),
            minimum: Duration::ZERO,
            maximum: secs(30),
            deadline: secs(30),
            early_stop: false,
            compare_converging_lines: false,
            lcb_early_stop: false,
            extend: true,
            distribution: DistributionClock {
                interval: 1,
                scale_time: true,
                ..Default::default()
            },
        };
        let mut budget = ClockLimits {
            limits: Limits {
                visits: u64::MAX,
                time: Some(secs(base * 2).min(clock.deadline)),
            },
            clock: Some(clock),
        };
        let mut sample = DistributionSample {
            visits: [0; MAX_MOVES],
            total: 0,
            extended: false,
        };
        let edges = [prior, prior, 1.0 - 2.0 * prior].map(|p| Edge {
            mv: Move::NONE,
            prior: p,
            child: None,
            visits: u64::from(p == prior),
            value_sum: 0.0,
        });
        assert!(!sample.update(&mut budget, clock, &edges, secs(scaled)));
        assert_eq!(budget.limits.time, Some(secs(scaled)));
        assert_eq!(
            budget.clock_expired(secs(scaled), &edges, &[], None, |_, _| false),
            expected == scaled
        );
        assert_eq!(budget.limits.time, Some(secs(expected)));
    }
}

#[test]
fn completed_inference_rescales_before_the_soft_deadline_in_scalar_and_batch() -> Result<()> {
    let ms = Duration::from_millis;
    struct TimedEvaluator<'a> {
        calls: usize,
        stop_on_second: Option<&'a AtomicBool>,
    }
    impl TimedEvaluator<'_> {
        fn complete(&mut self) {
            self.calls += 1;
            if self.calls == 2
                && let Some(stop) = self.stop_on_second
            {
                stop.store(true, Ordering::Relaxed);
            }
            ELAPSED.set(Some(Duration::from_millis(match self.calls {
                1 => 10,
                2 => 105,
                3 => 400,
                _ => panic!("evaluation after deadline"),
            })));
        }
    }
    impl Evaluator for TimedEvaluator<'_> {
        fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
            Some(rshogi_dl::InputFormat::StmTokensV1)
        }
        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(2)
        }
        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            logits.fill(0.0);
            self.complete();
            Ok(0.5)
        }
        fn evaluate_encoded_batch(
            &mut self,
            _: rshogi_dl::EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            logits.fill(0.0);
            values.fill(0.5);
            self.complete();
            Ok(())
        }
    }
    for batch_size in [1, 2] {
        let clock = ClockBudget {
            base_time: ms(100),
            remaining: ms(400),
            minimum: ms(0),
            maximum: ms(500),
            deadline: ms(400),
            early_stop: false,
            compare_converging_lines: false,
            lcb_early_stop: false,
            extend: false,
            distribution: DistributionClock {
                interval: 1,
                scale_time: true,
                ..Default::default()
            },
        };
        let limits = ClockLimits {
            limits: Limits {
                visits: 20,
                time: Some(ms(100)),
            },
            clock: Some(clock),
        };
        let (mut pos, mut history) = root();
        let mut search = Search::new(Config {
            batch_size,
            ..Default::default()
        })?;
        for (deadline, interrupt, calls) in [
            (Some(400), false, 3),
            (None, false, 2),
            (Some(105), false, 2),
            (Some(400), true, 2),
        ] {
            let stop = AtomicBool::new(false);
            let mut evaluator = TimedEvaluator {
                calls: 0,
                stop_on_second: interrupt.then_some(&stop),
            };
            let mut budget = limits;
            budget.clock = deadline.map(|d| ClockBudget {
                deadline: ms(d),
                ..clock
            });
            ELAPSED.set(Some(ms(0)));
            let result = search.run(&mut pos, &mut history, &mut evaluator, budget, &stop);
            ELAPSED.set(None);
            assert_eq!(result?.visits, 1 + (calls - 1) * batch_size as u64);
            assert_eq!(evaluator.calls, calls as usize);
            if interrupt || deadline == Some(105) {
                assert_eq!(search.distribution_sample.as_ref().unwrap().total, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn inconsistent_public_clock_returns_an_error() -> Result<()> {
    let ms = Duration::from_millis;
    let (mut pos, mut history) = root();
    let mut search = Search::new(Config::default())?;
    for (time, maximum, deadline) in [
        (None, 300, 300),
        (Some(50), 100, 300),
        (Some(80), 90, 300),
        (Some(200), 150, 300),
        (Some(200), 300, 150),
    ] {
        let budget = ClockLimits {
            limits: Limits {
                visits: 10,
                time: time.map(ms),
            },
            clock: Some(ClockBudget {
                base_time: ms(100),
                remaining: ms(300),
                minimum: ms(100),
                maximum: ms(maximum),
                deadline: ms(deadline),
                early_stop: false,
                extend: false,
                compare_converging_lines: false,
                lcb_early_stop: false,
                distribution: DistributionClock {
                    interval: 1,
                    scale_time: true,
                    ..Default::default()
                },
            }),
        };
        assert!(
            search
                .run(
                    &mut pos,
                    &mut history,
                    &mut batched_constant(None),
                    budget,
                    &AtomicBool::new(false)
                )
                .is_err()
        );
    }
    Ok(())
}

fn root_with_means(means: &[(u64, f64)]) -> Result<Search> {
    let mut search = Search::new(Config::default())?;
    search.push_node();
    search.nodes[0].edge_count = means.len();
    search.nodes[0].expanded = true;
    for &(visits, mean) in means {
        search.edges.push(Edge {
            mv: Move::NONE,
            prior: 0.0,
            child: None,
            visits,
            value_sum: mean * visits as f64,
        });
    }
    Ok(search)
}

#[test]
fn ponder_reply_uses_final_selection_at_the_predicted_position() -> Result<()> {
    let (mut pos, mut history) = root();
    let predicted = pos.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
    play(&mut pos, &mut history, "7g7f");
    let replies = ["3c3d", "8c8d"].map(|mv| pos.to_move(Move::from_usi(mv).unwrap()).unwrap());
    let mut search = root_with_means(&[(1, 0.5), (100, 0.5), (70, 0.8)])?;
    search.push_node();
    search.nodes[0].edge_count = 1;
    search.edges[0].mv = predicted;
    search.edges[0].child = Some(1);
    search.nodes[1].first_edge = 1;
    search.nodes[1].edge_count = 2;
    search.nodes[1].visits = 170;
    search.edges[1].mv = replies[0];
    search.edges[2].mv = replies[1];
    search.config.best_move_mode = BestMoveMode::VisitGatedQ;
    assert_eq!(search.reply_after(predicted, &pos, &history).0, replies[1]);
    search.config.random_ply = pos.game_ply() as u32;
    OPENING_DRAW.set(Some(0.0));
    let (best, value, pv) = search.reply_after(predicted, &pos, &history);
    OPENING_DRAW.set(None);
    assert_eq!((best, value, pv), (replies[0], Some(0.5), vec![replies[0]]));
    Ok(())
}

#[test]
fn opening_lottery_stops_at_first_low_mean_in_visit_order() -> Result<()> {
    let mut search = root_with_means(&[(5, 1.0), (8, 0.375), (10, 0.5), (7, 0.25)])?;
    search.config.random_cutoff = 125;
    search.config.random_cutoff_drop = 125;
    search.config.random_temperature = 1000;
    assert_eq!(search.random_edge(0, 1, || 0.55), Some(2));
    assert_eq!(search.random_edge(0, 2, || 0.56), Some(1));
    assert_eq!(search.random_edge(0, 2, || 0.999), Some(1));
    assert_eq!(search.random_edge(0, 3, || 0.999), Some(2));
    Ok(())
}

#[test]
fn proof_bounds_invert_across_plies_and_solve_a_draw() -> Result<()> {
    let mut search = Search::new(Config {
        outcome_bounds: true,
        ..Config::default()
    })?;
    for _ in 0..4 {
        search.push_node();
    }
    // 親には引き分けの手と、相手に引き分け以上を保証する手がある。
    for child in [Some(1), Some(2), Some(3), None] {
        search.edges.push(Edge {
            child,
            mv: Move::NONE,
            visits: 0,
            value_sum: 0.0,
            prior: 0.0,
        });
    }
    search.nodes[1].outcome = Some(Outcome::Draw);
    search.nodes[3].outcome = Some(Outcome::Draw);
    for (i, start) in [(2, 2), (0, 0)] {
        search.nodes[i].expanded = true;
        search.nodes[i].first_edge = start;
        search.nodes[i].edge_count = 2;
        search.propagate_outcome(i);
    }
    let proof = search.proofs.as_ref().unwrap()[2];
    assert_eq!((proof.lower, proof.upper), (0, 1));
    search.edges[0].visits = 1;
    search.edges[0].value_sum = 0.5;
    search.edges[1].visits = 100;
    search.edges[1].value_sum = 50.0;
    assert_eq!(search.random_edge(0, 1, || 0.0), Some(0));
    assert_eq!(search.best_edge(0), Some(0));
    assert_eq!(search.nodes[2].outcome, None);
    assert_eq!(search.nodes[0].outcome, Some(Outcome::Draw));
    Ok(())
}

#[cfg(target_pointer_width = "32")]
#[test]
fn tree_memory_mib_overflow_returns_an_error() {
    let error = Search::new(Config {
        tree_memory_mb: 4096,
        ..Config::default()
    })
    .err()
    .expect("4 GiB does not fit in a 32-bit usize");
    assert_eq!(error.to_string(), "tree memory size overflow");
}

#[test]
fn selective_proof_backup_matches_rescanning_every_parent_edge() -> Result<()> {
    let make_tree = || -> Result<Search> {
        let mut search = Search::new(Config {
            outcome_bounds: true,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        for _ in 0..9 {
            search.push_node();
        }
        for (node, start) in [(0, 0), (1, 2), (3, 4), (4, 6)] {
            search.nodes[node].expanded = true;
            search.nodes[node].first_edge = start;
            search.nodes[node].edge_count = 2;
        }
        for child in 1..9 {
            search.edges.push(Edge {
                child: Some(child),
                mv: Move::NONE,
                visits: 0,
                value_sum: 0.0,
                prior: 0.5,
            });
        }
        Ok(search)
    };
    let mut selective = make_tree()?;
    let mut full_scan = make_tree()?;
    let proof_state = |search: &Search| {
        search
            .proofs
            .as_ref()
            .unwrap()
            .iter()
            .zip(&search.nodes)
            .map(|(proof, node)| (proof.lower, proof.upper, proof.distance, node.outcome))
            .collect::<Vec<_>>()
    };
    for (path, outcome, root_bounds) in [
        (&[0, 2, 5][..], None, (-1, 1)),
        (&[0, 2, 4][..], Some(Outcome::Draw), (-1, 1)),
        (&[0, 3, 6][..], Some(Outcome::Draw), (0, 1)),
        (&[1][..], None, (0, 1)),
        (&[0, 2, 5][..], Some(Outcome::Loss), (0, 1)),
        (&[0, 3, 7][..], Some(Outcome::Loss), (1, 1)),
    ] {
        let leaf = path.last().unwrap() + 1;
        selective.nodes[leaf].outcome = outcome;
        full_scan.nodes[leaf].outcome = outcome;
        let mut correction = ValueCorrection::default();
        for depth in (0..path.len()).rev() {
            let incoming = depth.checked_sub(1).map(|i| path[i]);
            selective.back_up_edge(incoming, path[depth], depth, 0.5, &mut correction);
            full_scan.propagate_outcome(incoming.map_or(0, |edge| edge + 1));
        }
        assert_eq!(proof_state(&selective), proof_state(&full_scan), "{path:?}");
        let root = selective.proofs.as_ref().unwrap()[0];
        assert_eq!((root.lower, root.upper), root_bounds);
    }
    assert_eq!(proof_state(&selective)[0], (1, 1, 3, Some(Outcome::Win)));
    Ok(())
}

#[test]
fn proven_mean_replaces_prior_visits_in_both_search_paths() -> Result<()> {
    for batch_size in [1, 4] {
        let mut pos = Position::new();
        pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
        let mut history = History::new(&pos);
        let mate = pos.to_move(Move::from_usi("G*1b").unwrap()).unwrap();
        let mut evaluator = batched_constant(Some(batch_size));
        evaluator.preferred = vec![make_move_label(mate, pos.side_to_move())];
        let mut search = Search::new(Config {
            correct_proven_values: true,
            prefer_mate_distance: true,
            stdev_scale: 0.1,
            batch_size,
            ..Config::default()
        })?;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 200,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.best_move, mate);
        assert_eq!(result.outcome, Some(Outcome::Win));
        assert_eq!(search.nodes[0].value_sum, result.visits as f64);
        assert_eq!(search.centered_squares.as_ref().unwrap()[0], result.visits as f64 * 0.25);
        assert_eq!(search.proofs.as_ref().unwrap()[0].distance, 1);
    }
    Ok(())
}

#[test]
fn proven_distance_precedes_visits_for_wins_and_losses() -> Result<()> {
    let mut search = root_with_means(&[(10, 1.0), (20, 1.0)])?;
    search.config.prefer_mate_distance = true;
    search.proofs = Some(vec![Proof::UNKNOWN]);
    for i in 1..=2 {
        search.push_node();
        search.edges[i - 1].child = Some(i);
        search.proofs.as_mut().unwrap()[i].distance = (i * 2) as u16;
    }
    for (outcome, expected) in [(Outcome::Loss, 0), (Outcome::Win, 1)] {
        for node in &mut search.nodes[1..] {
            node.outcome = Some(outcome);
        }
        assert_eq!(search.best_edge(0), Some(expected));
    }
    Ok(())
}

#[test]
fn visit_gated_q_uses_strict_threshold_only_below_one_hundred_root_visits() -> Result<()> {
    for (root_visits, candidate_n, q, expected) in [
        (99, 13, 1.0, 0),
        (99, 14, 1.0, 1),
        (100, 13, 1.0, 1),
        (100, 7, 1.0, 0),
        (100, 8, 1.0, 1),
        (100, 40, 0.5, 0),
        (100, 40, 0.45, 0),
        (99, 20, 0.51, 0),
        (100, 20, 0.51, 1),
    ] {
        let mut search = root_with_means(&[(40, 0.5), (candidate_n, q)])?;
        search.config.best_move_mode = BestMoveMode::VisitGatedQ;
        search.nodes[0].visits = root_visits;
        assert_eq!(search.best_edge(0), Some(expected), "{root_visits} {candidate_n} {q}");
        search.push_node();
        search.nodes[1].edge_count = 2;
        assert_eq!(search.best_edge(1), Some(0));
    }
    Ok(())
}

#[test]
fn solving_a_child_corrects_its_incoming_edge_and_unsolved_ancestors() -> Result<()> {
    for outgoing_visit_stats in [false, true] {
        let mut search = root_with_means(&[(2, 0.75), (0, 0.0)])?;
        search.config.correct_proven_values = true;
        search.config.outgoing_visit_stats = outgoing_visit_stats;
        search.centered_squares = Some(vec![0.125]);
        search.nodes[0].visits = 2;
        search.nodes[0].value_sum = 1.5;
        search.push_node();
        search.push_node();
        search.edges[0].child = Some(1);
        search.nodes[1].expanded = true;
        search.nodes[1].first_edge = 2;
        search.nodes[1].edge_count = 1;
        search.nodes[1].static_value = 0.25;
        for _ in 0..2 - usize::from(outgoing_visit_stats) {
            search.record_value(1, 0.25);
        }
        search.nodes[2].outcome = Some(Outcome::Loss);
        search.edges.push(Edge {
            mv: Move::NONE,
            prior: 1.0,
            child: Some(2),
            visits: 0,
            value_sum: 0.0,
        });
        let mut correction = ValueCorrection::default();
        search.back_up_edge(Some(0), 2, 1, 1.0, &mut correction);
        search.back_up_edge(None, 0, 0, 0.0, &mut correction);
        assert_eq!(search.nodes[1].outcome, Some(Outcome::Win));
        assert_eq!(search.nodes[1].value_sum, if outgoing_visit_stats { 2.0 } else { 3.0 });
        assert_eq!(search.edges[0].value_sum, 0.0);
        assert_eq!(search.nodes[0].outcome, None);
        assert_eq!(search.nodes[0].value_sum, 0.0);
        let child_squares = if outgoing_visit_stats { 0.5 } else { 0.75 };
        assert_eq!(search.centered_squares.as_ref().unwrap()[..2], [0.75, child_squares]);
    }
    Ok(())
}

#[test]
fn parent_stats_correct_the_initial_leaf_evaluation_when_the_child_is_proven() -> Result<()> {
    for batch_size in [1, 4] {
        let mut pos = Position::new();
        pos.set_sfen("9/6R1k/6N2/7G1/9/9/9/9/4K4 w G 10")?;
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            batch_size,
            history_window_repetition: true,
            max_game_ply: 11,
            correct_proven_values: true,
            outgoing_visit_stats: true,
            ..Config::default()
        })?;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut batched_constant(Some(batch_size)),
            Limits {
                visits: 200,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.outcome, Some(Outcome::Draw));
        assert_eq!(result.evaluations, 2);
        let (mv, _, visits, q) = search.root_move_diagnostics().next().unwrap();
        assert_eq!(mv.to_usi(), "1b1a");
        assert!(visits > 1);
        assert_eq!(q, Some(0.5));
    }
    Ok(())
}

#[test]
fn opening_lottery_excludes_losses_and_takes_a_proven_win() -> Result<()> {
    let mut search = root_with_means(&[(1, 0.5), (100, 0.5)])?;
    search.push_node();
    search.edges[1].child = Some(1);
    search.nodes[1].outcome = Some(Outcome::Win);
    assert_eq!(search.random_edge(0, 1, || 0.999), Some(0));
    search.nodes[1].outcome = Some(Outcome::Loss);
    assert_eq!(search.random_edge(0, 1, || panic!("proven win")), Some(1));
    Ok(())
}

#[test]
fn opening_lottery_includes_its_last_ply() -> Result<()> {
    for ply in [1, 4, 5] {
        let mut pos = Position::new();
        pos.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 b - {ply}"))?;
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            random_ply: 4,
            ..Default::default()
        })?;
        OPENING_DRAW.set(Some(0.999));
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Constant {
                value: 0.5,
                fail: false,
            },
            Limits {
                visits: 20,
                time: None,
            },
            &AtomicBool::new(false),
        );
        OPENING_DRAW.set(None);
        let result = result?;
        let leader = search.edges[search.best_edge(0).unwrap()].mv;
        let sampled = search.edges[search.random_edge(0, ply, || 0.999).unwrap()].mv;
        assert_ne!(leader, sampled);
        assert_eq!(result.best_move, if ply <= 4 { sampled } else { leader });
        assert_eq!(result.pv.first(), Some(&result.best_move));
    }
    Ok(())
}

#[test]
fn outcome_bounds_respect_mover_draws_in_scalar_and_batch_search() -> Result<()> {
    for batch_size in [1, 4] {
        for mode in [DrawValueMode::Fixed, DrawValueMode::Mover] {
            let mut pos = Position::new();
            pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
            let mut history = History::new(&pos);
            let mut search = Search::new(Config {
                batch_size,
                outcome_bounds: true,
                draw_value_mode: mode,
                max_game_ply: 2,
                ..Default::default()
            })?;
            let mut evaluator = batched_constant(Some(batch_size));
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 100,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            assert_eq!(!evaluator.batches.is_empty(), batch_size > 1);
            let expected = (mode == DrawValueMode::Fixed).then_some(Outcome::Draw);
            let exact_children: Vec<_> = search.edges[..search.nodes[0].edge_count]
                .iter()
                .filter_map(|edge| edge.child)
                .filter(|&child| {
                    let proof = search.proofs.as_ref().unwrap()[child];
                    (proof.lower, proof.upper) == (0, 0)
                })
                .collect();
            assert!(!exact_children.is_empty());
            for child in exact_children {
                assert_eq!(search.nodes[child].outcome, expected);
            }
            let proof = search.proofs.as_ref().unwrap()[0];
            assert_eq!((proof.lower, proof.upper), (0, 0));
            assert_eq!(result.outcome, expected);
        }
    }
    Ok(())
}

#[test]
fn visit_gated_q_breaks_visit_ties_by_root_q_and_scores_proven_draws_exactly() -> Result<()> {
    let mut search = root_with_means(&[(100, 0.50), (100, 0.55), (30, 0.56)])?;
    search.nodes[0].visits = 230;
    search.edges[0].prior = 0.6;
    assert_eq!(search.best_edge(0), Some(0));
    search.config.best_move_mode = BestMoveMode::VisitGatedQ;
    assert_eq!(search.best_edge(0), Some(1));
    search.push_node();
    search.edges[2].child = Some(1);
    search.nodes[1].outcome = Some(Outcome::Draw);
    search.config.draw_value_mode = DrawValueMode::Root;
    search.config.root_draw_values = [0.9; 2];
    assert_eq!(search.best_edge(0), Some(2));
    search.edges[2].child = None;
    search.edges[1].child = Some(1);
    search.config.root_draw_values = [0.45; 2];
    assert_eq!(search.best_edge(0), Some(2));
    Ok(())
}

#[test]
fn leaf_dfpn_backs_up_distance_and_preserves_the_mating_move_on_reuse() -> Result<()> {
    for (batch_size, immediate_known_leaves) in [(1, false), (4, false), (4, true)] {
        let mut pos = Position::new();
        pos.set_sfen("6G1k/6R2/9/9/9/9/9/p8/4K4 w G 1")?;
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            batch_size,
            immediate_known_leaves,
            outcome_bounds: true,
            prefer_mate_distance: true,
            leaf_dfpn_nodes_limit: 40,
            max_game_ply: 2,
            ..Config::default()
        })?;
        let result = run_generation(&mut search, &mut pos, &mut history, 7, 2)?;
        assert_eq!(result.outcome, Some(Outcome::Loss));
        assert_eq!(result.evaluations, 1);
        assert_eq!(result.pv.len(), 2);
        assert_eq!(search.proofs.as_ref().unwrap()[0].distance, 2);
        let first = result.best_move;
        pos.do_move(first, pos.gives_check(first));
        history.push(&pos);
        let mate = result.pv[1];
        let mut legal = MoveList::new();
        search.generate_moves(&pos, &mut legal);
        assert_ne!(legal.as_slice()[0], mate);
        let reused = run_generation(&mut search, &mut pos, &mut history, 7, 2)?;
        assert_eq!(reused.evaluations, 0);
        assert_eq!(reused.outcome, Some(Outcome::Win));
        assert_eq!(reused.best_move, mate);
        assert_eq!(reused.pv, [mate]);
        assert!(mate_line_valid_for_game(&mut pos, &mut history, &[mate], 0, &search.config));
    }
    Ok(())
}

#[test]
fn expired_ponderhit_keeps_the_retained_root_without_new_visits() -> Result<()> {
    let (mut pos, mut history) = root();
    let original = pos.to_sfen();
    let mut search = Search::new(Config {
        leaf_dfpn_nodes_limit: 1,
        ..Config::default()
    })?;
    let ponder = run_generation(&mut search, &mut pos, &mut history, 0, 8)?;
    search.continue_ponder_at_root(0);
    let hit = search.run(
        &mut pos,
        &mut history,
        &mut Hashed { capacity: Some(4) },
        Limits {
            visits: 100,
            time: Some(Duration::ZERO),
        },
        &AtomicBool::new(false),
    )?;
    assert_eq!((search.inherited_visits, hit.visits), (ponder.visits, 0));
    assert_eq!(search.root_move_stats().map(|e| e.new_visits).sum::<u64>(), 0);
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 1);
    assert!(history.matches(&pos));
    assert!(ELAPSED.take().is_none());
    Ok(())
}

#[test]
fn expiry_during_leaf_probe_restores_root_without_starting_inference() -> Result<()> {
    for batch_size in [1, 4] {
        let (mut pos, mut history) = root();
        let original = pos.to_sfen();
        let mut search = Search::new(Config {
            batch_size,
            leaf_dfpn_nodes_limit: 1,
            ..Config::default()
        })?;
        let deadline = Duration::from_secs(1);
        ELAPSED.set(Some(Duration::ZERO));
        mate::tests::AFTER_PROBE.set(Some(deadline));
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Hashed { capacity: Some(4) },
            ClockLimits {
                limits: Limits {
                    visits: 10,
                    time: Some(deadline),
                },
                clock: Some(ClockBudget {
                    base_time: deadline,
                    remaining: deadline * 10,
                    minimum: Duration::ZERO,
                    maximum: deadline * 3,
                    deadline: deadline * 3,
                    early_stop: false,
                    extend: true,
                    compare_converging_lines: false,
                    lcb_early_stop: false,
                    distribution: DistributionClock::default(),
                }),
            },
            &AtomicBool::new(false),
        );
        mate::tests::AFTER_PROBE.set(None);
        ELAPSED.set(None);
        let result = result?;
        assert_eq!((result.visits, result.evaluations), (1, 1));
        assert!(!result.memory_full);
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 1);
        assert!(history.matches(&pos));
        assert!(
            search
                .leaf_mate
                .as_ref()
                .unwrap()
                .records
                .iter()
                .all(|r| matches!(r, mate::Record::Unsearched))
        );
    }
    Ok(())
}

#[test]
fn leaf_dfpn_exhausted_budget_falls_back_to_inference() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("6G1k/6R2/9/9/9/9/9/p8/4K4 w G 1")?;
    let mut history = History::new(&pos);
    let mut search = Search::new(Config {
        tree_memory_mb: 1,
        leaf_dfpn_nodes_limit: 1,
        ..Config::default()
    })?;
    let result = run_generation(&mut search, &mut pos, &mut history, 0, 2)?;
    assert_eq!(result.outcome, None);
    assert_eq!(result.evaluations, 2);
    let child = search.child_after(0, result.best_move).unwrap();
    assert!(matches!(
        search.leaf_mate.as_ref().unwrap().records[child],
        mate::Record::NodeLimit(1)
    ));
    pos.do_move(result.best_move, pos.gives_check(result.best_move));
    history.push(&pos);
    run_generation(&mut search, &mut pos, &mut history, 0, 0)?;
    assert!(matches!(
        search.leaf_mate.as_ref().unwrap().records[0],
        mate::Record::NodeLimit(1)
    ));
    Ok(())
}

#[test]
fn twofold_counts_only_the_search_path_in_a_forced_three_ply_mate() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("8k/9/6G1R/9/9/9/9/9/4K4 w G 1")?;
    let mut history = History::new(&pos);
    for mv in ["1a2a", "1c2c", "2a1a"] {
        play(&mut pos, &mut history, mv);
    }
    let original = pos.to_sfen();
    let config = Config {
        twofold_repetition: true,
        ..Config::default()
    };
    let line = ["2c1c", "1a2a", "G*2b"].map(|s| Move::from_usi(s).unwrap());
    let polls = std::cell::Cell::new(0);
    assert!(!mate_line_valid_until(&mut pos, &mut history, &line, 0, &config, || {
        polls.set(polls.get() + 1);
        polls.get() >= 3
    }));
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(history.len(), 4);
    for (depth, accepted) in [(0, true), (3, false)] {
        assert_eq!(
            mate_line_valid_for_game(&mut pos, &mut history, &line, depth, &config),
            accepted
        );
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 4);
    }
    play(&mut pos, &mut history, "2c1c");
    play(&mut pos, &mut history, "1a2a");
    let mate = [Move::from_usi("G*2b").unwrap()];
    assert!(mate_line_valid_for_game(&mut pos, &mut history, &mate, 0, &config));
    assert!(!mate_line_valid_for_game(&mut pos, &mut history, &mate, 4, &config));
    Ok(())
}

#[test]
fn root_probe_respects_repetition_before_the_mating_move() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7lk/6R2/9/9/9/9/g8/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let config = Config {
        leaf_mate_plies: 1,
        ..Config::default()
    };
    let mut solver = RootMateSearch::new(&config, 1000, 1)?;
    let stop = AtomicBool::new(false);
    let mut probe = |pos: &mut Position, history: &mut History| {
        solver
            .probe(pos, history, 0, rshogi_core::mate::dfpn::Instant::now(), &stop)
            .map(|pv| pv[0].to_usi())
    };
    assert_eq!(probe(&mut pos, &mut history).as_deref(), Some("G*1b"));
    assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?.map(|(_, d)| d), Some(1));
    for mv in ["5i4i", "9g8g", "4i5i", "8g9g"].into_iter().cycle().take(12) {
        play(&mut pos, &mut history, mv);
    }
    assert_eq!(history.outcome(), Some(Outcome::Draw));
    assert_eq!(probe(&mut pos, &mut history), None);
    assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?, None);
    Ok(())
}

#[test]
fn mate_line_checks_the_fourth_occurrence_and_last_allowed_move() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("8k/9/6G1R/9/9/9/9/9/4K4 w G 1")?;
    let mut history = History::new(&pos);
    for mv in ["1a2a", "1c2c", "2a1a", "2c1c"].into_iter().cycle().take(11) {
        play(&mut pos, &mut history, mv);
    }
    let original = pos.to_sfen();
    let mut replay = pos.clone();
    let line = ["2c1c", "1a2a", "G*2b"].map(|text| {
        let mv = replay.to_move(Move::from_usi(text).unwrap()).unwrap();
        replay.do_move(mv, replay.gives_check(mv));
        mv
    });
    let config = Config {
        max_game_ply: pos.game_ply() + 2,
        ..Config::default()
    };
    let mut fresh = History::new(&pos);
    assert!(mate_line_valid_for_game(&mut pos, &mut fresh, &line, 0, &config));
    assert!(!mate_line_valid_for_game(&mut pos, &mut history, &line, 0, &config));
    assert_eq!(history.len(), 12);
    let shorter = Config {
        max_game_ply: config.max_game_ply - 1,
        ..config
    };
    assert!(!mate_line_valid_for_game(&mut pos, &mut fresh, &line, 0, &shorter));
    assert_eq!(pos.to_sfen(), original);
    assert_eq!(fresh.len(), 1);
    pos.set_sfen("8k/9/6GR1/9/9/9/9/9/4K4 b Gp 1")?;
    let mut history = History::new(&pos);
    assert!(mate_line_valid_for_game(&mut pos, &mut history, &line, 0, &config));
    Ok(())
}

#[test]
fn dfpn_accepts_three_ply_mate_with_multiple_defenses_at_root_and_leaf() -> Result<()> {
    let sfen = "8k/9/7Rg/9/9/9/9/p8/4K4 b p 2";
    let mut pos = Position::new();
    pos.set_sfen(sfen)?;
    let mut history = History::new(&pos);
    let config = Config {
        max_game_ply: 4,
        leaf_dfpn_nodes_limit: 10_000,
        ..Config::default()
    };
    let stop = AtomicBool::new(false);
    let mut root = RootMateSearch::new(&config, 10_000, 1)?;
    let pv = root
        .probe(&mut pos, &mut history, 0, rshogi_core::mate::dfpn::Instant::now(), &stop)
        .expect("three-ply mate");
    assert_eq!(pv.len(), 3, "{pv:?}");
    pos.do_move(pv[0], true);
    let mut replies = MoveList::new();
    generate_legal_all(&pos, &mut replies);
    assert!(replies.len() >= 2, "{pv:?}: {:?}", replies.as_slice());
    pos.undo_move(pv[0]);

    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            outcome_bounds: true,
            ..config.clone()
        })?;
        assert_eq!(three_ply_mate_at_leaf(&mut search, &mut Hashed { capacity: Some(4) })?, pv[0]);
    }
    Ok(())
}

fn three_ply_mate_at_leaf(search: &mut Search, evaluator: &mut impl Evaluator) -> Result<Move> {
    let mut pos = Position::new();
    pos.set_sfen("8k/9/7Rg/9/9/9/p8/9/4K4 w p 1")?;
    let mut history = History::new(&pos);
    let first = pos.to_move(Move::from_usi("9g9h").unwrap()).unwrap();
    let mut visit = |search: &mut Search| {
        search.reuse_for_next_run(0);
        search.run(
            &mut pos,
            &mut history,
            evaluator,
            Limits {
                visits: 1,
                time: None,
            },
            &AtomicBool::new(false),
        )
    };
    assert_eq!(visit(search)?.evaluations, 1);
    for edge in &mut search.edges {
        edge.prior = f32::from(edge.mv == first);
    }
    search.sort_edges_by_prior(0);
    assert_eq!(visit(search)?.evaluations, 0);
    let child = search.child_after(0, first).unwrap();
    assert_eq!(search.nodes[child].outcome, Some(Outcome::Win));
    assert_eq!(search.proofs.as_ref().unwrap()[child].distance, 3);
    Ok(search.mate_move(child).expect("mating move"))
}

#[test]
fn short_mate_resolves_leaves_before_scalar_batched_and_overlapped_inference() -> Result<()> {
    let short = |batch_size| {
        Search::new(Config {
            batch_size,
            outcome_bounds: true,
            max_game_ply: 4,
            leaf_mate_plies: 3,
            ..Config::default()
        })
    };
    for batch_size in [1, 4] {
        let mv =
            three_ply_mate_at_leaf(&mut short(batch_size)?, &mut Hashed { capacity: Some(4) })?;
        assert_eq!(mv.to_usi(), "2c1c+");
    }
    let mut slots =
        rshogi_dl::inference::InferenceSlots::new(2, || Ok(Hashed { capacity: Some(4) }))?;
    let mut search = short(4)?;
    let mv = three_ply_mate_at_leaf(&mut search, &mut slots)?;
    assert!(search.overlap.is_some());
    assert_eq!(mv.to_usi(), "2c1c+");
    Ok(())
}

#[test]
fn short_mate_honors_depth_game_limit_and_countercheck() -> Result<()> {
    let mut pos = Position::new();
    for (sfen, distance, in_check) in [
        ("9/5k3/6Ps1/6G2/9/9/9/9/8K b 2G 1", 5, false),
        ("3lkl3/4r4/3G1B3/9/9/9/9/9/4K4 b - 1", 1, true),
    ] {
        pos.set_sfen(sfen)?;
        assert_eq!(pos.in_check(), in_check);
        let mut history = History::new(&pos);
        for plies in [0, 1, 3, 5] {
            for cap in [distance - 1, distance] {
                let config = Config {
                    leaf_mate_plies: plies,
                    max_game_ply: i32::from(cap),
                    ..Config::default()
                };
                let expected =
                    (u16::from(plies) >= distance && cap >= distance).then_some(distance);
                let result = short_mate_for_game(&mut pos, &mut history, &config)?;
                assert_eq!(result.map(|(_, d)| d), expected, "{sfen} plies={plies} cap={cap}");
                assert_eq!(pos.to_sfen(), sfen);
                assert_eq!(history.len(), 1);
                assert!(history.matches(&pos));
            }
        }
    }
    Ok(())
}

#[test]
fn short_mate_rejects_a_check_with_a_refuting_interposition() -> Result<()> {
    let config = Config {
        leaf_mate_plies: 3,
        ..Config::default()
    };
    let mut pos = Position::new();
    pos.set_sfen("8k/9/7Rg/9/9/4K4/9/p8/9 b b 2")?;
    let mut history = History::new(&pos);
    assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?, None);

    play(&mut pos, &mut history, "2c1c+");
    play(&mut pos, &mut history, "1a2a");
    let config = Config {
        leaf_mate_plies: 1,
        ..config
    };
    assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?.map(|(_, d)| d), Some(1));
    assert!(history.undo_last_move(&mut pos).is_some());
    play(&mut pos, &mut history, "B*1b");
    assert!(pos.in_check());
    assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?, None);
    Ok(())
}

#[test]
fn leaf_dfpn_leaves_the_unexpanded_root_to_normal_move_selection() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let mate = pos.to_move(Move::from_usi("G*1b").unwrap()).unwrap();
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            batch_size,
            leaf_dfpn_nodes_limit: 40,
            ..Config::default()
        })?;
        let mut legal = MoveList::new();
        search.generate_moves(&pos, &mut legal);
        assert_ne!(legal.as_slice()[0], mate);
        let mut evaluator = batched_constant(Some(batch_size));
        evaluator.preferred = vec![make_move_label(mate, pos.side_to_move())];
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 2,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.best_move, mate);
        assert_eq!(result.pv, [mate]);
        assert_eq!(result.evaluations, 1);
        assert!(matches!(
            search.leaf_mate.as_ref().unwrap().records[0],
            mate::Record::Unsearched
        ));
    }
    Ok(())
}

#[test]
fn legal_softmax_keeps_the_prior_sum_at_one_for_many_close_logits() {
    let mut priors: Vec<f32> = (0..593).map(|i| (i as f32 * 2.0e-3) % 0.01).collect();
    legal_softmax(&mut priors, 1.0);
    let sum = priors.iter().map(|&p| f64::from(p)).sum::<f64>();
    assert!((sum - 1.0).abs() < 5.0e-8, "prior sum {sum}");
}

fn lcb_root(means: &[(u64, f64)], spread: LcbSpread) -> Result<Search> {
    let mut search = root_with_means(means)?;
    search.config.best_move_mode = BestMoveMode::LowerConfidenceBound;
    search.config.best_lcb_spread = spread;
    search.nodes[0].visits = means.iter().map(|&(visits, _)| visits).sum();
    Ok(search)
}

#[test]
fn lower_confidence_bound_admits_candidates_from_the_visit_floor() -> Result<()> {
    // 最多手 100 訪問・割合 150‰ では 15 訪問がちょうど下限。
    // 0.6 − 1.96·0.25/√16 = 0.4775 は 0.5 − 1.96·0.25/√101 ≈ 0.4512 を上回る。
    for (candidate_n, expected) in [(14, 0), (15, 1)] {
        let mut search = lcb_root(&[(100, 0.5), (candidate_n, 0.6)], LcbSpread::Fixed)?;
        assert_eq!(search.best_edge(0), Some(expected), "{candidate_n}");
        search.config.best_move_mode = BestMoveMode::Visits;
        assert_eq!(search.best_edge(0), Some(0));
    }
    let mut search = lcb_root(&[(100, 0.5), (1, 0.99)], LcbSpread::Fixed)?;
    search.config.best_lcb_min_visits_milli = 0;
    search.config.best_lcb_stdevs_milli = 0;
    assert_eq!(search.best_edge(0), Some(1));
    search.config.best_lcb_min_visits_milli = 1000;
    assert_eq!(search.best_edge(0), Some(0));
    Ok(())
}

#[test]
fn lower_confidence_bound_keeps_the_visit_order_on_equal_bounds() -> Result<()> {
    let mut search = lcb_root(&[(100, 0.5), (50, 0.5)], LcbSpread::Fixed)?;
    search.config.best_lcb_stdevs_milli = 0;
    assert_eq!(search.best_edge(0), Some(0));
    search.edges[1].value_sum = f64::from(0.5f32.next_up()) * 50.0;
    assert_eq!(search.best_edge(0), Some(1));

    let mut search = lcb_root(&[(60, 0.5), (60, 0.5)], LcbSpread::Fixed)?;
    search.edges[1].prior = 0.1;
    assert_eq!(search.best_edge(0), Some(1));
    search.edges[0].prior = 0.2;
    assert_eq!(search.best_edge(0), Some(0));
    Ok(())
}

#[test]
fn lower_confidence_bound_scores_proven_draws_without_spread() -> Result<()> {
    let mut search = lcb_root(&[(100, 0.6), (20, 0.3)], LcbSpread::Fixed)?;
    search.push_node();
    search.edges[1].child = Some(1);
    search.nodes[1].outcome = Some(Outcome::Draw);
    // 0.6 − 1.96·0.25/√101 ≈ 0.5512 は確定引き分けの 0.55 をわずかに上回る。
    search.config.draw_value_mode = DrawValueMode::Root;
    search.config.root_draw_values = [0.55; 2];
    assert_eq!(search.best_edge(0), Some(0));
    search.config.root_draw_values = [0.56; 2];
    assert_eq!(search.best_edge(0), Some(1));
    Ok(())
}

#[test]
fn measured_spread_prefers_the_steadier_child_and_matches_the_utility_scale() -> Result<()> {
    let mut search = lcb_root(&[(40, 0.6), (40, 0.6)], LcbSpread::Measured)?;
    search.edges[0].prior = 0.2;
    search.centered_squares = Some(vec![0.0]);
    // 子の値は手番が反転するので平均は 0.4。辺 0 は 0.0 と 0.8 が半々、辺 1 は 0.3 と 0.5 が半々。
    for (i, squares) in [(0, 20.0 * (0.25 + 0.09)), (1, 20.0 * (0.04 + 0.0))] {
        search.push_node();
        let child = i + 1;
        search.edges[i].child = Some(child);
        search.nodes[child].visits = 40;
        search.nodes[child].value_sum = 0.4 * 40.0;
        search.centered_squares.as_mut().unwrap()[child] = squares;
    }
    search.config.best_lcb_stdevs_milli = 5000;
    assert_eq!(search.best_edge(0), Some(1));

    // 勝率を効用 u = 2v − 1 に直して最大の幅 1 の事前分散で求めた標準誤差の半分と一致する。
    let view = View::serial(&search);
    let stderr = view.measured_stderr(NodeRef::Serial(2), 40).unwrap();
    let (n, avg, sq_avg) = (40.0f64, -0.2f64, (0.16 + 0.0) / 2.0);
    let sq_avg = f64::max(sq_avg, avg * avg + 1e-8);
    let prior = n / (n * n * n);
    let sq_avg = (sq_avg * n + (sq_avg + 1.0) * prior) / (n + prior);
    let ess = (n + prior).powi(2) / (n + prior * prior);
    let utility_stderr = ((sq_avg - avg * avg) / ess).sqrt();
    assert!((stderr - utility_stderr / 2.0).abs() < 1e-6, "{stderr} {utility_stderr}");

    search.edges[1].child = None;
    assert_eq!(search.best_edge(0), Some(0));
    Ok(())
}

#[test]
fn lower_confidence_bound_follows_the_variation_only_when_enabled() -> Result<()> {
    let first = Move::from_usi("7g7f").unwrap();
    let replies = [
        Move::from_usi("3c3d").unwrap(),
        Move::from_usi("8c8d").unwrap(),
    ];
    let mut search = lcb_root(&[(1, 0.5), (100, 0.5), (70, 0.8)], LcbSpread::Fixed)?;
    search.push_node();
    search.nodes[0].edge_count = 1;
    search.edges[0].mv = first;
    search.edges[0].child = Some(1);
    search.nodes[1].first_edge = 1;
    search.nodes[1].edge_count = 2;
    search.nodes[1].visits = 170;
    search.edges[1].mv = replies[0];
    search.edges[2].mv = replies[1];
    let pv = |search: &Search| View::serial(search).variation(Some(EdgeRef::Serial(0)), 0);
    assert_eq!(pv(&search), vec![first, replies[0]]);
    search.config.best_lcb_in_variation = true;
    assert_eq!(pv(&search), vec![first, replies[1]]);
    search.config.best_move_mode = BestMoveMode::Visits;
    assert_eq!(pv(&search), vec![first, replies[0]]);
    Ok(())
}

#[test]
fn unused_lower_confidence_bound_settings_keep_the_fixed_visit_search() -> Result<()> {
    for batch_size in [1, 4] {
        let run = |config: Config| -> Result<(SearchResult, Vec<u64>)> {
            let (mut pos, mut history) = root();
            let mut search = Search::new(Config {
                batch_size,
                tree_memory_mb: 16,
                ..config
            })?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut Hashed {
                    capacity: Some(batch_size),
                },
                Limits {
                    visits: 400,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            let visits = search.root_move_stats().map(|stats| stats.visits).collect();
            Ok((result, visits))
        };
        let (base, base_visits) = run(Config::default())?;
        let (unused, unused_visits) = run(Config {
            best_lcb_spread: LcbSpread::Measured,
            best_lcb_stdevs_milli: 5000,
            best_lcb_min_visits_milli: 0,
            best_lcb_in_variation: true,
            ..Config::default()
        })?;
        assert_eq!(
            (base.best_move, &base.pv, base.visits, &base_visits),
            (unused.best_move, &unused.pv, unused.visits, &unused_visits)
        );
        let (measured, measured_visits) = run(Config {
            best_move_mode: BestMoveMode::LowerConfidenceBound,
            best_lcb_spread: LcbSpread::Measured,
            ..Config::default()
        })?;
        assert_eq!((measured.visits, &measured_visits), (base.visits, &base_visits));
    }
    Ok(())
}

#[test]
fn lower_confidence_bound_parameters_are_validated_and_allocate_squares_on_demand() -> Result<()> {
    for (mode, spread, allocated) in [
        (BestMoveMode::Visits, LcbSpread::Measured, false),
        (BestMoveMode::LowerConfidenceBound, LcbSpread::Fixed, false),
        (BestMoveMode::LowerConfidenceBound, LcbSpread::Measured, true),
    ] {
        let search = Search::new(Config {
            best_move_mode: mode,
            best_lcb_spread: spread,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        assert_eq!(search.centered_squares.is_some(), allocated);
        assert_eq!(search.node_limit, 1048576 / 4 / size_of::<Node>());
    }
    let mut config = Config {
        tree_memory_mb: 1,
        best_lcb_stdevs_milli: 20_000,
        best_lcb_min_visits_milli: 1000,
        ..Config::default()
    };
    Search::new(config.clone())?;
    for set in [
        |c: &mut Config| c.best_lcb_stdevs_milli = 20_001,
        |c: &mut Config| c.best_lcb_min_visits_milli = 1001,
    ] {
        let mut invalid = config.clone();
        set(&mut invalid);
        assert_eq!(
            Search::new(invalid).err().unwrap().to_string(),
            "invalid lower confidence bound parameters"
        );
    }
    config.best_move_mode = BestMoveMode::LowerConfidenceBound;
    Search::new(config)?;
    Ok(())
}

#[test]
fn lower_confidence_bound_variation_orients_deep_draw_values_by_the_mover() -> Result<()> {
    let moves = ["7g7f", "3c3d", "2g2f", "8c8d"].map(|mv| Move::from_usi(mv).unwrap());
    let mut search = lcb_root(&[(120, 0.5), (120, 0.5), (100, 0.5), (20, 0.1)], LcbSpread::Fixed)?;
    search.config.best_lcb_in_variation = true;
    search.nodes[0].edge_count = 1;
    for (i, mv) in moves.into_iter().enumerate() {
        search.edges[i].mv = mv;
    }
    for (child, first_edge, edge_count) in [(1, 1, 1), (2, 2, 2), (3, 4, 0)] {
        search.push_node();
        search.nodes[child].first_edge = first_edge;
        search.nodes[child].edge_count = edge_count;
    }
    search.edges[0].child = Some(1);
    search.edges[1].child = Some(2);
    search.edges[3].child = Some(3);
    search.nodes[3].outcome = Some(Outcome::Draw);
    let pv = |search: &Search| View::serial(search).variation(Some(EdgeRef::Serial(0)), 0);
    let to_draw = vec![moves[0], moves[1], moves[3]];
    let to_leader = moves[..3].to_vec();
    // 手数 2 の局面で指すのは根の手番。最多訪問手の限界は 0.5 − 1.96·0.25/√101 ≈ 0.4512。
    search.config.draw_value_mode = DrawValueMode::Mover;
    search.config.mover_draw_values = [0.6, 0.3];
    for (side, expected) in [(Color::Black, &to_draw), (Color::White, &to_leader)] {
        search.root_side = side;
        assert_eq!(&pv(&search), expected, "{side:?}");
    }
    search.config.draw_value_mode = DrawValueMode::Root;
    search.root_side = Color::White;
    for (value, expected) in [(0.6, &to_draw), (0.4, &to_leader)] {
        search.config.root_draw_values = [value; 2];
        assert_eq!(&pv(&search), expected, "{value}");
    }
    Ok(())
}

/// 親の訪問ごとに「重み / (席 + 1)」が最大の手へ 1 席を配り、各手が最初の席を得た訪問の番号を返す。
fn first_seats(weights: &[f64], visits: usize) -> Vec<Option<usize>> {
    let mut seats = vec![0u32; weights.len()];
    let mut first = vec![None; weights.len()];
    for visit in 0..visits {
        let mut best = 0;
        let mut maximum = f64::NEG_INFINITY;
        for (i, &weight) in weights.iter().enumerate() {
            let quotient = weight / f64::from(seats[i] + 1);
            if quotient > maximum {
                maximum = quotient;
                best = i;
            }
        }
        if seats[best] == 0 {
            first[best] = Some(visit);
        }
        seats[best] += 1;
    }
    first
}

fn staged_root(config: Config, priors: &[f32], win_rate: f64) -> Result<Search> {
    let mut search = Search::new(config)?;
    search.push_node();
    for &prior in priors {
        search.edges.push(Edge {
            mv: Move::NONE,
            prior,
            child: None,
            visits: 0,
            value_sum: 0.0,
        });
    }
    let root = &mut search.nodes[0];
    root.expanded = true;
    root.edge_count = priors.len();
    root.visits = 1;
    root.value_sum = win_rate;
    Ok(search)
}

/// 根から `visits` 回選び、各辺を初めて選んだ訪問の番号を返す。根の勝率は一定に保つ。
fn staged_first_visits(search: &mut Search, visits: usize) -> Vec<Option<usize>> {
    let count = search.nodes[0].edge_count;
    let win_rate = search.nodes[0].value_sum / search.nodes[0].visits as f64;
    let mut first = vec![None; count];
    for visit in 0..visits {
        let edge = search.select_edge(0, &NoReservations).expect("selectable edge");
        if search.edges[edge].visits == 0 {
            first[edge] = Some(visit);
        }
        search.edges[edge].visits += 1;
        // 候補の中で PUCT がどの手を選んでも席の時機は変わらないため、手ごとに価値を変える。
        search.edges[edge].value_sum += 0.2 + 0.6 * (edge as f64 / count as f64);
        search.nodes[0].touch(edge);
        search.nodes[0].visits += 1;
        search.nodes[0].value_sum = win_rate * search.nodes[0].visits as f64;
    }
    first
}

#[test]
fn staged_expansion_adds_children_when_the_seat_allocation_reaches_them() -> Result<()> {
    let priors = [0.4, 0.2, 0.15, 0.1, 0.1, 0.03, 0.015, 0.005];
    let config = Config {
        tree_memory_mb: 1,
        staged_expansion: true,
        ..Config::default()
    };
    let mut search = staged_root(config, &priors, 0.5)?;
    let first = staged_first_visits(&mut search, 200);
    let weights: Vec<_> = priors.iter().map(|&p| f64::from(p)).collect();
    assert_eq!(first, first_seats(&weights, 200));
    assert_eq!(&first[..5], [Some(0), Some(2), Some(3), Some(7), Some(8)]);
    Ok(())
}

#[test]
fn root_expansion_temperature_scales_the_exponent_by_the_root_win_rate() -> Result<()> {
    let config = Config {
        staged_expansion: true,
        root_expansion_temperature: 2.0,
        ..Config::default()
    };
    assert_eq!(config.root_policy_power(true, || 0.25), 0.625);
    assert_eq!(config.root_policy_power(true, || 1.0), 1.0);
    assert_eq!(config.root_policy_power(true, || 0.0), 0.5);
    assert_eq!(config.root_policy_power(false, || 0.25), 1.0);
    let priors = [0.47, 0.23, 0.13, 0.07, 0.05, 0.03, 0.017, 0.003];
    for (temperature, win_rate) in [(2.0, 0.25), (0.5, 0.1), (3.0, 0.9)] {
        let config = Config {
            tree_memory_mb: 1,
            staged_expansion: true,
            root_expansion_temperature: temperature,
            ..Config::default()
        };
        let power = f64::from(config.root_policy_power(true, || win_rate as f32));
        let mut search = staged_root(config, &priors, win_rate)?;
        let first = staged_first_visits(&mut search, 300);
        let weights: Vec<_> = priors.iter().map(|&p| f64::from(p).powf(power)).collect();
        assert_eq!(first, first_seats(&weights, 300), "T={temperature} w={win_rate}");
    }
    let flat = |temperature| -> Result<Vec<Option<usize>>> {
        let config = Config {
            tree_memory_mb: 1,
            staged_expansion: true,
            root_expansion_temperature: temperature,
            ..Config::default()
        };
        let mut search = staged_root(config, &priors, 0.2)?;
        Ok(staged_first_visits(&mut search, 40))
    };
    let (sharp, wide) = (flat(1.0)?, flat(4.0)?);
    assert!(wide.iter().flatten().count() > sharp.iter().flatten().count());
    Ok(())
}

#[test]
fn staged_expansion_adds_the_next_child_when_no_candidate_is_selectable() -> Result<()> {
    let config = Config {
        tree_memory_mb: 1,
        staged_expansion: true,
        ..Config::default()
    };
    let mut search = staged_root(config, &[0.9, 0.05, 0.05], 0.5)?;
    let child = search.nodes.len();
    search.push_node();
    search.nodes[child].outcome = Some(Outcome::Win);
    search.edges[0].child = Some(child);
    search.edges[0].visits = 1;
    search.edges[0].value_sum = 0.0;
    search.nodes[0].touch(0);
    assert_eq!(search.select_edge(0, &NoReservations), Some(1));
    Ok(())
}

#[test]
fn staged_expansion_rejects_unsorted_edges_and_root_training_exploration() {
    let with = |config: Config| {
        Search::new(Config {
            tree_memory_mb: 1,
            ..config
        })
        .err()
    };
    assert!(
        with(Config {
            staged_expansion: true,
            fpu_mode: FpuMode::Visited,
            ..Config::default()
        })
        .is_some()
    );
    assert!(
        with(Config {
            staged_expansion: true,
            root_dirichlet_weight: 0.25,
            ..Config::default()
        })
        .is_some()
    );
    for staged_expansion in [false, true] {
        assert!(
            with(Config {
                staged_expansion,
                root_expansion_temperature: 2.0,
                ..Config::default()
            })
            .is_none()
        );
    }
}

struct Inflight {
    nodes: Vec<u32>,
    edges: Vec<u32>,
}

impl Reservations for Inflight {
    fn node(&self, node: usize) -> u32 {
        self.nodes.get(node).copied().unwrap_or(0)
    }

    fn edge(&self, edge: usize) -> u32 {
        self.edges.get(edge).copied().unwrap_or(0)
    }

    fn blocked(&self, _: usize) -> bool {
        false
    }
}

#[test]
fn staged_expansion_waits_for_pending_candidates_until_the_seat_is_due() -> Result<()> {
    let config = Config {
        tree_memory_mb: 1,
        staged_expansion: true,
        ..Config::default()
    };
    let mut search = staged_root(config, &[0.6, 0.3, 0.1], 0.5)?;
    let child = search.nodes.len();
    search.push_node();
    search.edges[0].child = Some(child);
    search.nodes[0].touch(0);
    // 次の手は 2 回目の選択の後に席を得る。1 回目が推論待ちの間は加えない。
    let pending = Inflight {
        nodes: vec![1, 1],
        edges: vec![1],
    };
    assert_eq!(search.select_edge(0, &pending), None);
    let due = Inflight {
        nodes: vec![2, 2],
        edges: vec![2],
    };
    assert_eq!(search.select_edge(0, &due), Some(1));
    Ok(())
}

/// 合法手の事前確率の比が 100 倍以上離れる、batch 推論の評価器。次の手の席は数百回の選択の後まで回らない。
struct SteepPolicy(usize);

impl SteepPolicy {
    fn fill(tokens: &[u8], logits: &mut [f32]) -> f32 {
        let seed = tokens
            .iter()
            .fold(0usize, |seed, &token| seed.wrapping_mul(31).wrapping_add(usize::from(token)));
        for (label, logit) in logits.iter_mut().enumerate() {
            *logit = ((label.wrapping_mul(7919) ^ seed) % 61) as f32 * 5.0;
        }
        0.5
    }
}

impl Evaluator for SteepPolicy {
    fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
        Some(rshogi_dl::InputFormat::StmTokensV1)
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(self.0)
    }

    fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
        Ok(Self::fill(&rshogi_dl::tokens::encode(pos)?, logits))
    }

    fn evaluate_encoded_batch(
        &mut self,
        inputs: rshogi_dl::EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        for (row, (value, logits)) in values
            .iter_mut()
            .zip(logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
            .enumerate()
        {
            let input = inputs.row(row).expect("row is inside the batch");
            *value = Self::fill(input.tokens().expect("token input"), logits);
        }
        Ok(())
    }
}

#[test]
fn staged_expansion_never_adds_children_early_while_batching_pending_leaves() -> Result<()> {
    for (batch_size, outgoing_visit_stats) in [(4, false), (8, false), (8, true)] {
        let mut search = Search::new(Config {
            batch_size,
            outgoing_visit_stats,
            tree_memory_mb: 4,
            staged_expansion: true,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        let limits = Limits {
            visits: 400,
            time: None,
        };
        search.run(
            &mut pos,
            &mut history,
            &mut SteepPolicy(batch_size),
            limits,
            &AtomicBool::new(false),
        )?;
        let mut checked = 0;
        for node in search.nodes.iter().filter(|node| node.expanded && node.edge_count > 1) {
            let touched = usize::from(node.touched_end);
            let edges = &search.edges[node.first_edge..node.first_edge + node.edge_count];
            let selections: u64 = edges.iter().map(|edge| edge.visits).sum();
            for next in 1..touched.max(1) {
                let mut seats = StagedSeats::new(edges[next].prior, 1.0);
                for edge in &edges[..next] {
                    seats.add(edge.prior);
                }
                assert!(
                    seats.due(selections),
                    "batch={batch_size} next={next} selections={selections}"
                );
            }
            checked += usize::from(selections > 0);
        }
        assert!(checked > 10, "{checked}");
    }
    Ok(())
}

#[test]
fn root_temperature_without_staged_expansion_renormalizes_root_priors() -> Result<()> {
    let priors = [0.9, 0.1];
    let setup = |temperature: f32, win_rate: f64| -> Result<Search> {
        let config = Config {
            tree_memory_mb: 1,
            root_expansion_temperature: temperature,
            ..Config::default()
        };
        let mut search = staged_root(config, &priors, win_rate)?;
        search.edges[0].visits = 3;
        search.edges[0].value_sum = 1.5;
        search.nodes[0].touch(0);
        search.nodes[0].visits = 4;
        search.nodes[0].value_sum = 4.0 * win_rate;
        Ok(search)
    };
    let tempered = TemperedPriors::new(true, 0.25, priors.into_iter());
    let total = 0.9f64.powf(0.25) + 0.1f64.powf(0.25);
    assert!((f64::from(tempered.prior(0.9)) - 0.9f64.powf(0.25) / total).abs() < 1e-6);
    assert!((f64::from(tempered.prior(0.1)) - 0.1f64.powf(0.25) / total).abs() < 1e-6);
    assert_eq!(TemperedPriors::new(true, 1.0, priors.into_iter()).prior(0.9), 0.9);
    assert_eq!(TemperedPriors::new(false, 0.25, priors.into_iter()).prior(0.9), 0.9);
    // 勝率 1 では指数 1 のまま事前確率の大きい手、勝率 0 では指数 1/4 で平らにした事前確率で他の手を選ぶ。
    assert_eq!(setup(1.0, 0.0)?.select_edge(0, &NoReservations), Some(0));
    assert_eq!(setup(4.0, 1.0)?.select_edge(0, &NoReservations), Some(0));
    let mut search = setup(4.0, 0.0)?;
    assert_eq!(search.select_edge(0, &NoReservations), Some(1));
    // 探索中に根の勝率が上がると、同じ木でも選ぶ手が戻る。
    search.nodes[0].value_sum = 4.0;
    assert_eq!(search.select_edge(0, &NoReservations), Some(0));
    Ok(())
}

#[test]
fn staged_expansion_with_uniform_priors_visits_each_root_move_once() -> Result<()> {
    for batch_size in [1, 4] {
        let mut search = Search::new(Config {
            batch_size,
            tree_memory_mb: 1,
            staged_expansion: true,
            ..Config::default()
        })?;
        let (mut pos, mut history) = root();
        run_generation(&mut search, &mut pos, &mut history, 0, 12)?;
        let visits: Vec<_> = search.root_move_visits().map(|(_, n)| n).collect();
        assert!(visits.len() >= 8 && visits.iter().all(|&n| n == 1), "{visits:?}");
    }
    Ok(())
}

fn graph_run(config: Config, sfen: &str, visits: u64) -> Result<(Search, SearchResult)> {
    graph_run_with(config, sfen, visits, &mut Hashed { capacity: Some(8) })
}

fn graph_run_with(
    config: Config,
    sfen: &str,
    visits: u64,
    evaluator: &mut impl Evaluator,
) -> Result<(Search, SearchResult)> {
    let mut search = Search::new(config)?;
    let mut pos = Position::new();
    pos.set_sfen(sfen)?;
    let mut history = History::new(&pos);
    let result = search.run(
        &mut pos,
        &mut history,
        evaluator,
        Limits { visits, time: None },
        &AtomicBool::new(false),
    )?;
    assert_eq!(pos.to_sfen(), sfen);
    assert_eq!(history.len(), 1);
    Ok((search, result))
}

fn root_stats_bits(search: &Search) -> Vec<(Move, u64, Option<u32>)> {
    search
        .root_move_stats()
        .map(|stats| (stats.mv, stats.visits, stats.value.map(f32::to_bits)))
        .collect()
}

fn parent_counts(search: &Search) -> Vec<usize> {
    let mut parents = vec![0; search.nodes.len()];
    for edge in &search.edges {
        if let Some(child) = edge.child {
            parents[child] += 1;
        }
    }
    parents
}

const HIRATE_SFEN: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";

#[test]
fn transposition_stats_count_merges_without_changing_the_search() -> Result<()> {
    for batch_size in [1, 8] {
        let base = Config {
            batch_size,
            tree_memory_mb: 16,
            ..Config::default()
        };
        let (plain, want) = graph_run(base.clone(), HIRATE_SFEN, 3000)?;
        assert_eq!(plain.transposition_stats(), None);
        let (counted, got) = graph_run(
            Config {
                transposition_stats: true,
                ..base
            },
            HIRATE_SFEN,
            3000,
        )?;
        same_result(&want, &got);
        assert_eq!(root_stats_bits(&plain), root_stats_bits(&counted));
        let stats = counted.transposition_stats().unwrap();
        assert_eq!(stats.links as usize, counted.nodes.len() - 1);
        assert_eq!(stats.playouts, got.visits);
        assert!(stats.same_position > 0);
        assert!(stats.same_graph_key > 0);
        assert!(stats.same_graph_key <= stats.same_position);
        assert!(stats.through_same_graph_key <= stats.through_same_position);
        assert!(stats.through_same_position < stats.playouts);
    }
    Ok(())
}

#[test]
fn graph_search_without_merges_matches_the_tree() -> Result<()> {
    // 金と玉だけで駒を取る手が出ないうちは、どの手順も前の局面を鍵に連ねるので合流しない。
    const NO_MERGE_SFEN: &str = "3gkg3/9/9/9/9/9/9/9/3GKG3 b - 1";
    for batch_size in [1, 8] {
        let base = Config {
            batch_size,
            tree_memory_mb: 16,
            transposition_stats: true,
            ..Config::default()
        };
        let (tree, want) = graph_run(base.clone(), NO_MERGE_SFEN, 1000)?;
        assert_eq!(tree.transposition_stats().unwrap().same_graph_key, 0);
        let (graph, got) = graph_run(
            Config {
                graph_search: true,
                ..base
            },
            NO_MERGE_SFEN,
            1000,
        )?;
        // 鍵と表の分だけ節点の上限が下がるので、使用割合だけは比べない。
        same_result(
            &want,
            &SearchResult {
                hashfull: want.hashfull,
                ..got
            },
        );
        assert_eq!(root_stats_bits(&tree), root_stats_bits(&graph));
        assert_eq!(graph.nodes.len(), tree.nodes.len());
    }
    Ok(())
}

#[test]
fn graph_search_shares_transposed_nodes_and_keeps_parent_values_consistent() -> Result<()> {
    for (batch_size, outgoing_visit_stats, slots) in [
        (1, false, 1),
        (8, false, 1),
        (8, true, 1),
        (8, false, 2),
        (8, true, 2),
    ] {
        let config = Config {
            batch_size,
            outgoing_visit_stats,
            virtual_loss: outgoing_visit_stats,
            graph_search: true,
            transposition_stats: true,
            tree_memory_mb: 16,
            ..Config::default()
        };
        // 推論待ちの共有節点へ別の親から着いても、同じ節点を二度展開しないことを commit の検査で見る。
        let (search, result) = if slots > 1 {
            let mut evaluator = rshogi_dl::inference::InferenceSlots::new(slots, || {
                Ok(Hashed { capacity: Some(8) })
            })?;
            let run = graph_run_with(config, HIRATE_SFEN, 4000, &mut evaluator)?;
            assert!(run.0.overlap.as_ref().unwrap().is_idle());
            run
        } else {
            graph_run(config, HIRATE_SFEN, 4000)?
        };
        assert_eq!(result.visits, 4000);
        assert_ne!(result.best_move, Move::NONE);
        let stats = search.transposition_stats().unwrap();
        assert!(stats.same_graph_key > 0);
        assert!(stats.through_same_graph_key > 0);
        let parents = parent_counts(&search);
        assert!(parents.iter().any(|&n| n > 1));
        for (index, node) in search.nodes.iter().enumerate() {
            if !node.expanded || node.outcome.is_some() {
                continue;
            }
            let edges = &search.edges[node.first_edge..node.first_edge + node.edge_count];
            let visits: u64 = edges.iter().map(|edge| edge.visits).sum();
            let sum: f64 = edges.iter().map(|edge| edge.value_sum).sum();
            let own = if outgoing_visit_stats {
                0.0
            } else {
                f64::from(node.static_value) * (node.visits - visits) as f64
            };
            assert!(
                (node.value_sum - own - sum).abs() < 1e-6 * node.visits.max(1) as f64,
                "node {index}: {} != {own} + {sum}",
                node.value_sum
            );
        }
    }
    Ok(())
}

#[test]
fn graph_search_keeps_path_dependent_results_off_shared_nodes() -> Result<()> {
    for history_window_repetition in [false, true] {
        let (search, _) = graph_run(
            Config {
                graph_search: true,
                transposition_stats: true,
                twofold_repetition: !history_window_repetition,
                history_window_repetition,
                tree_memory_mb: 16,
                ..Config::default()
            },
            "3k4p/5R3/7pp/9/9/9/PP7/9/K8 w - 1",
            4000,
        )?;
        let stats = search.transposition_stats().unwrap();
        assert!(stats.path_results > 0);
        assert!(stats.path_results_crossing_shared <= stats.path_results_below_shared);
        assert!(stats.path_results_below_shared <= stats.path_results);
        let parents = parent_counts(&search);
        assert!(parents.iter().any(|&n| n > 1));
        let mut repetitions = 0;
        for (node, &count) in search.nodes.iter().zip(&parents) {
            if node.terminal_scope == TerminalScope::NonRoot {
                repetitions += 1;
                assert_eq!(count, 1);
            }
        }
        assert!(repetitions > 0);
    }
    Ok(())
}

#[test]
fn graph_search_starts_each_move_from_a_fresh_tree() -> Result<()> {
    let mut search = Search::new(Config {
        graph_search: true,
        tree_memory_mb: 16,
        ..Config::default()
    })?;
    let (mut pos, mut history) = root();
    let result = run_generation(&mut search, &mut pos, &mut history, 0, 300)?;
    let mv = result.best_move;
    pos.do_move(mv, pos.gives_check(mv));
    history.push(&pos);
    run_generation(&mut search, &mut pos, &mut history, 0, 50)?;
    assert_eq!(search.inherited_visits, 0);
    assert!(
        Search::new(Config {
            graph_search: true,
            threads: 2,
            batch_size: 8,
            ..Config::default()
        })
        .is_err()
    );
    Ok(())
}

fn lcb_stop_budget(minimum: u64) -> ClockLimits {
    let ms = Duration::from_millis;
    ClockLimits {
        limits: Limits {
            visits: u64::MAX,
            time: Some(ms(100)),
        },
        clock: Some(ClockBudget {
            base_time: ms(100),
            remaining: Duration::from_secs(30),
            minimum: ms(minimum),
            maximum: ms(300),
            deadline: ms(400),
            early_stop: false,
            compare_converging_lines: false,
            lcb_early_stop: true,
            distribution: Default::default(),
            extend: false,
        }),
    }
}

#[test]
fn lcb_lead_stop_projects_remaining_visits_after_a_tenth_and_the_minimum() {
    let ms = Duration::from_millis;
    let edge = |visits| Edge {
        mv: Move::NONE,
        prior: 0.5,
        child: None,
        visits,
        value_sum: 0.0,
    };
    let edges = [edge(60), edge(40)];
    let check =
        |budget: &mut ClockLimits, elapsed, edges: &[Edge], work, settled: &dyn Fn(u64) -> bool| {
            budget.clock_expired_ranked(ms(elapsed), edges, |_, _| 1, work, |_, _| false, settled)
        };
    let mut budget = lcb_stop_budget(0);
    assert!(!check(&mut budget, 9, &edges, None, &|_| panic!("before a tenth")));
    let mut budget = lcb_stop_budget(30);
    assert!(!check(&mut budget, 29, &edges, None, &|_| panic!("before the minimum")));
    assert!(!check(&mut budget, 29, &edges[..1], None, &|_| panic!("single move")));
    assert!(check(&mut budget, 30, &edges[..1], None, &|_| panic!("single move")));
    // 50ms で 100 訪問の速さなら、残り 50ms で 100 訪問。
    assert!(!check(&mut budget, 50, &edges, None, &|left| {
        assert_eq!(left, 100);
        false
    }));
    assert!(check(&mut budget, 50, &edges, None, &|left| left == 100));
    // 引き継いだ訪問を除いた 40ms で 200 訪問なら、残り 50ms で 250 訪問。
    assert!(check(&mut budget, 50, &edges, Some((200, ms(40))), &|left| left == 250));
    assert!(!check(&mut budget, 50, &edges, Some((200, Duration::ZERO)), &|_| panic!(
        "no rate"
    )));
    assert!(!check(&mut budget, 50, &edges, Some((0, ms(40))), &|_| panic!("no new visits")));
    assert!(check(&mut budget, 100, &edges, None, &|_| panic!("already due")));
    budget.clock.as_mut().unwrap().lcb_early_stop = false;
    assert!(!check(&mut budget, 50, &edges, None, &|_| panic!("disabled")));
}

#[test]
fn lcb_choice_settles_only_when_no_candidate_can_reach_the_chosen_bound() -> Result<()> {
    // 選んだ手の限界は 0.6 − 1.96·0.25/√101 ≈ 0.551243。0.58 の次点は 41 + 249 = 290 訪問の
    // 0.58 − 0.49/√290 ≈ 0.551226 まで届かず、291 訪問の ≈ 0.551276 で超える。
    let search = lcb_root(&[(100, 0.6), (40, 0.58)], LcbSpread::Fixed)?;
    assert_eq!(search.best_edge(0), Some(0));
    assert!(search.view().lcb_choice_settled(249));
    assert!(!search.view().lcb_choice_settled(250));
    // 最多手 100 訪問・割合 150‰ では、15 訪問に届くまで候補にならない。
    let search = lcb_root(&[(100, 0.6), (1, 0.99)], LcbSpread::Fixed)?;
    assert!(search.view().lcb_choice_settled(13));
    assert!(!search.view().lcb_choice_settled(14));
    let search = lcb_root(&[(100, 0.6), (0, 0.0)], LcbSpread::Fixed)?;
    assert!(search.view().lcb_choice_settled(14));
    assert!(!search.view().lcb_choice_settled(15));
    // 選んだ 16 訪問の手は、最多手が 106 訪問までなら 150‰ の割合を保ち、107 訪問で割る。
    let search = lcb_root(&[(100, 0.5), (16, 0.9)], LcbSpread::Fixed)?;
    assert_eq!(search.best_edge(0), Some(1));
    assert!(search.view().lcb_choice_settled(6));
    assert!(!search.view().lcb_choice_settled(7));
    // 最多訪問手を選んでいれば、残り訪問が多くても候補の割合では止めない。
    let search = lcb_root(&[(100, 0.6), (40, 0.1)], LcbSpread::Fixed)?;
    assert!(search.view().lcb_choice_settled(600));
    // 標準誤差を測る方式でも、残り訪問が多いほど次点の限界が上がる。
    let search = lcb_root(&[(100, 0.6), (40, 0.58)], LcbSpread::Measured)?;
    assert!(search.view().lcb_choice_settled(0));
    assert!(!search.view().lcb_choice_settled(1_000_000));
    // 根の結果が確定していれば判定しない。
    let mut search = lcb_root(&[(100, 0.6), (40, 0.1)], LcbSpread::Fixed)?;
    assert!(search.view().lcb_choice_settled(0));
    search.nodes[0].outcome = Some(Outcome::Draw);
    assert!(!search.view().lcb_choice_settled(0));
    Ok(())
}

#[test]
fn lcb_lead_stop_requires_lower_confidence_bound_selection() -> Result<()> {
    let (mut pos, mut history) = root();
    for (mode, accepted) in [
        (BestMoveMode::Visits, false),
        (BestMoveMode::VisitGatedQ, false),
        (BestMoveMode::LowerConfidenceBound, true),
    ] {
        let mut search = Search::new(Config {
            best_move_mode: mode,
            ..Config::default()
        })?;
        let mut budget = lcb_stop_budget(0);
        budget.limits.visits = 8;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Hashed { capacity: None },
            budget,
            &AtomicBool::new(false),
        );
        if accepted {
            assert_eq!(result?.visits, 8);
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                format!("{mode:?} best move selection is incompatible with LcbLeadEarlyStop")
            );
        }
    }
    Ok(())
}

#[test]
fn futile_root_moves_are_skipped_but_never_leave_the_root_without_a_choice() -> Result<()> {
    let futile_root = |threshold, left: u64| -> Result<Search> {
        let mut search = root_with_means(&[(100, 0.5), (10, 0.9)])?;
        search.nodes[0].visits = 110;
        search.nodes[0].touched_end = 2;
        search.config.futile_visits_threshold_milli = threshold;
        search.futile_visit_limit = left.saturating_add(110);
        Ok(search)
    };
    // 500‰ なら 50 訪問が要る。10 + 39 では届かず、10 + 40 で届く。
    assert_eq!(futile_root(0, 0)?.select_edge(0, &NoReservations), Some(1));
    assert_eq!(futile_root(500, 39)?.select_edge(0, &NoReservations), Some(0));
    assert_eq!(futile_root(500, 40)?.select_edge(0, &NoReservations), Some(1));
    let mut search = futile_root(500, u64::MAX)?;
    search.futile_time_visits = 39;
    assert_eq!(search.select_edge(0, &NoReservations), Some(0));
    // 最多訪問手の子が勝ちに確定して選べなくても、除外した手を返す。
    let mut search = futile_root(500, 39)?;
    search.push_node();
    search.nodes[1].outcome = Some(Outcome::Win);
    search.edges[0].child = Some(1);
    assert_eq!(search.select_edge(0, &NoReservations), Some(1));
    Ok(())
}

#[test]
fn futile_root_moves_keep_fixed_visit_budgets_in_serial_batch_and_shared_search() -> Result<()> {
    fn root_visits(mut search: Search, mut evaluator: impl Evaluator) -> Result<Vec<u64>> {
        let (mut pos, mut history) = root();
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            Limits {
                visits: 400,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, 400);
        Ok(search.root_move_visits().map(|(_, visits)| visits).collect())
    }
    for batch_size in [1, 4] {
        let config = |threshold| Config {
            batch_size,
            futile_visits_threshold_milli: threshold,
            ..Config::default()
        };
        let evaluator = || Hashed {
            capacity: (batch_size > 1).then_some(batch_size),
        };
        let base = root_visits(Search::new(config(0))?, evaluator())?;
        let pruned = root_visits(Search::new(config(1000))?, evaluator())?;
        assert_ne!(base, pruned, "batch {batch_size}");
        assert!(pruned.iter().max() > base.iter().max(), "batch {batch_size}");
    }
    let slots = rshogi_dl::inference::InferenceSlots::new(2, || Ok(Hashed { capacity: Some(4) }))?;
    let visits = root_visits(
        Search::new(Config {
            threads: 2,
            batch_size: 4,
            tree_memory_mb: 1,
            discard_pending_leaf_collisions: true,
            futile_visits_threshold_milli: 1000,
            ..Config::default()
        })?,
        slots,
    )?;
    assert_eq!(visits.iter().sum::<u64>(), 400 - 1);
    Ok(())
}

#[test]
fn futile_time_estimate_uses_the_largest_reachable_budget_after_a_tenth() {
    let ms = Duration::from_millis;
    let mut budget = lcb_stop_budget(0);
    assert_eq!(budget.visits_left_by_time(ms(9), (100, ms(9))), u64::MAX);
    assert_eq!(budget.visits_left_by_time(ms(50), (100, Duration::ZERO)), u64::MAX);
    assert_eq!(budget.visits_left_by_time(ms(50), (0, ms(50))), u64::MAX);
    assert_eq!(budget.visits_left_by_time(ms(50), (100, ms(50))), 100);
    // 延長できるなら通常予算の 2 倍の 200ms までの残りで見積もる。
    budget.clock.as_mut().unwrap().extend = true;
    assert_eq!(budget.visits_left_by_time(ms(50), (100, ms(50))), 300);
    assert_eq!(budget.visits_left_by_time(ms(250), (100, ms(50))), 0);
    let untimed = ClockLimits::from(Limits {
        visits: 10,
        time: None,
    });
    assert_eq!(untimed.visits_left_by_time(ms(50), (100, ms(50))), u64::MAX);
    let fixed_time = ClockLimits::from(Limits {
        visits: u64::MAX,
        time: Some(ms(100)),
    });
    assert_eq!(fixed_time.visits_left_by_time(ms(50), (100, ms(50))), 100);
}

#[test]
fn clock_polls_update_the_futile_estimate_and_check_the_lcb_choice() -> Result<()> {
    let ms = Duration::from_millis;
    let (mut pos, _) = root();
    let mut search = lcb_root(&[(100, 0.6), (40, 0.58)], LcbSpread::Fixed)?;
    search.config.futile_visits_threshold_milli = 500;
    let start = Instant::now();
    ELAPSED.set(Some(ms(50)));
    let mut fixed_time = ClockLimits::from(Limits {
        visits: u64::MAX,
        time: Some(ms(100)),
    });
    assert!(!fixed_time.expired(&mut search, &mut pos, start));
    assert_eq!(search.futile_time_visits, 140);
    search.futile_time_visits = u64::MAX;
    // 50ms で 140 訪問なら残り 50ms で 140 訪問。次点は 40 + 140 訪問でも 290 訪問に届かない。
    let mut budget = lcb_stop_budget(0);
    let settled = budget.expired(&mut search, &mut pos, start);
    assert_eq!(search.futile_time_visits, 140);
    // 20ms で 140 訪問なら残り 80ms で 560 訪問で、291 訪問を超える。
    ELAPSED.set(Some(ms(20)));
    let unsettled = budget.expired(&mut search, &mut pos, start);
    ELAPSED.set(None);
    assert!(settled && !unsettled);
    Ok(())
}

#[test]
fn staged_root_does_not_open_a_futile_move() -> Result<()> {
    let mut search = root_with_means(&[(100, 0.5), (0, 0.0), (0, 0.0)])?;
    search.config.staged_expansion = true;
    search.nodes[0].visits = 100;
    search.nodes[0].touched_end = 1;
    for (edge, prior) in search.edges.iter_mut().zip([0.5, 0.3, 0.2]) {
        edge.prior = prior;
    }
    assert_eq!(search.select_edge(0, &NoReservations), Some(1));
    search.config.futile_visits_threshold_milli = 500;
    search.futile_visit_limit = 149;
    assert_eq!(search.select_edge(0, &NoReservations), Some(0));
    search.futile_visit_limit = 150;
    assert_eq!(search.select_edge(0, &NoReservations), Some(1));
    Ok(())
}

#[test]
fn measured_lcb_projection_matches_the_bound_after_the_extra_visits() -> Result<()> {
    // 値が一定の子なら、訪問を足しても平均と観測した分散は変わらず、事前の分散の重みだけが減る。
    let measured = |runner_visits: u64| -> Result<Search> {
        let mut search = lcb_root(&[(100, 0.6), (runner_visits, 0.601)], LcbSpread::Measured)?;
        search.centered_squares = Some(vec![0.0]);
        for (i, (visits, mean)) in
            [(100u64, 0.6f64), (runner_visits, 0.601)].into_iter().enumerate()
        {
            search.push_node();
            let child = i + 1;
            search.edges[i].child = Some(child);
            search.nodes[child].visits = visits;
            search.nodes[child].value_sum = (1.0 - mean) * visits as f64;
            search.centered_squares.as_mut().unwrap()[child] = visits as f64 * (0.5 - mean).powi(2);
        }
        Ok(search)
    };
    let search = measured(15)?;
    assert_eq!(search.best_edge(0), Some(0));
    assert_eq!(measured(115)?.best_edge(0), Some(1));
    assert!(!search.view().lcb_choice_settled(100));
    assert!(search.view().lcb_choice_settled(0));
    Ok(())
}
