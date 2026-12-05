use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread;

use anyhow::Context;
use rshogi_dl::cache::ParallelCache;
use rshogi_dl::inference::{InferenceBatch, InferenceSlots};
use rshogi_dl::{InputFormat, LegalLabels};

use crate::*;

mod arena;
mod worker;

pub(super) use arena::Tree;
pub(super) use arena::limits;

const WORKER_RETRY: Duration = Duration::from_micros(100);
const CLOCK_INTERVAL: Duration = Duration::from_millis(5);

struct Run<'a, 'cache> {
    tree: Tree,
    cache: &'a ParallelCache<'cache>,
    config: &'a Config,
    rules: TerminalRules,
    side: Color,
    track_proofs: bool,
    start: Instant,
    history_len: usize,
    stop: &'a AtomicBool,
    deadline: Option<&'a OnceLock<Option<Instant>>>,
    probe_budget: ClockLimits,
    visits: u64,
    remaining: AtomicU64,
    completed: AtomicU64,
    evaluations: AtomicU64,
    cancelled: AtomicBool,
    memory_full: AtomicBool,
}

impl Run<'_, '_> {
    // 統計の読み取り順に関係なく、完了分と処理中の合計を制限する。
    fn reserve_visit(&self) -> bool {
        let mut remaining = self.remaining.load(Relaxed);
        while remaining != 0 {
            match self.remaining.compare_exchange_weak(remaining, remaining - 1, Relaxed, Relaxed) {
                Ok(_) => return true,
                Err(observed) => remaining = observed,
            }
        }
        false
    }

    fn return_visit(&self) {
        self.remaining.fetch_add(1, Relaxed);
    }

    fn expired(&self) -> bool {
        self.cancelled.load(Relaxed)
            || expired(self.stop, self.start, self.probe_budget.limits.time, self.deadline)
    }

    fn stop_collecting(&self) -> bool {
        self.expired()
            || self.memory_full.load(Relaxed)
            || self.completed.load(Relaxed) == self.visits
            || self.tree.node(0).state().outcome.is_some()
    }
}

fn expired(
    stop: &AtomicBool,
    start: Instant,
    hard_limit: Option<Duration>,
    deadline: Option<&OnceLock<Option<Instant>>>,
) -> bool {
    stop.load(Relaxed)
        || hard_limit.is_some_and(|time| search_elapsed(start) >= time)
        || deadline
            .and_then(OnceLock::get)
            .copied()
            .flatten()
            .is_some_and(|d| Instant::now() >= d)
}

struct Packet {
    batch: Option<InferenceBatch>,
    labels: Vec<usize>,
}

impl Packet {
    fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Ok(Self {
            batch: Some(InferenceBatch::new(format, capacity)?),
            labels: vec![LegalLabels::END; capacity * MAX_MOVES],
        })
    }

    fn batch(&self) -> &InferenceBatch {
        self.batch.as_ref().expect("worker inference buffer")
    }

    fn batch_mut(&mut self) -> &mut InferenceBatch {
        self.batch.as_mut().expect("worker inference buffer")
    }

    fn complete(&mut self, cache: &ParallelCache<'_>, batch: InferenceBatch) -> Result<()> {
        let count = batch.inputs.len();
        let values = &batch.values[..count];
        let logits = &batch.logits[..count * MAX_MOVE_LABEL_NUM];
        batch::validate_outputs(values, logits)?;
        let labels = LegalLabels::new(&self.labels[..count * MAX_MOVES], MAX_MOVES)?;
        cache.store(batch.inputs.view(), labels, values, logits)?;
        self.batch = Some(batch);
        Ok(())
    }
}

struct Request {
    id: usize,
    packet: Packet,
    queued: Instant,
}

struct CancelOnDrop<'a>(&'a AtomicBool);

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

struct Coordinator<'a, 'cache> {
    slots: &'a mut InferenceSlots,
    cache: &'a ParallelCache<'cache>,
    requests: Receiver<Request>,
    responses: Vec<SyncSender<Result<Option<Packet>>>>,
    inflight: Vec<Option<Request>>,
    thread: thread::Thread,
    queue_delay: Duration,
    completion_delay: Duration,
    batches: u64,
}

impl Coordinator<'_, '_> {
    fn dispatch(&mut self, slot: usize, mut request: Request) {
        let batch = request.packet.batch.take().expect("collected inference batch");
        self.cache.record(batch.inputs.view());
        self.queue_delay += request.queued.elapsed();
        self.batches += 1;
        match self.slots.submit_notifying(slot, batch, self.thread.clone()) {
            Ok(()) => self.inflight[slot] = Some(request),
            Err(error) => {
                let _ = self.responses[request.id].send(Err(error));
            }
        }
    }

    fn receive(&mut self) {
        for (slot, entry) in self.inflight.iter_mut().enumerate() {
            if entry.is_none() {
                continue;
            }
            let reply = match self.slots.try_receive_timed(slot) {
                Ok(None) => continue,
                Ok(Some(((batch, result), ready))) => {
                    if let Some(ready) = ready {
                        self.completion_delay += ready.elapsed();
                    }
                    result.map(|()| batch)
                }
                Err(error) => Err(error),
            };
            let Request { id, mut packet, .. } = entry.take().expect("pending inference");
            let result = reply.and_then(|batch| {
                packet.complete(self.cache, batch)?;
                Ok(Some(packet))
            });
            let _ = self.responses[id].send(result);
        }
    }
}

impl Drop for Coordinator<'_, '_> {
    fn drop(&mut self) {
        self.responses.clear();
        for (slot, request) in self.inflight.iter().enumerate() {
            if request.is_some() {
                let _ = self.slots.receive(slot);
            }
        }
    }
}

fn clock_expired(
    budget: &mut ClockLimits,
    search: &mut Search,
    tree: &Tree,
    pos: &mut Position,
    start: Instant,
) -> bool {
    let clock = budget.clock.expect("clock budget");
    let elapsed = search_elapsed(start);
    if elapsed >= clock.deadline.min(clock.maximum) {
        return true;
    }

    let mut sample = search.distribution_sample.take();
    let view = View::shared(search, tree);
    let root = view.node(0);
    let mut edges = [Edge {
        mv: Move::NONE,
        prior: 0.0,
        child: None,
        visits: 0,
        value_sum: 0.0,
    }; MAX_MOVES];
    let edges = &mut edges[..root.edge_count];
    for (i, edge) in edges.iter_mut().enumerate() {
        *edge = view.edge(root.first_edge + i);
    }
    let mut expired = sample.as_mut().is_some_and(|sample| {
        root.visits
            .saturating_sub(u64::from(!search.config.dlshogi_parent_stats))
            .saturating_sub(sample.total)
            >= clock.distribution.interval.max(1)
            && sample.update(budget, clock, edges, elapsed)
    });
    if !expired {
        let work = (search.inherited_visits > 0 || !search.search_delay.is_zero()).then_some((
            root.visits - search.inherited_visits,
            elapsed.saturating_sub(search.search_delay),
        ));
        expired = budget.clock_expired_ranked(
            elapsed,
            edges,
            |edge| view.rank(*edge),
            work,
            |a, b| view.lines_converge(pos, root.first_edge + a, root.first_edge + b),
        );
        if clock.extend
            && budget.clock.is_some_and(|c| !c.extend)
            && let Some(sample) = &mut sample
        {
            sample.extended = true;
        }
    }
    search.distribution_sample = sample;
    expired
}

pub(super) fn run(
    search: &mut Search,
    pos: &mut Position,
    history: &History,
    evaluator: &mut impl Evaluator,
    control: batch::Control<'_>,
    deadline: Option<&OnceLock<Option<Instant>>>,
    (interval, progress, fallback): (Duration, &mut impl FnMut(&SearchResult), Move),
) -> Result<bool> {
    let inference = evaluator.parallel_inference().context("missing inference slots")?;
    let (slots, format, capacity) = inference.slots.layout();
    let mut budget = control.budget;
    let hard_limit = budget
        .clock
        .map_or(budget.limits.time, |clock| Some(clock.maximum.min(clock.deadline)));
    let probe_budget = ClockLimits::from(Limits {
        time: hard_limit,
        visits: u64::MAX,
    });
    let visits = budget.limits.visits - search.inherited_visits;
    let config = search.config.clone();
    let Some(tree) = Tree::from_search(search, || {
        expired(control.stop, control.start, budget.limits.time, deadline)
    }) else {
        return Ok(false);
    };
    let run = Run {
        tree,
        cache: &inference.cache,
        config: &config,
        rules: config.terminal_rules(),
        side: search.root_side,
        track_proofs: search.proofs.is_some(),
        start: control.start,
        history_len: control.history_len,
        stop: control.stop,
        deadline,
        probe_budget,
        visits,
        remaining: AtomicU64::new(visits),
        completed: AtomicU64::new(0),
        evaluations: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        memory_full: AtomicBool::new(false),
    };
    let capacity = capacity.min(config.batch_size);
    let workers = (0..config.threads)
        .map(|_| {
            Ok((
                worker::Worker::new(&run, pos, history, format, capacity)?,
                worker::Batch::new(format, capacity, config.max_depth)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    search.parallel_workspace_bytes = workers
        .iter()
        .map(|(worker, spare)| worker.allocated_bytes() + spare.allocated_bytes())
        .sum();
    let (submit, requests) = sync_channel(2 * config.threads);
    let coordinator = Coordinator {
        slots: inference.slots,
        cache: run.cache,
        requests,
        responses: Vec::with_capacity(2 * config.threads),
        inflight: (0..slots).map(|_| None).collect(),
        thread: thread::current(),
        queue_delay: Duration::ZERO,
        completion_delay: Duration::ZERO,
        batches: 0,
    };
    let (result, worker_panicked) = thread::scope(|scope| {
        let mut coordinator = coordinator;
        let _cancel = CancelOnDrop(&run.cancelled);
        let mut workers_handles = Vec::with_capacity(config.threads);
        let mut result = Ok(());
        for (id, (worker, spare)) in workers.into_iter().enumerate() {
            let (first, response_first) = sync_channel(1);
            let (second, response_second) = sync_channel(1);
            let submit = submit.clone();
            let run = &run;
            let wake = coordinator.thread.clone();
            let handle = thread::Builder::new()
                .name(format!("dl-search-{id}"))
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        worker.run(
                            run,
                            id,
                            (&submit, &wake),
                            &[response_first, response_second],
                            spare,
                        )
                    }));
                    drop(submit);
                    wake.unpark();
                    match result {
                        Ok(result) => result,
                        Err(panic) => {
                            run.cancelled.store(true, Relaxed);
                            resume_unwind(panic);
                        }
                    }
                });
            match handle {
                Ok(handle) => {
                    coordinator.responses.extend([first, second]);
                    workers_handles.push(handle);
                }
                Err(error) => {
                    run.cancelled.store(true, Relaxed);
                    result = Err(error).context("cannot start search worker");
                    break;
                }
            }
        }
        drop(submit);
        let mut last_clock = Instant::now();
        let mut last_progress = control.start;
        'search: loop {
            if run.expired() {
                run.cancelled.store(true, Relaxed);
            }
            let report = !interval.is_zero() && last_progress.elapsed() >= interval;
            let check_clock = budget.clock.is_some()
                && (last_clock.elapsed() >= CLOCK_INTERVAL
                    || budget
                        .limits
                        .time
                        .is_some_and(|time| search_elapsed(control.start) >= time));
            if !run.cancelled.load(Relaxed) && (report || check_clock) {
                if check_clock {
                    if clock_expired(&mut budget, search, &run.tree, pos, control.start) {
                        run.cancelled.store(true, Relaxed);
                    }
                    last_clock = Instant::now();
                }
                if report {
                    progress(&View::shared(search, &run.tree).snapshot(
                        fallback,
                        false,
                        run.evaluations.load(Relaxed),
                    ));
                    last_progress = Instant::now();
                }
            }
            coordinator.receive();
            while let Some(slot) = coordinator.inflight.iter().position(Option::is_none) {
                match coordinator.requests.try_recv() {
                    Ok(request) => {
                        if run.expired() {
                            let _ = coordinator.responses[request.id].send(Ok(None));
                        } else {
                            coordinator.dispatch(slot, request);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break 'search,
                }
            }
            // 投入・完了の通知は park の前に届いても失われない。
            let clock_wait =
                budget.clock.map(|_| CLOCK_INTERVAL.saturating_sub(last_clock.elapsed()));
            let progress_wait =
                (!interval.is_zero()).then(|| interval.saturating_sub(last_progress.elapsed()));
            let elapsed = search_elapsed(control.start);
            let time_wait = budget.limits.time.map(|limit| limit.saturating_sub(elapsed));
            let ponder_wait = deadline
                .and_then(OnceLock::get)
                .copied()
                .flatten()
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let wait = clock_wait
                .into_iter()
                .chain(progress_wait)
                .chain(time_wait)
                .chain(ponder_wait)
                .min();
            if run.cancelled.load(Relaxed) {
                thread::park();
            } else if let Some(wait) = wait {
                thread::park_timeout(wait);
            } else {
                thread::park();
            }
        }
        search.parallel_stats.queue_delay = coordinator.queue_delay;
        search.parallel_stats.completion_delay = coordinator.completion_delay;
        search.parallel_stats.batches = coordinator.batches;
        let mut worker_panicked = false;
        for handle in workers_handles {
            let Ok((worker, stats)) = handle.join() else {
                worker_panicked = true;
                result = Err(anyhow::anyhow!("search worker panicked"));
                continue;
            };
            if result.is_ok() {
                result = worker;
            }
            search.parallel_stats.collisions += stats.collisions;
            search.parallel_stats.lock_waits += stats.lock_waits;
            search.parallel_stats.lock_wait += stats.lock_wait;
        }
        (result, worker_panicked)
    });
    if worker_panicked {
        arena::clear(search);
        return result.map(|()| false);
    }
    run.tree.assert_no_reservations();
    search.shared_tree = Some(run.tree);
    search.evaluations = run.evaluations.load(Relaxed);
    result?;
    Ok(run.memory_full.load(Relaxed))
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::AtomicUsize;

    use rshogi_dl::{EncodedBatch, InputFormat};

    use super::*;

    #[derive(Clone, Default)]
    pub(super) struct Dummy {
        pub preferred: Option<usize>,
        calls: Arc<AtomicUsize>,
        stop: Option<Arc<AtomicBool>>,
        disconnect: bool,
        delay: Duration,
    }

    impl Evaluator for Dummy {
        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }

        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(8)
        }

        fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
            anyhow::bail!("unexpected scalar inference")
        }

        fn evaluate_encoded_batch(
            &mut self,
            _: EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            let call = self.calls.fetch_add(1, Relaxed);
            assert!(!self.disconnect || call < 1, "inference worker disconnected");
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            if call == 2
                && let Some(stop) = &self.stop
            {
                stop.store(true, Relaxed);
            }
            values.fill(0.625);
            logits.fill(0.0);
            if let Some(label) = self.preferred {
                for row in logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0 {
                    row[label] = 80.0;
                }
            }
            Ok(())
        }
    }

    pub(super) fn config() -> Config {
        Config {
            threads: 2,
            batch_size: 8,
            tree_memory_mb: 1,
            virtual_loss: true,
            discard_pending_leaf_collisions: true,
            outcome_bounds: true,
            ..Config::default()
        }
    }

    pub(super) fn startpos() -> Result<(Position, History)> {
        let mut pos = Position::new();
        pos.set_sfen(rshogi_core::position::SFEN_HIRATE)?;
        let history = History::new(&pos);
        Ok((pos, history))
    }

    fn slots(dummy: Dummy) -> Result<InferenceSlots> {
        InferenceSlots::new(2, move || Ok(dummy.clone()))
    }

    fn fixed(visits: u64) -> Limits {
        Limits { visits, time: None }
    }

    #[test]
    fn progress_unwind_drains_a_submitted_batch() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(config())?;
        let dummy = Dummy {
            delay: Duration::from_millis(5),
            ..Dummy::default()
        };
        let calls = dummy.calls.clone();
        let mut evaluator = slots(dummy)?;
        let stop = AtomicBool::new(false);
        let unwind = catch_unwind(AssertUnwindSafe(|| {
            search.run_with_progress(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(25),
                &stop,
                (Duration::from_micros(50), |_| {
                    assert_eq!(calls.load(Relaxed), 0, "progress callback unwound");
                }),
            )
        }));
        assert!(unwind.is_err());
        assert!(!evaluator.is_disconnected());
        assert_eq!(search.run(&mut pos, &mut history, &mut evaluator, fixed(1), &stop)?.visits, 1);
        Ok(())
    }

    #[test]
    fn strict_visit_limit_and_reservations_for_two_to_four_workers() -> Result<()> {
        for threads in 2..=4 {
            for dlshogi_parent_stats in [false, true] {
                let (mut pos, mut history) = startpos()?;
                let mut search = Search::new(Config {
                    threads,
                    dlshogi_parent_stats,
                    ..config()
                })?;
                let mut evaluator = slots(Dummy::default())?;
                for visits in [1, 2, 3, 9, 61, 129] {
                    let result = search.run(
                        &mut pos,
                        &mut history,
                        &mut evaluator,
                        fixed(visits),
                        &AtomicBool::new(false),
                    )?;
                    assert_eq!(result.visits, visits);
                    assert_eq!(
                        search.root_move_visits().map(|(_, v)| v).sum::<u64>(),
                        visits - u64::from(!dlshogi_parent_stats)
                    );
                    assert!(history.matches(&pos));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn memory_full_and_disconnect_allow_following_search() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(config())?;
        let stop = AtomicBool::new(false);
        let mut evaluator = slots(Dummy {
            disconnect: true,
            ..Dummy::default()
        })?;
        let error = search
            .run(&mut pos, &mut history, &mut evaluator, fixed(128), &stop)
            .unwrap_err();
        assert!(error.to_string().contains("disconnected"), "{error:#}");
        assert!(evaluator.is_disconnected());
        assert!(history.matches(&pos));
        let mut evaluator = slots(Dummy::default())?;
        let result = search.run(&mut pos, &mut history, &mut evaluator, fixed(10_000), &stop)?;
        assert!(result.memory_full);
        assert!(result.visits < 10_000);
        assert_eq!(
            search.run(&mut pos, &mut history, &mut evaluator, fixed(17), &stop)?.visits,
            17
        );
        Ok(())
    }

    #[test]
    fn stop_drains_pending_batches_and_compacts_the_selected_subtree() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            dlshogi_subtree_reuse: true,
            ..config()
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut evaluator = slots(Dummy {
            stop: Some(stop.clone()),
            ..Dummy::default()
        })?;
        search.continue_ponder_at_root(42);
        let stopped = search.run(&mut pos, &mut history, &mut evaluator, fixed(1000), &stop)?;
        assert!(stop.load(Relaxed));
        assert!((2..1000).contains(&stopped.visits));
        let old_child = search.child_after(0, stopped.best_move).unwrap();
        let inherited = search.view().node(old_child).visits;
        assert!(inherited > 0);
        pos.do_move(stopped.best_move, pos.gives_check(stopped.best_move));
        history.push(&pos);
        stop.store(false, Relaxed);
        search.continue_ponder_at_root(42);
        let reused = search.run(&mut pos, &mut history, &mut evaluator, fixed(19), &stop)?;
        assert_eq!(search.inherited_visits, inherited);
        assert_eq!(reused.visits, 19);
        assert_eq!(search.view().node(0).visits, inherited + 19);
        Ok(())
    }

    #[test]
    fn hand_repetition_and_mover_draw_keep_their_leaf_semantics() -> Result<()> {
        let cases: [(&str, &[&str], Option<Outcome>); 3] = [
            ("P", &["P*5b", "5a5b", "5i5h", "5b4a", "5h5i", "4a5a"], Some(Outcome::Loss)),
            (
                "p",
                &[
                    "5i5h", "P*5g", "5h5g", "5a5b", "5g5h", "5b4a", "5h5i", "4a5a",
                ],
                Some(Outcome::Win),
            ),
            (
                "-",
                &[
                    "5i5h", "5a5b", "5h5i", "5b5a", "5i5h", "5a5b", "5h5i", "5b5a", "5i5h", "5a5b",
                    "5h5i", "5b5a",
                ],
                Some(Outcome::Draw),
            ),
        ];
        for (hand, line, outcome) in cases {
            let mut pos = Position::new();
            pos.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 b {hand} 1"))?;
            let mut history = History::new(&pos);
            let (last, prefix) = line.split_last().unwrap();
            for mv in prefix {
                crate::tests::play(&mut pos, &mut history, mv);
            }
            let mv = pos.to_move(Move::from_usi(last).unwrap()).unwrap();
            let mut evaluator = slots(Dummy {
                preferred: Some(make_move_label(mv, pos.side_to_move())),
                ..Dummy::default()
            })?;
            let mut search = Search::new(Config {
                dlshogi_repetition: hand == "-",
                draw_value_mode: DrawValueMode::Mover,
                mover_draw_values: [0.25, 0.75],
                hand_repetition: HandRepetitionMode::Proven,
                ..config()
            })?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(2),
                &AtomicBool::new(false),
            )?;
            let child = search.child_after(0, mv).unwrap();
            assert_eq!(search.view().node(child).outcome, outcome, "{hand}");
            assert_eq!(result.evaluations, 1);
            if outcome == Some(Outcome::Draw) {
                assert_eq!(search.view().node(child).value_sum, 0.25);
                assert_eq!(result.outcome, None);
            }
            if outcome == Some(Outcome::Loss) {
                assert_eq!(result.outcome, Some(Outcome::Win));
                assert_eq!(search.view().proof(0).unwrap().distance, 1);
            }
        }
        Ok(())
    }
}
