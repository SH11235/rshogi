use anyhow::Context;

use super::*;

pub(crate) struct OverlapWorkspace {
    format: InputFormat,
    capacity: usize,
    batches: Vec<Batch>,
    reservations: ReservationState,
    bytes: usize,
}

impl OverlapWorkspace {
    pub(crate) fn new(
        slots: usize,
        format: InputFormat,
        capacity: usize,
        search: &Search,
    ) -> Result<Self> {
        let mut batches = Vec::with_capacity(slots);
        for _ in 0..slots {
            batches.push(Batch::new(format, capacity, search.config.max_depth)?);
        }
        let reservations = ReservationState::new(search, capacity, slots)?;
        let bytes = size_of::<Self>() - size_of::<ReservationState>()
            + reservations.bytes
            + batches.iter().map(Batch::allocated_bytes).sum::<usize>();
        Ok(Self {
            format,
            capacity,
            batches,
            reservations,
            bytes,
        })
    }

    pub(crate) fn matches(&self, slots: usize, format: InputFormat, capacity: usize) -> bool {
        self.batches.len() == slots && self.format == format && self.capacity == capacity
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.bytes
    }

    /// 投入順に受け取り、停止後も未回収のスロットをすべて空にする。
    pub(crate) fn run(
        &mut self,
        search: &mut Search,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        control: Control<'_>,
        progress: &mut impl FnMut(&Search),
    ) -> Result<bool> {
        if control.turn_start.is_some() {
            self.run_inner::<true>(search, pos, history, evaluator, control, progress)
        } else {
            self.run_inner::<false>(search, pos, history, evaluator, control, progress)
        }
    }

    fn run_inner<const TRACE: bool>(
        &mut self,
        search: &mut Search,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        mut control: Control<'_>,
        progress: &mut impl FnMut(&Search),
    ) -> Result<bool> {
        self.reservations.resize_for_tree(search);
        let slots = self.batches.len();
        let mut head = 0;
        let mut queued = 0;
        let mut submitted = if TRACE { Some([None; 8]) } else { None };
        let result = (|| {
            let mut memory_full = false;
            let mut finished = false;
            let mut first_leaf = control.turn_start;
            loop {
                while queued < slots && !finished {
                    if search.nodes[0].visits >= control.budget.limits.visits
                        || search.nodes[0].outcome.is_some()
                        || control.search_expired(search, pos)
                    {
                        finished = true;
                        break;
                    }
                    let slot = (head + queued) % slots;
                    let batch = &mut self.batches[slot];
                    let visits = search.nodes[0].visits;
                    let root_expanded = search.nodes[0].expanded;
                    let state = prepare::<TRACE>(
                        search,
                        batch,
                        &mut self.reservations,
                        pos,
                        history,
                        evaluator,
                        (&control, &mut first_leaf),
                    )?;
                    memory_full |= state == Collection::MemoryFull;
                    finished = memory_full || search.nodes[0].outcome.is_some();
                    if search.nodes[0].visits != visits {
                        progress(search);
                    }
                    if state == Collection::Interrupted || finished && !memory_full {
                        batch.cancel(&mut self.reservations, search);
                        continue;
                    }
                    if control.expired()
                        || (control.budget.clock.is_some()
                            && control.budget.expired(search, pos, control.start))
                    {
                        finished = true;
                        batch.cancel(&mut self.reservations, search);
                        break;
                    }
                    if batch.pending.is_empty() {
                        if queued > 0
                            || search.nodes[0].visits == visits
                                && search.nodes[0].expanded == root_expanded
                        {
                            break;
                        }
                        continue;
                    }
                    if !batch.inference.as_ref().expect("collected batch").inputs.is_empty() {
                        let buffer = batch.inference.take().expect("collected batch");
                        evaluator.record_inference_batch(buffer.inputs.view());
                        let inference =
                            evaluator.inference_slots().expect("inference slots available");
                        if let Some((submitted, trace)) = submitted.as_mut().zip(control.turn_start)
                        {
                            let start = Instant::now();
                            let result = inference.submit_timed(slot, buffer);
                            if result.is_err() {
                                trace.inference().record(start, None);
                            }
                            result?;
                            submitted[slot] = Some(start);
                        } else {
                            inference.submit(slot, buffer)?;
                        }
                    }
                    queued += 1;
                }
                if queued == 0 {
                    return Ok(memory_full);
                }
                let batch = &mut self.batches[head];
                finish::<TRACE>(
                    batch,
                    evaluator,
                    head,
                    submitted.as_mut().and_then(|times| times[head].take()).zip(control.turn_start),
                )?;
                search.evaluations += batch
                    .pending
                    .iter()
                    .filter(|pending| matches!(pending.value, LeafValue::Neural(_)))
                    .count() as u64;
                commit::<TRACE>(search, batch, &mut self.reservations, Some(&control));
                search.poll_background_mate();
                head = (head + 1) % slots;
                queued -= 1;
                progress(search);
            }
        })();
        for offset in 0..slots {
            let slot = (head + offset) % slots;
            let batch = &mut self.batches[slot];
            if batch.inference.is_none()
                && let Ok((buffer, _)) = receive::<TRACE>(
                    evaluator,
                    slot,
                    submitted.as_mut().and_then(|times| times[slot].take()).zip(control.turn_start),
                )
            {
                batch.inference = Some(buffer);
            }
            batch.cancel(&mut self.reservations, search);
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.reservations.is_idle() && self.batches.iter().all(Batch::is_idle)
    }
}

#[derive(PartialEq, Eq)]
enum Collection {
    Complete,
    MemoryFull,
    Interrupted,
}

fn prepare<const TRACE: bool>(
    search: &mut Search,
    batch: &mut Batch,
    reservations: &mut ReservationState,
    pos: &mut Position,
    history: &mut History,
    evaluator: &mut impl Evaluator,
    (control, first_leaf): (&Control<'_>, &mut Option<&TurnStart>),
) -> Result<Collection> {
    let limit = batch_limit(search, batch.capacity);
    let count_attempts = search.config.discard_pending_leaf_collisions;
    let mut immediate = 0;
    let mut known = 0;
    let mut cached = 0;
    while batch.pending.len() + immediate < limit
        && reservations.pending_visits()
            < control.budget.limits.visits.saturating_sub(search.nodes[0].visits)
    {
        if TRACE && let Some(trace) = first_leaf.take() {
            trace.selecting();
        }
        let root_expanded = search.nodes[0].expanded;
        match collect_from_root(search, batch, reservations, pos, history, control)? {
            Collected::Neural => {
                if !read_cached_row(batch, evaluator)? {
                    if !search.nodes[0].expanded {
                        break;
                    }
                    continue;
                }
                if count_attempts || search.config.immediate_cache_hits {
                    immediate += 1;
                    search.evaluations += 1;
                } else {
                    cached += 1;
                    defer_cache_hit(batch, cached);
                    if !search.nodes[0].expanded {
                        break;
                    }
                    continue;
                }
            }
            Collected::Known if count_attempts || search.config.immediate_known_leaves => {
                known += 1;
                immediate += usize::from(count_attempts);
            }
            Collected::Discarded => continue,
            Collected::MemoryFull => return Ok(Collection::MemoryFull),
            Collected::ProbeInterrupted => return Ok(Collection::Interrupted),
            Collected::Known | Collected::Blocked | Collected::Stopped => break,
        }
        commit_row::<TRACE>(search, batch, reservations, batch.pending.len() - 1, Some(control));
        batch.pending.pop();
        if search.nodes[0].outcome.is_some()
            || known == limit
            || !root_expanded && (count_attempts || search.config.outgoing_visit_stats)
        {
            break;
        }
    }
    Ok(Collection::Complete)
}

fn defer_cache_hit(batch: &mut Batch, cached: usize) {
    // 推論が使う先頭の miss 行と重ならないよう、cache hit は末尾から格納する。
    let buffer = batch.inference.as_mut().expect("collected batch");
    let from = buffer.inputs.len();
    let to = batch.capacity - cached;
    buffer.values[to] = buffer.values[from];
    let pending = batch.pending.last_mut().expect("cache hit");
    let legal_len = usize::from(pending.legal_len);
    for &label in &batch.labels[from * MAX_MOVES..from * MAX_MOVES + legal_len] {
        buffer.logits[to * MAX_MOVE_LABEL_NUM + label] =
            buffer.logits[from * MAX_MOVE_LABEL_NUM + label];
    }
    batch
        .labels
        .copy_within(from * MAX_MOVES..from * MAX_MOVES + legal_len, to * MAX_MOVES);
    pending.value = LeafValue::Neural(to);
}

fn receive<const TRACE: bool>(
    evaluator: &mut impl Evaluator,
    slot: usize,
    trace: Option<(Instant, &crate::TurnStart)>,
) -> Result<(InferenceBatch, Result<()>)> {
    let slots = evaluator.inference_slots().expect("inference slots available");
    if TRACE && let Some((submitted, trace)) = trace {
        let result = slots.receive_with_timing(slot);
        trace.inference().record_slot(submitted, result.as_ref().ok());
        result.map(|(completion, _)| completion)
    } else {
        slots.receive(slot)
    }
}

fn finish<const TRACE: bool>(
    batch: &mut Batch,
    evaluator: &mut impl Evaluator,
    slot: usize,
    trace: Option<(Instant, &crate::TurnStart)>,
) -> Result<()> {
    if batch.inference.is_some() {
        return Ok(());
    }
    let (buffer, result) = receive::<TRACE>(evaluator, slot, trace)
        .with_context(|| format!("inference slot {slot}"))?;
    batch.inference = Some(buffer);
    result.map_err(|error| anyhow::anyhow!("inference slot {slot}: {error}"))?;
    let buffer = batch.inference.as_ref().expect("completed batch");
    let count = buffer.inputs.len();
    let values = &buffer.values[..count];
    let logits = &buffer.logits[..count * MAX_MOVE_LABEL_NUM];
    validate_outputs(values, logits)?;
    let labels = LegalLabels::new(&batch.labels[..count * MAX_MOVES], MAX_MOVES)?;
    evaluator.store_inferred_batch(buffer.inputs.view(), labels, values, logits)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex};
    use std::thread;

    use rshogi_dl::cache::{CachedEvaluator, PolicyStorage};
    use rshogi_dl::inference::InferenceSlots;
    use rshogi_dl::{EncodedBatch, tokens::TOKEN_COUNT};

    use super::*;

    type TokenRows = Arc<Mutex<Vec<[u8; TOKEN_COUNT]>>>;

    struct Fake {
        delay: Duration,
        rows: TokenRows,
        before_batch: Box<dyn FnMut() -> Result<()>>,
    }

    impl Evaluator for Fake {
        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }

        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(4)
        }

        fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
            anyhow::bail!("unexpected scalar inference")
        }

        fn evaluate_encoded_batch(
            &mut self,
            input: EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            (self.before_batch)()?;
            if !self.delay.is_zero() && input.len() > 1 {
                thread::sleep(self.delay);
            }
            let mut rows = self.rows.lock().unwrap();
            for (row, value) in values.iter_mut().enumerate() {
                let tokens = *input.row(row).unwrap().tokens().unwrap();
                rows.push(tokens);
                let hash = tokens.iter().fold(0u32, |hash, &token| {
                    hash.wrapping_mul(31).wrapping_add(u32::from(token))
                });
                *value = 0.4 + (hash % 23) as f32 / 100.0;
            }
            logits.fill(0.0);
            Ok(())
        }
    }

    fn search() -> Result<(Search, Position, History)> {
        let search = Search::new(Config {
            batch_size: 4,
            tree_memory_mb: 1,
            virtual_loss: true,
            ..Config::default()
        })?;
        let mut position = Position::new();
        position.set_hirate();
        let history = History::new(&position);
        Ok((search, position, history))
    }

    fn fixed_visits(
        n: usize,
        visits: u64,
        delay: Duration,
    ) -> Result<impl PartialEq + std::fmt::Debug> {
        let index = Arc::new(AtomicUsize::new(0));
        let rows = TokenRows::default();
        let mut slots = InferenceSlots::new(n, {
            let rows = rows.clone();
            move || {
                let slot = index.fetch_add(1, Ordering::Relaxed);
                Ok(Fake {
                    delay: if slot == 0 { delay } else { Duration::ZERO },
                    rows: rows.clone(),
                    before_batch: Box::new(|| Ok(())),
                })
            }
        })?;
        let (mut search, mut position, mut history) = search()?;
        let result = search.run(
            &mut position,
            &mut history,
            &mut slots,
            Limits { visits, time: None },
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, visits);
        assert_eq!(result.evaluations, visits);
        assert_eq!(rows.lock().unwrap().len(), visits as usize);
        assert!(search.overlap.as_ref().unwrap().is_idle());
        assert!(history.matches(&position));
        let root_visits: Vec<_> =
            search.root_move_stats().map(|edge| (edge.mv, edge.visits)).collect();
        Ok((result.best_move, result.pv, result.value.to_bits(), root_visits))
    }

    #[test]
    fn fixed_visits_and_fifo_are_independent_of_worker_completion_order() -> Result<()> {
        for slots in [2, 3] {
            for visits in [1, 6, 27, 103] {
                let first = fixed_visits(slots, visits, Duration::ZERO)?;
                assert_eq!(first, fixed_visits(slots, visits, Duration::ZERO)?);
                assert_eq!(first, fixed_visits(slots, visits, Duration::from_millis(2))?);
            }
        }
        Ok(())
    }

    #[test]
    fn all_inflight_slots_are_drained_on_stop_and_error() -> Result<()> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Exit {
            Stop,
            Error,
            Panic,
        }
        for (discard_collisions, exit) in [false, true].into_iter().flat_map(|discard_collisions| {
            [Exit::Stop, Exit::Error, Exit::Panic].map(|exit| (discard_collisions, exit))
        }) {
            let stop = Arc::new(AtomicBool::new(false));
            let rendezvous = Arc::new((Mutex::new(0), Condvar::new()));
            let index = Arc::new(AtomicUsize::new(0));
            let mut slots = InferenceSlots::new(2, {
                let stop = stop.clone();
                let rendezvous = rendezvous.clone();
                move || {
                    let slot = index.fetch_add(1, Ordering::Relaxed);
                    let (stop, rendezvous) = (stop.clone(), rendezvous.clone());
                    let mut calls = 0;
                    Ok(Fake {
                        delay: Duration::ZERO,
                        rows: TokenRows::default(),
                        before_batch: Box::new(move || {
                            calls += 1;
                            let target = if discard_collisions || slot == 1 {
                                1
                            } else {
                                2
                            };
                            if calls == target {
                                let (entered, wake) = &*rendezvous;
                                let mut entered = entered.lock().unwrap();
                                *entered += 1;
                                if *entered == 2 {
                                    if exit == Exit::Stop {
                                        stop.store(true, Ordering::Relaxed);
                                    }
                                    wake.notify_all();
                                }
                                let (entered, timeout) = wake
                                    .wait_timeout_while(entered, Duration::from_secs(2), |n| *n < 2)
                                    .unwrap();
                                drop(entered);
                                ensure!(!timeout.timed_out(), "inference slots did not overlap");
                                if slot == 0 {
                                    match exit {
                                        Exit::Stop => {}
                                        Exit::Error => anyhow::bail!("injected inference error"),
                                        Exit::Panic => panic!("injected worker panic"),
                                    }
                                }
                            }
                            Ok(())
                        }),
                    })
                }
            })?;
            let (mut search, mut position, mut history) = search()?;
            search.push_node();
            if discard_collisions {
                search.config.outgoing_visit_stats = true;
                search.config.discard_pending_leaf_collisions = true;
                search.nodes[0].expanded = true;
                search.nodes[0].edge_count = 2;
                for (text, prior) in [("7g7f", 0.875), ("2g2f", 0.125)] {
                    search.edges.push(Edge {
                        mv: position.to_move(Move::from_usi(text).unwrap()).unwrap(),
                        prior,
                        child: None,
                        visits: 0,
                        value_sum: 0.0,
                    });
                }
                search.config.cpuct = 100.0;
            }
            let mut workspace = OverlapWorkspace::new(2, InputFormat::StmTokensV1, 4, &search)?;
            let result = workspace.run(
                &mut search,
                &mut position,
                &mut history,
                &mut slots,
                Control {
                    budget: Limits {
                        visits: 100,
                        time: None,
                    }
                    .into(),
                    stop: &stop,
                    start: Instant::now(),
                    history_len: 1,
                    turn_start: None,
                },
                &mut |_| {},
            );
            assert_eq!(*rendezvous.0.lock().unwrap(), 2);
            match exit {
                Exit::Stop => {
                    result?;
                    assert!(stop.load(Ordering::Relaxed));
                    assert_eq!(search.nodes[0].visits, if discard_collisions { 2 } else { 9 });
                }
                Exit::Error => {
                    let error = result.unwrap_err();
                    assert_eq!(error.to_string(), "inference slot 0: injected inference error");
                }
                Exit::Panic => {
                    let error = result.unwrap_err();
                    assert!(format!("{error:#}").contains("inference worker disconnected"));
                }
            }
            assert!(workspace.reservations.is_idle());
            assert_eq!(slots.is_disconnected(), exit == Exit::Panic);
            assert!(history.matches(&position));
            assert!(search.path.is_empty());
            if exit == Exit::Panic {
                continue;
            }
            assert!(workspace.is_idle());
            stop.store(false, Ordering::Relaxed);
            let resumed = search.run(
                &mut position,
                &mut history,
                &mut slots,
                Limits {
                    visits: 9,
                    time: None,
                },
                &stop,
            )?;
            assert_eq!(resumed.visits, 9);
        }
        Ok(())
    }

    #[test]
    fn immediate_known_leaves_do_not_starve_queued_inference() -> Result<()> {
        let (mut search, mut position, mut history) = search()?;
        search.config.immediate_known_leaves = true;
        let mut legal = MoveList::new();
        search.generate_moves(&position, &mut legal);
        search.push_node();
        search.push_node();
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 2;
        search.nodes[1].outcome = Some(Outcome::Draw);
        search.edges.extend([
            Edge {
                mv: legal.as_slice()[0],
                prior: 1.0,
                child: None,
                visits: 0,
                value_sum: 0.0,
            },
            Edge {
                mv: legal.as_slice()[1],
                prior: 0.0,
                child: Some(1),
                visits: 0,
                value_sum: 0.0,
            },
        ]);
        let mut evaluator = InferenceSlots::new(2, || {
            Ok(Fake {
                delay: Duration::ZERO,
                rows: TokenRows::default(),
                before_batch: Box::new(|| Ok(())),
            })
        })?;
        let mut workspace = OverlapWorkspace::new(2, InputFormat::StmTokensV1, 4, &search)?;
        workspace.run(
            &mut search,
            &mut position,
            &mut history,
            &mut evaluator,
            Control {
                budget: Limits {
                    visits: 32,
                    time: None,
                }
                .into(),
                stop: &AtomicBool::new(false),
                start: Instant::now(),
                history_len: 1,
                turn_start: None,
            },
            &mut |_| {},
        )?;
        assert_eq!(search.nodes[0].visits, 32);
        assert!(search.edges[0].visits > 1);
        assert!(workspace.is_idle());
        Ok(())
    }

    #[test]
    fn slots_share_cache_and_account_for_workspace() -> Result<()> {
        for storage in [PolicyStorage::FullPolicy, PolicyStorage::LegalMoves] {
            for immediate in [false, true] {
                let rows = TokenRows::default();
                let slots = InferenceSlots::new(3, {
                    let rows = rows.clone();
                    move || {
                        Ok(Fake {
                            delay: Duration::ZERO,
                            rows: rows.clone(),
                            before_batch: Box::new(|| Ok(())),
                        })
                    }
                })?;
                let (mut search, mut position, mut history) = search()?;
                search.config.immediate_cache_hits = immediate;
                let single = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
                let mut evaluator = CachedEvaluator::with_storage(slots, 1, storage)?;
                let limits = Limits {
                    visits: 25,
                    time: None,
                };
                let stop = AtomicBool::new(false);
                let cold =
                    search.run(&mut position, &mut history, &mut evaluator, limits, &stop)?;
                assert_eq!(cold.visits, 25);
                assert_eq!(evaluator.nn_positions(), 25);
                assert_eq!(evaluator.stats().requests, 25);
                assert_eq!(evaluator.stats().hits, 0);
                assert_eq!(evaluator.stats().nn_calls, 7);
                let cold_rows = rows.lock().unwrap().clone();
                for (row, input) in cold_rows.iter().enumerate() {
                    assert!(!cold_rows[..row].contains(input), "duplicate leaf within first ply");
                }
                let bytes = search.batch_workspace_bytes();
                let per_batch = single.batch.allocated_bytes();
                assert!(bytes >= 3 * per_batch);
                assert!(bytes < 3 * single.allocated_bytes());
                evaluator.reset_stats();
                let warm =
                    search.run(&mut position, &mut history, &mut evaluator, limits, &stop)?;
                assert_eq!(warm.visits, 25);
                assert_eq!(search.batch_workspace_bytes(), bytes);
                assert_eq!(evaluator.stats().requests, 25);
                assert!(evaluator.stats().hits > 0);
                assert_eq!(evaluator.stats().hits + evaluator.nn_positions(), 25);
                assert!(search.overlap.as_ref().unwrap().is_idle());
            }
        }
        Ok(())
    }
}
