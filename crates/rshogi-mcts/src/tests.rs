use super::*;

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

fn play(pos: &mut Position, history: &mut History, text: &str) {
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
        let prepare = |mib, storage| {
            if batch_size == 1 {
                CachedEvaluator::with_storage(InputDependent(batch_size), mib, storage)
            } else {
                CachedEvaluator::with_batch_capacity_and_storage(
                    InputDependent(batch_size),
                    mib,
                    batch_size,
                    storage,
                )
            }
        };
        let mut uncached = prepare(0, PolicyStorage::FullPolicy)?;
        let mut full = prepare(1, PolicyStorage::FullPolicy)?;
        let mut legal = prepare(1, PolicyStorage::LegalMoves)?;
        let (mut pos, mut history) = root();
        for text in ["", "7g7f", "3c3d", "8h2b+"] {
            if !text.is_empty() {
                play(&mut pos, &mut history, text);
            }
            let mut search = Search::new(config.clone())?;
            let baseline = search.run(&mut pos, &mut history, &mut uncached, limits, &stop)?;
            assert_eq!(baseline.visits, 600);
            for cached in [&mut full, &mut legal] {
                let result = search.run(&mut pos, &mut history, cached, limits, &stop)?;
                same_result(&baseline, &result);
                let visits: Vec<_> = search.root_move_visits().collect();
                search.run(&mut pos, &mut history, &mut uncached, limits, &stop)?;
                assert_eq!(visits, search.root_move_visits().collect::<Vec<_>>());
            }
        }
        assert!(legal.stats().hits > 0);
        assert!(legal.allocated_bytes() <= 1024 * 1024);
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
        #[cfg(not(feature = "lazy-batch-metadata"))]
        assert!(
            search.batch_workspace_bytes()
                > (search.node_limit + search.edge_limit) * size_of::<u32>()
        );
        #[cfg(feature = "lazy-batch-metadata")]
        assert!(search.batch_workspace_bytes() < search.config.tree_memory_mb * 1024 * 1024);
        assert_eq!(pos.to_sfen(), original);
        assert_eq!(history.len(), 1);
        if visits == 6 {
            assert_eq!(evaluator.batches, vec![1, 4, 1]);
        }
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
        #[cfg(not(feature = "lazy-batch-metadata"))]
        assert!(search.batch.as_ref().unwrap().is_idle());
        #[cfg(feature = "lazy-batch-metadata")]
        {
            assert!(search.batch.is_none());
            assert_eq!(search.batch_workspace_bytes(), 0);
        }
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
fn terminal_after_pending_neural_leaf_is_backed_up_once_in_selection_order() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let original = pos.to_sfen();
    let first = pos.to_move(Move::from_usi("5i6i").unwrap()).unwrap();
    let mate = pos.to_move(Move::from_usi("G*1b").unwrap()).unwrap();
    let mut evaluator = batched_constant(Some(4));
    evaluator.preferred = vec![
        make_move_label(first, pos.side_to_move()),
        make_move_label(mate, pos.side_to_move()),
    ];
    let mut search = Search::new(Config {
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
    assert_eq!(result.visits, 3);
    assert_eq!(result.evaluations, 2);
    assert_eq!(evaluator.batches, vec![1, 1]);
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

fn fixed_visit_summary(moves: &[&str], batch_size: usize) -> Result<String> {
    let (mut pos, mut history) = root();
    for usi in moves {
        play(&mut pos, &mut history, usi);
    }
    fixed_position_summary(&mut pos, &mut history, batch_size, 400)
}

fn fixed_position_summary(
    pos: &mut Position,
    history: &mut History,
    batch_size: usize,
    expected_visits: u64,
) -> Result<String> {
    let mut search = Search::new(Config {
        batch_size,
        ..Config::default()
    })?;
    let mut evaluator = Hashed {
        capacity: (batch_size > 1).then_some(batch_size),
    };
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
    Ok(format!(
        "bestmove {} value {:08x} evaluations {} pv {pv} root {root}",
        result.best_move.to_usi(),
        result.value.to_bits(),
        result.evaluations
    ))
}

#[test]
fn default_selection_keeps_fixed_visit_moves_lines_and_root_visits() -> Result<()> {
    const MIDGAME: &[&str] = &[
        "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b",
    ];
    let expected: [(&[&str], usize, &str); 6] = [
        (
            &[],
            1,
            "bestmove 2h6h value 3f02e886 evaluations 400 pv 2h6h 1c1d 5g5f 4c4d 1g1f root 1g1f:23 2g2f:15 3g3f:2 4g4f:28 5g5f:28 6g6f:6 7g7f:16 8g8f:12 9g9f:12 9i9h:4 7i7h:24 2h1h:36 2h3h:18 2h4h:12 2h5h:20 2h6h:44 2h7h:19 4i4h:3 5i4h:5 5i5h:3 5i6h:24 6i5h:8 6i6h:37",
        ),
        (
            &[],
            4,
            "bestmove 2h6h value 3f0376e0 evaluations 400 pv 2h6h 1c1d 5g5f 4c4d 1g1f root 1g1f:27 2g2f:13 3g3f:2 4g4f:10 5g5f:13 6g6f:6 7g7f:16 8g8f:13 9g9f:16 9i9h:4 7i7h:12 2h1h:56 2h3h:20 2h4h:6 2h5h:20 2h6h:62 2h7h:22 4i4h:3 5i4h:7 5i5h:3 5i6h:13 6i5h:17 6i6h:38",
        ),
        (
            &[],
            16,
            "bestmove 2h6h value 3f0170ed evaluations 400 pv 2h6h 1c1d 1g1f 3c3d root 1g1f:7 2g2f:15 3g3f:2 4g4f:10 5g5f:14 6g6f:7 7g7f:21 8g8f:12 9g9f:12 9i9h:4 7i7h:24 2h1h:38 2h3h:15 2h4h:15 2h5h:12 2h6h:71 2h7h:23 4i4h:3 5i4h:5 5i5h:3 5i6h:24 6i5h:15 6i6h:47",
        ),
        (
            MIDGAME,
            1,
            "bestmove 9i9h value 3f00da12 evaluations 400 pv 9i9h 6a7b 2e2d 1c1d 1g1f root 2e2d:45 3g3f:1 4g4f:7 5g5f:6 6g6f:2 7f7e:5 8g8f:12 9g9f:8 1i1h:2 9i9h:68 8i7g:42 3i3h:20 3i4h:24 7i6h:5 2h1h:11 2h2f:6 2h3h:21 2h6h:24 8h3c+:1 8h3c:9 8h4d:5 8h5e:4 4i3h:9 4i5h:17 5i4h:14 5i5h:9 5i6h:8 5i6i:3 7h6h:11",
        ),
        (
            MIDGAME,
            4,
            "bestmove 5i4h value 3eff51fe evaluations 400 pv 5i4h 5a5b 5g5f 1c1d 2e2d root 2e2d:40 3g3f:1 4g4f:15 5g5f:6 6g6f:2 7f7e:4 8g8f:12 9g9f:10 1i1h:2 9i9h:34 8i7g:23 3i3h:19 3i4h:21 7i6h:5 2h1h:11 2h2f:6 2h3h:19 2h6h:26 8h3c+:1 8h3c:11 8h4d:5 8h5e:15 4i3h:10 4i5h:15 5i4h:52 5i5h:10 5i6h:14 5i6i:3 7h6h:7",
        ),
        (
            MIDGAME,
            16,
            "bestmove 5i4h value 3f00c150 evaluations 400 pv 5i4h 2b3c 2e2d 2c2d root 2e2d:14 3g3f:1 4g4f:7 5g5f:7 6g6f:2 7f7e:6 8g8f:16 9g9f:6 1i1h:2 9i9h:52 8i7g:14 3i3h:29 3i4h:22 7i6h:9 2h1h:13 2h2f:7 2h3h:14 2h6h:31 8h3c+:1 8h3c:2 8h4d:5 8h5e:5 4i3h:17 4i5h:18 5i4h:54 5i5h:9 5i6h:7 5i6i:3 7h6h:26",
        ),
    ];
    for (moves, batch_size, summary) in expected {
        assert_eq!(fixed_visit_summary(moves, batch_size)?, summary, "batch {batch_size}");
    }
    Ok(())
}

#[test]
fn terminal_and_distinct_neural_rows_keep_fixed_visit_search_exact() -> Result<()> {
    let mut pos = Position::new();
    pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
    let mut history = History::new(&pos);
    let summary = fixed_position_summary(&mut pos, &mut history, 16, 75)?;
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
    for mv in [
        "5i6i", "5a6a", "6i7i", "6a7a", "7i8i", "7a8a", "8i8h", "8a8b", "8h7h", "8b7b", "7h6h",
        "7b6b", "6h5h", "6b5b", "5h5i", "5b5a",
    ] {
        play(&mut pos, &mut history, mv);
    }
    assert_eq!(history.tree_repetition(15), None);
    assert_eq!(history.tree_repetition(16), Some(Outcome::Draw));
    Ok(())
}
