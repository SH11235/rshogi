use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Condvar, Mutex};
use std::thread;

use anyhow::Context;
use rshogi_dl::cache::ParallelCache;
use rshogi_dl::inference::{InferenceBatch, InferenceSlot, InferenceSlots};
use rshogi_dl::{InputFormat, LegalLabels};

use crate::*;

mod arena;
mod worker;

pub(super) use arena::Tree;
pub(super) use arena::limits;

const WORKER_RETRY: Duration = Duration::from_micros(100);
const CLOCK_INTERVAL: Duration = Duration::from_millis(5);
const COLLISION_STOP_POLL: Duration = Duration::from_millis(5);

#[derive(Default)]
struct LeafProgress {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl LeafProgress {
    fn generation(&self) -> u64 {
        *self.generation.lock().expect("leaf progress")
    }

    fn notify(&self) {
        let mut generation = self.generation.lock().expect("leaf progress");
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    fn wait(&self, observed: u64, run: &Run<'_, '_>) {
        let mut generation = self.generation.lock().expect("leaf progress");
        // stop は外部から書き込まれるため、葉の反映がなくても期限と停止を確認する。
        while *generation == observed && !run.stop_collecting() {
            (generation, _) = self
                .changed
                .wait_timeout(generation, COLLISION_STOP_POLL)
                .expect("leaf progress");
        }
    }
}

#[derive(Default)]
struct PendingLeaves {
    current: AtomicU64,
    peak: AtomicU64,
}

impl PendingLeaves {
    fn add(&self) {
        let current = self.current.fetch_add(1, Relaxed) + 1;
        self.peak.fetch_max(current, Relaxed);
    }

    fn remove(&self) {
        self.current.fetch_sub(1, Relaxed);
    }
}

struct Run<'a, 'cache> {
    tree: Tree,
    coordinator: thread::Thread,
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
    turn_start: Option<&'a TurnStart>,
    visits: u64,
    remaining: AtomicU64,
    completed: AtomicU64,
    evaluations: AtomicU64,
    cancelled: AtomicBool,
    memory_full: AtomicBool,
    leaf_progress: Option<LeafProgress>,
    pending_leaves: Option<PendingLeaves>,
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

    fn cancel(&self) {
        if !self.cancelled.swap(true, Relaxed)
            && let Some(progress) = &self.leaf_progress
        {
            progress.notify();
        }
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
            || self.tree.node(self.tree.root()).state().outcome.is_some()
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
    #[cfg(feature = "inference-diagnostics")]
    timing: BatchTiming,
}

impl Packet {
    fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Ok(Self {
            batch: Some(InferenceBatch::new(format, capacity)?),
            labels: vec![LegalLabels::END; capacity * MAX_MOVES],
            #[cfg(feature = "inference-diagnostics")]
            timing: BatchTiming::default(),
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

#[cfg(feature = "inference-diagnostics")]
#[derive(Default)]
struct BatchTiming {
    collect: Duration,
    queued: Option<Instant>,
    started: Option<Instant>,
    ready: Option<Instant>,
}

type Reply = Result<(Packet, bool)>;

struct Request {
    id: usize,
    packet: Packet,
    queued: Instant,
}

struct DirectSlots<'a> {
    idle: Mutex<Vec<InferenceSlot<'a>>>,
    returned: Condvar,
}

impl<'a> DirectSlots<'a> {
    fn new(slots: &'a mut InferenceSlots) -> Self {
        Self {
            idle: Mutex::new(slots.borrow_slots().collect()),
            returned: Condvar::new(),
        }
    }

    fn acquire(&self) -> SlotLease<'_, 'a> {
        let idle = self.idle.lock().expect("inference slots");
        let mut idle =
            self.returned.wait_while(idle, |idle| idle.is_empty()).expect("inference slots");
        SlotLease {
            pool: self,
            slot: idle.pop(),
        }
    }
}

struct SlotLease<'a, 'slots> {
    pool: &'a DirectSlots<'slots>,
    slot: Option<InferenceSlot<'slots>>,
}

impl Drop for SlotLease<'_, '_> {
    fn drop(&mut self) {
        let slot = self.slot.take().expect("borrowed inference slot");
        self.pool.idle.lock().expect("inference slots").push(slot);
        self.pool.returned.notify_one();
    }
}

enum Transport<'a, 'slots> {
    Direct(&'a DirectSlots<'slots>),
    Coordinated {
        id: usize,
        request: &'a SyncSender<Request>,
        responses: &'a [Receiver<Reply>],
    },
}

struct CancelOnDrop<'a, 'run, 'cache>(&'a Run<'run, 'cache>);

impl Drop for CancelOnDrop<'_, '_, '_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Coordinator<'a, 'cache> {
    slots: &'a mut InferenceSlots,
    cache: &'a ParallelCache<'cache>,
    requests: Receiver<Request>,
    responses: Vec<SyncSender<Reply>>,
    inflight: Vec<Option<Request>>,
    thread: thread::Thread,
    queue_delay: Duration,
    completion_delay: Duration,
    batches: u64,
}

impl Coordinator<'_, '_> {
    fn dispatch<const TRACE: bool>(
        &mut self,
        slot: usize,
        mut request: Request,
        trace: Option<&TurnStart>,
    ) {
        let batch = request.packet.batch.take().expect("collected inference batch");
        self.cache.record(batch.inputs.view());
        self.queue_delay += request.queued.elapsed();
        self.batches += 1;
        // キュー待ちを集計した後は、同じ欄でこのバッチの投入時刻を保持できる。
        if TRACE {
            request.queued = Instant::now();
        }
        match self.slots.submit_notifying(slot, batch, self.thread.clone()) {
            Ok(()) => self.inflight[slot] = Some(request),
            Err(error) => {
                if TRACE && let Some(trace) = trace {
                    trace.inference().record(request.queued, None);
                }
                let _ = self.responses[request.id].send(Err(error));
            }
        }
    }

    fn receive<const TRACE: bool>(&mut self, trace: Option<&TurnStart>) {
        for (slot, entry) in self.inflight.iter_mut().enumerate() {
            let Some(request) = entry.as_ref() else {
                continue;
            };
            let completion = self.slots.try_receive_with_timing(slot);
            if TRACE
                && let Some(trace) = trace
                && !matches!(completion, Ok(None))
            {
                trace
                    .inference()
                    .record_slot(request.queued, completion.as_ref().ok().and_then(Option::as_ref));
            }
            let reply = match completion {
                Ok(None) => continue,
                Ok(Some(((batch, result), timing))) => {
                    #[cfg(feature = "inference-diagnostics")]
                    if let Some(request) = entry {
                        request.packet.timing.started = timing.received;
                        request.packet.timing.ready = timing.ready;
                    }
                    if let Some(ready) = timing.ready {
                        self.completion_delay += ready.elapsed();
                    }
                    result.map(|()| batch)
                }
                Err(error) => Err(error),
            };
            let Request { id, mut packet, .. } = entry.take().expect("pending inference");
            let result = reply.and_then(|batch| {
                packet.complete(self.cache, batch)?;
                Ok((packet, true))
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
    let root = view.node(view.root());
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
            .saturating_sub(u64::from(!search.config.outgoing_visit_stats))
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

pub(super) struct Workspace {
    workers: Vec<(worker::Worker, Option<worker::Batch>)>,
    /// 全ワーカーで共有する葉の 5 手判定の反証キャッシュ。
    refutations: Option<mate::RefutationCache>,
    format: InputFormat,
    capacity: usize,
}

impl Workspace {
    fn new(
        config: &Config,
        pos: &Position,
        history: &History,
        format: InputFormat,
        capacity: usize,
    ) -> Result<Self> {
        let workers = (0..config.threads)
            .map(|_| {
                Ok((
                    worker::Worker::new(config, pos, history, format, capacity)?,
                    (config.worker_batches == 2)
                        .then(|| worker::Batch::new(format, capacity, config.max_depth))
                        .transpose()?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            workers,
            refutations: mate::refutation_cache(config.leaf_mate_plies)?,
            format,
            capacity,
        })
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.workers
            .iter()
            .map(|(worker, spare)| {
                worker.allocated_bytes() + spare.as_ref().map_or(0, worker::Batch::allocated_bytes)
            })
            .sum()
    }
}

pub(super) fn run(
    search: &mut Search,
    pos: &mut Position,
    history: &History,
    evaluator: &mut impl Evaluator,
    control: batch::Control<'_>,
    deadline: Option<&OnceLock<Option<Instant>>>,
    output: (Duration, &mut impl FnMut(&SearchResult), Move),
) -> Result<(bool, bool)> {
    if control.turn_start.is_some() {
        run_inner::<true>(search, pos, history, evaluator, control, deadline, output)
    } else {
        run_inner::<false>(search, pos, history, evaluator, control, deadline, output)
    }
}

fn run_inner<const TRACE: bool>(
    search: &mut Search,
    pos: &mut Position,
    history: &History,
    evaluator: &mut impl Evaluator,
    control: batch::Control<'_>,
    deadline: Option<&OnceLock<Option<Instant>>>,
    output: (Duration, &mut impl FnMut(&SearchResult), Move),
) -> Result<(bool, bool)> {
    let (interval, progress, fallback) = output;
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
    let capacity = capacity.min(config.batch_size);
    let batch_demand = config.threads.saturating_mul(capacity);
    let tree = search.shared_tree.as_ref().expect("prepared shared tree");
    let stop_requested = || expired(control.stop, control.start, hard_limit, deadline);
    let prepared_before = tree.prepared_bytes();
    let prepare_start = Instant::now();
    tree.prepare_search(&stop_requested);
    search.parallel_stats.arena_preallocation = prepare_start.elapsed();
    search.parallel_stats.arena_preallocated_bytes = tree.prepared_bytes() - prepared_before;
    if stop_requested() {
        let reached_time = hard_limit.is_some_and(|time| search_elapsed(control.start) >= time);
        return Ok((false, reached_time));
    }
    let mut workspace = match search.parallel_workspace.take() {
        Some(workspace) if workspace.format == format && workspace.capacity == capacity => {
            workspace
        }
        _ => Workspace::new(&config, pos, history, format, capacity)?,
    };
    if config.leaf_mate_plies != 5 {
        workspace.refutations = None;
    } else if workspace.refutations.is_none() {
        workspace.refutations = mate::refutation_cache(config.leaf_mate_plies)?;
    }
    for (worker, _) in &mut workspace.workers {
        worker.prepare_search(pos, history, &config, workspace.refutations.as_ref())?;
    }
    let tree = search.shared_tree.take().expect("prepared shared tree");
    let run = Run {
        tree,
        coordinator: thread::current(),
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
        turn_start: control.turn_start,
        visits,
        remaining: AtomicU64::new(visits),
        completed: AtomicU64::new(0),
        evaluations: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        memory_full: AtomicBool::new(false),
        leaf_progress: (config.threads > 1 && config.discard_pending_leaf_collisions)
            .then(LeafProgress::default),
        pending_leaves: search.track_pending_leaves.then(PendingLeaves::default),
    };
    let batch_slots = config.worker_batches * config.threads;
    let (direct, submit, coordinator) = if config.worker_batches == 1 {
        (Some(DirectSlots::new(inference.slots)), None, None)
    } else {
        let (submit, requests) = sync_channel(batch_slots);
        (
            None,
            Some(submit),
            Some(Coordinator {
                slots: inference.slots,
                cache: run.cache,
                requests,
                responses: Vec::with_capacity(batch_slots),
                inflight: (0..slots).map(|_| None).collect(),
                thread: run.coordinator.clone(),
                queue_delay: Duration::ZERO,
                completion_delay: Duration::ZERO,
                batches: 0,
            }),
        )
    };
    let finished = AtomicUsize::new(0);
    let mut reached_time = false;
    let (result, worker_panicked) = thread::scope(|scope| {
        let mut coordinator = coordinator;
        let _cancel = CancelOnDrop(&run);
        let mut workers_handles = Vec::with_capacity(config.threads);
        let mut result = Ok(());
        for (id, (worker, spare)) in workspace.workers.iter_mut().enumerate() {
            let (senders, responses): (Vec<_>, Vec<_>) = if direct.is_none() {
                (0..config.worker_batches).map(|_| sync_channel(1)).unzip()
            } else {
                (Vec::new(), Vec::new())
            };
            let submit = submit.clone();
            let direct = direct.as_ref();
            let finished = &finished;
            let run = &run;
            let handle = thread::Builder::new()
                .name(format!("dl-search-{id}"))
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let transport = match direct {
                            Some(slots) => Transport::Direct(slots),
                            None => Transport::Coordinated {
                                id,
                                request: submit.as_ref().expect("inference coordinator"),
                                responses: &responses,
                            },
                        };
                        worker.run(run, transport, spare.as_mut())
                    }));
                    drop(submit);
                    if direct.is_some() {
                        finished.fetch_add(1, Release);
                    }
                    run.coordinator.unpark();
                    match result {
                        Ok(result) => result,
                        Err(panic) => {
                            run.cancel();
                            resume_unwind(panic);
                        }
                    }
                });
            match handle {
                Ok(handle) => {
                    if let Some(coordinator) = &mut coordinator {
                        coordinator.responses.extend(senders);
                    }
                    workers_handles.push(handle);
                }
                Err(error) => {
                    run.cancel();
                    result = Err(error).context("cannot start search worker");
                    break;
                }
            }
        }
        drop(submit);
        let mut last_clock = Instant::now();
        let mut last_progress = control.start;
        'search: loop {
            if !run.cancelled.load(Relaxed) && run.expired() {
                reached_time = hard_limit.is_some_and(|time| search_elapsed(control.start) >= time);
                run.cancel();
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
                        reached_time = budget
                            .limits
                            .time
                            .is_some_and(|time| search_elapsed(control.start) >= time);
                        run.cancel();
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
            if let Some(coordinator) = &mut coordinator {
                coordinator.receive::<TRACE>(run.turn_start);
                while let Some(slot) = coordinator.inflight.iter().position(Option::is_none) {
                    match coordinator.requests.try_recv() {
                        Ok(request) => {
                            if run.expired() {
                                let _ = coordinator.responses[request.id]
                                    .send(Ok((request.packet, false)));
                            } else {
                                coordinator.dispatch::<TRACE>(slot, request, run.turn_start);
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => break 'search,
                    }
                }
            } else if finished.load(Acquire) == workers_handles.len() {
                break;
            }
            if run.tree.refill_needed() && !run.stop_collecting() {
                run.tree.refill(batch_demand, &|| run.expired());
                for worker in &workers_handles {
                    worker.thread().unpark();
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
        if let Some(coordinator) = &coordinator {
            search.parallel_stats.queue_delay = coordinator.queue_delay;
            search.parallel_stats.completion_delay = coordinator.completion_delay;
            search.parallel_stats.batches = coordinator.batches;
        }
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
            #[cfg(feature = "inference-diagnostics")]
            {
                search.parallel_stats.batch_timings += stats.batch_timings;
            }
            search.parallel_stats.queue_delay += stats.queue_delay;
            search.parallel_stats.completion_delay += stats.completion_delay;
            search.parallel_stats.batches += stats.batches;
            search.parallel_stats.collisions += stats.collisions;
            search.parallel_stats.lock_waits += stats.lock_waits;
            search.parallel_stats.lock_wait += stats.lock_wait;
            search.parallel_stats.arena_waits += stats.arena_waits;
            search.parallel_stats.arena_wait += stats.arena_wait;
        }
        (result, worker_panicked)
    });
    if worker_panicked {
        return result.map(|()| (false, false));
    }
    run.tree.assert_no_reservations();
    if let Some(pending) = &run.pending_leaves {
        debug_assert_eq!(pending.current.load(Relaxed), 0);
        search.parallel_stats.max_pending_leaves = pending.peak.load(Relaxed);
    }
    search.shared_tree = Some(run.tree);
    search.evaluations = run.evaluations.load(Relaxed);
    result?;
    search.parallel_workspace = Some(workspace);
    let reached_budget = run.completed.load(Relaxed) == visits || reached_time;
    Ok((run.memory_full.load(Relaxed), reached_budget))
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::AtomicUsize;

    use rshogi_dl::cache::CachedEvaluator;
    use rshogi_dl::{EncodedBatch, InputFormat};

    use super::*;

    #[derive(Clone, Default)]
    pub(super) struct Dummy {
        pub preferred: Option<usize>,
        distinct_logits: bool,
        calls: Arc<AtomicUsize>,
        max_batch: Arc<AtomicUsize>,
        stop: Option<Arc<AtomicBool>>,
        ponder_deadline: Option<Arc<OnceLock<Option<Instant>>>>,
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
            batch: EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            self.max_batch.fetch_max(batch.len(), Relaxed);
            let call = self.calls.fetch_add(1, Relaxed);
            assert!(!self.disconnect || call < 1, "inference worker disconnected");
            if call == 1
                && let Some(deadline) = &self.ponder_deadline
            {
                deadline.set(Some(Instant::now())).expect("ponder deadline");
            }
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            if call == 2
                && let Some(stop) = &self.stop
            {
                stop.store(true, Relaxed);
            }
            values.fill(0.625);
            if self.distinct_logits {
                for row in logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0 {
                    for (label, logit) in row.iter_mut().enumerate() {
                        *logit = label as f32 / 512.0;
                    }
                }
            } else {
                logits.fill(0.0);
            }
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
        slots_n(2, dummy)
    }

    fn slots_n(count: usize, dummy: Dummy) -> Result<InferenceSlots> {
        InferenceSlots::new(count, move || Ok(dummy.clone()))
    }

    fn fixed(visits: u64) -> Limits {
        Limits { visits, time: None }
    }

    #[test]
    fn progress_unwind_drains_a_submitted_batch() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                ..config()
            })?;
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
            assert_eq!(
                search.run(&mut pos, &mut history, &mut evaluator, fixed(1), &stop)?.visits,
                1
            );
        }
        Ok(())
    }

    #[test]
    fn strict_visit_limit_and_reservations_for_two_to_eight_workers() -> Result<()> {
        for (threads, slot_count, worker_batches) in
            [(2, 2, 2), (3, 2, 2), (4, 2, 2), (8, 8, 1), (8, 8, 2)]
        {
            for outgoing_visit_stats in [false, true] {
                let (mut pos, mut history) = startpos()?;
                let mut search = Search::new(Config {
                    threads,
                    worker_batches,
                    outgoing_visit_stats,
                    ..config()
                })?;
                let mut evaluator = slots_n(slot_count, Dummy::default())?;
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
                        visits - u64::from(!outgoing_visit_stats)
                    );
                    assert!(history.matches(&pos));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn single_batch_limits_pending_leaves_for_two_to_eight_workers() -> Result<()> {
        for threads in [2, 3, 4, 8] {
            let (mut pos, mut history) = startpos()?;
            let config = Config {
                threads,
                worker_batches: 1,
                ..config()
            };
            let limit = (threads * config.batch_size) as u64;
            let mut search = Search::new(config)?;
            search.set_track_pending_leaves(true);
            let mut evaluator = slots_n(
                if threads == 8 { 8 } else { 2 },
                Dummy {
                    delay: Duration::from_millis(1),
                    ..Dummy::default()
                },
            )?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(129),
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 129);
            let peak = search.parallel_stats().max_pending_leaves;
            assert!((2..=limit).contains(&peak), "threads={threads}, peak={peak}, limit={limit}");
            let workspace = search.parallel_workspace.as_ref().unwrap();
            assert!(workspace.workers.iter().all(|(_, spare)| spare.is_none()));
        }
        Ok(())
    }

    #[test]
    fn search_visits_the_root_when_startup_preparation_hits_its_chunk_limit() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            tree_memory_mb: 16,
            ..config()
        })?;
        let mut tree = Tree::new(search.node_limit, search.edge_limit)?;
        let (free_nodes, free_edges) = tree.free_space();
        tree.start_space = (free_nodes + 20_000, free_edges + 20_000);
        tree.record_growth();
        search.shared_tree = Some(tree);

        let mut evaluator = slots(Dummy::default())?;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            fixed(8),
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, 8);
        assert!(!result.memory_full);
        // 根の区画に加え、開始時に節点と辺を最大4区画ずつ確保する。
        assert_eq!(search.shared_tree.as_ref().unwrap().allocated_chunks(), (5, 4));
        Ok(())
    }

    #[test]
    fn coordinator_refills_both_arenas_when_search_outgrows_its_forecast() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                threads: 4,
                tree_memory_mb: 16,
                ..config()
            })?;
            let mut evaluator = slots(Dummy::default())?;
            let stop = AtomicBool::new(false);
            let warm = search.run(&mut pos, &mut history, &mut evaluator, fixed(8), &stop)?;
            assert_eq!(warm.visits, 8);
            assert!(search.parallel_stats().arena_preallocated_bytes > 0);
            let tree = search.shared_tree.as_ref().unwrap();
            let before = tree.prepared_bytes();
            let (node_chunks, edge_chunks) = tree.allocated_chunks();

            let result = search.run(&mut pos, &mut history, &mut evaluator, fixed(5_000), &stop)?;
            assert_eq!(result.visits, 5_000);
            assert!(!result.memory_full);
            // デバッグビルドではワーカーが区画を初期化すると、その場で失敗する。
            let tree = search.shared_tree.as_ref().unwrap();
            let (nodes, edges) = tree.allocated_chunks();
            assert!(nodes > node_chunks && edges > edge_chunks);
            assert_eq!(search.parallel_stats().arena_preallocated_bytes, 0);
            assert!(tree.prepared_bytes() > before);
            tree.assert_no_reservations();
            assert!(history.matches(&pos));
        }
        Ok(())
    }

    #[test]
    fn memory_full_and_disconnect_allow_following_search() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                ..config()
            })?;
            let stop = AtomicBool::new(false);
            let mut evaluator = slots(Dummy {
                disconnect: true,
                ..Dummy::default()
            })?;
            let error = search
                .run(&mut pos, &mut history, &mut evaluator, fixed(128), &stop)
                .unwrap_err();
            assert!(
                error.to_string().contains("disconnected")
                    || error.to_string().contains("worker is closed"),
                "{error:#}"
            );
            assert!(evaluator.is_disconnected());
            assert!(history.matches(&pos));
            let mut evaluator = slots(Dummy::default())?;
            let result =
                search.run(&mut pos, &mut history, &mut evaluator, fixed(10_000), &stop)?;
            assert!(result.memory_full);
            assert!(result.visits < 10_000);
            assert_eq!(
                search.run(&mut pos, &mut history, &mut evaluator, fixed(17), &stop)?.visits,
                17
            );
        }
        Ok(())
    }

    #[test]
    fn stop_drains_pending_batches_and_promotes_the_selected_subtree() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                move_path_subtree_reuse: true,
                ..config()
            })?;
            let stop = Arc::new(AtomicBool::new(false));
            let mut evaluator = slots(Dummy {
                stop: Some(stop.clone()),
                ..Dummy::default()
            })?;
            let timing = Arc::new(TurnStart::default());
            search.trace_next_turn_start(timing.clone());
            search.continue_ponder_at_root(42);
            let stopped = search.run(&mut pos, &mut history, &mut evaluator, fixed(1000), &stop)?;
            let inference = timing.inference().times();
            assert!(stop.load(Relaxed));
            assert!(timing.first_leaf().unwrap() <= inference.submitted.unwrap());
            assert!(inference.submitted.unwrap() <= inference.completed.unwrap());
            assert!(inference.last_completed.unwrap() <= timing.last_apply().unwrap());
            assert!((2..1000).contains(&stopped.visits));
            let old_child = search.child_after(0, stopped.best_move).unwrap();
            let inherited = search.view().node(old_child).visits;
            assert!(inherited > 0);
            pos.do_move(stopped.best_move, pos.gives_check(stopped.best_move));
            history.push(&pos);
            stop.store(false, Relaxed);
            search.reuse_for_next_run(42);
            let reused = search.run(&mut pos, &mut history, &mut evaluator, fixed(19), &stop)?;
            assert_eq!(search.inherited_visits, inherited);
            assert_eq!(reused.visits, 19);
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!(tree.root(), old_child);
            assert_eq!(search.view().root_node().visits, inherited + 19);
            assert_eq!(search.root_move_stats().map(|s| s.new_visits).sum::<u64>(), 19);
        }
        Ok(())
    }

    #[test]
    fn workers_share_one_refutation_cache_for_five_ply_leaf_mates() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            leaf_mate_plies: 5,
            ..config()
        })?;
        let mut evaluator = slots(Dummy::default())?;
        let stop = AtomicBool::new(false);
        search.run(&mut pos, &mut history, &mut evaluator, fixed(64), &stop)?;
        let workspace = search.parallel_workspace.as_ref().expect("parallel workspace");
        let shared = workspace.refutations.as_ref().expect("shared refutation cache");
        assert!(workspace.workers.len() > 1);
        for (worker, _) in &workspace.workers {
            assert!(worker.refutations().expect("worker refutations").is_same(shared));
        }
        Ok(())
    }

    #[test]
    fn single_batch_drains_when_ponderhit_sets_deadline_during_inference() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            threads: 4,
            worker_batches: 1,
            ..config()
        })?;
        let deadline = Arc::new(OnceLock::new());
        let mut evaluator = slots(Dummy {
            ponder_deadline: Some(deadline.clone()),
            ..Dummy::default()
        })?;
        let stop = AtomicBool::new(false);
        search.set_ponder_deadline(deadline.clone());
        let result = search.run(&mut pos, &mut history, &mut evaluator, fixed(1000), &stop)?;
        assert!(deadline.get().is_some());
        assert!((2..1000).contains(&result.visits));
        search.shared_tree.as_ref().unwrap().assert_no_reservations();
        assert_eq!(
            search.run(&mut pos, &mut history, &mut evaluator, fixed(32), &stop)?.visits,
            32
        );
        Ok(())
    }

    #[test]
    fn expired_ponderhit_keeps_the_promoted_shared_root() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                ..config()
            })?;
            let mut evaluator = slots(Dummy::default())?;
            let stop = AtomicBool::new(false);
            search.reuse_for_next_run(1);
            let own = search.run(&mut pos, &mut history, &mut evaluator, fixed(64), &stop)?;
            pos.do_move(own.best_move, pos.gives_check(own.best_move));
            history.push(&pos);
            search.reuse_for_next_run(1);
            let ponder = search.run(&mut pos, &mut history, &mut evaluator, fixed(32), &stop)?;
            let root = search.view().root();
            assert_ne!(root, 0);
            let inherited = search.view().root_node().visits;
            assert!(inherited > ponder.visits);

            search.continue_ponder_at_root(1);
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 100,
                    time: Some(Duration::ZERO),
                },
                &stop,
            )?;
            assert_eq!(search.view().root(), root);
            assert_eq!(search.inherited_visits, inherited);
            assert_eq!((result.visits, result.evaluations), (0, 0));
            assert_eq!(result.best_move, ponder.best_move);
            assert_eq!(result.pv, ponder.pv);

            search.reuse_for_next_run(1);
            let expired = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 100,
                    time: Some(Duration::ZERO),
                },
                &stop,
            )?;
            assert_eq!((expired.visits, expired.evaluations, expired.hashfull), (0, 0, 0));
            assert!(search.reuse_diagnostics().contains("discard_time=1"));
        }
        Ok(())
    }

    #[test]
    fn full_shared_arena_reclaims_after_the_played_move() -> Result<()> {
        for move_path_subtree_reuse in [false, true] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                move_path_subtree_reuse,
                ..config()
            })?;
            let mut evaluator = slots(Dummy::default())?;
            let stop = AtomicBool::new(false);
            search.reuse_for_next_run(1);
            let full = search.run(&mut pos, &mut history, &mut evaluator, fixed(20_000), &stop)?;
            assert!(full.memory_full);
            let (mv, _) = search.root_move_visits().min_by_key(|&(_, visits)| visits).unwrap();
            let child = search.child_after(0, mv).unwrap();
            let inherited = search.view().node(child).visits;
            assert!(inherited > 0);
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
            search.compact_shared_tree_after_move_until(&history, 1, || false);
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!(tree.root(), 0);
            assert_eq!(tree.snapshot_node(0).visits, inherited);
            search.reuse_for_next_run(1);
            let next = search.run(&mut pos, &mut history, &mut evaluator, fixed(17), &stop)?;
            assert!(!next.memory_full);
            assert_eq!(next.visits, 17);
            assert_eq!(search.inherited_visits, inherited);
        }
        Ok(())
    }

    fn search_with_compaction_pressure() -> Result<(Search, InferenceSlots, Position, History)> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            move_path_subtree_reuse: true,
            ..config()
        })?;
        (search.node_limit, search.edge_limit) = (512, 11_000);
        search.shared_tree = Some(Tree::new(search.node_limit, search.edge_limit)?);
        let mut evaluator = slots(Dummy::default())?;
        search.reuse_for_next_run(1);
        let result = search.run(
            &mut pos,
            &mut history,
            &mut evaluator,
            fixed(230),
            &AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, 230);
        assert!(!result.memory_full);
        Ok((search, evaluator, pos, history))
    }

    #[test]
    fn missed_short_ponder_still_triggers_compaction_at_the_next_go() -> Result<()> {
        let (mut search, mut evaluator, mut pos, mut history) = search_with_compaction_pressure()?;
        let stop = AtomicBool::new(false);
        // 少数訪問の go と短い確率 ponder は相手番の根で実行する。
        search.reuse_for_next_run(1);
        search.run(&mut pos, &mut history, &mut evaluator, fixed(1), &stop)?;
        search.set_ponder_deadline(Arc::new(OnceLock::new()));
        search.reuse_for_next_run(1);
        let ponder = search.run(&mut pos, &mut history, &mut evaluator, fixed(4), &stop)?;
        let mv = search
            .root_move_visits()
            .filter(|&(mv, visits)| mv != ponder.best_move && visits > 0)
            .min_by_key(|&(_, visits)| visits)
            .unwrap()
            .0;
        pos.do_move(mv, pos.gives_check(mv));
        history.push(&pos);
        search.reuse_for_next_run(1);
        let result = search.run(&mut pos, &mut history, &mut evaluator, fixed(230), &stop)?;
        assert!(search.inherited_visits > 0);
        assert!(search.reuse_diagnostics().contains("start_compactions=1"));
        assert_eq!(result.visits, 230);
        assert!(!result.memory_full);
        Ok(())
    }

    #[test]
    fn start_compaction_interruption_counts_the_reason_and_only_discards_on_generation_change()
    -> Result<()> {
        for invalidate in [false, true] {
            let (mut search, mut evaluator, mut pos, mut history) =
                search_with_compaction_pressure()?;
            let mv = search.root_move_visits().max_by_key(|&(_, visits)| visits).unwrap().0;
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
            search.reuse_for_next_run(1);
            let before = search.shared_tree.as_ref().unwrap().allocated_chunks();
            assert!(before.1 > 1);
            let stop = AtomicBool::new(false);
            let polls = std::cell::Cell::new(0);
            let result = search.run_with_progress_until(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(1),
                &stop,
                (
                    Duration::ZERO,
                    |_| {},
                    || {
                        polls.set(polls.get() + 1);
                        if polls.get() < 3 {
                            return false;
                        }
                        stop.store(true, Relaxed);
                        invalidate
                    },
                ),
            )?;
            assert_eq!(polls.get(), 3);
            assert_eq!(result.visits, 0);
            let diagnostics = search.reuse_diagnostics();
            assert!(diagnostics.contains("start_compactions=0"), "{diagnostics}");
            let reason = if invalidate {
                "discard_generation=1"
            } else {
                "discard_stop=1"
            };
            assert!(diagnostics.contains(reason), "{diagnostics}");
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!((tree.node_count(), tree.edge_count()), (1, 0));
            assert_eq!(tree.allocated_chunks(), if invalidate { (1, 0) } else { before });
        }
        Ok(())
    }

    fn play(pos: &mut Position, history: &mut History, mv: Move) {
        pos.do_move(mv, pos.gives_check(mv));
        history.push(pos);
    }

    fn shared_tree_pruning_fixture(
        reply_outcome: Option<Outcome>,
    ) -> Result<(Search, Position, History, [Move; 3])> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            move_path_subtree_reuse: true,
            batch_size: 2,
            ..config()
        })?;
        search.node_limit = 64;
        search.edge_limit = 540;
        for _ in 0..16 {
            search.push_node();
        }
        search.previous_root = Some((1, history.clone()));
        let mut line = [Move::NONE; 3];
        let mut alternate = Move::NONE;
        for (slot, usi) in line.iter_mut().zip(["7g7f", "3c3d", "2g2f"]) {
            *slot = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            if usi == "2g2f" {
                alternate = pos.to_move(Move::from_usi("6g6f").unwrap()).unwrap();
            }
            play(&mut pos, &mut history, *slot);
        }
        let (played, reply, target) = (line[0], line[1], line[2]);
        let continuation = pos.to_move(Move::from_usi("8c8d").unwrap()).unwrap();
        let edge = |mv, prior, visits, child| Edge {
            mv,
            prior,
            visits,
            value_sum: visits as f64 * 0.75,
            child: Some(child),
        };
        let positions = [
            vec![edge(played, 1.0, 84, 1)],
            vec![edge(reply, 1.0, 83, 2)],
            vec![
                Edge {
                    value_sum: 0.0,
                    ..edge(alternate, 0.5, 40, 3)
                },
                edge(target, 0.5, 42, 4),
            ],
            (6..16)
                .map(|child| edge(Move::NONE, 0.0, 1, child))
                .chain((0..502).map(|_| Edge {
                    child: None,
                    ..edge(Move::NONE, 0.0, 0, 0)
                }))
                .collect(),
            vec![edge(continuation, 1.0, 41, 5)],
        ];
        for (node, edges) in search.nodes.iter_mut().zip(positions) {
            node.expanded = true;
            node.visits = 1 + edges.iter().map(|edge| edge.visits).sum::<u64>();
            node.value_sum = edges.iter().map(|edge| edge.value_sum).sum();
            node.first_edge = search.edges.len();
            node.edge_count = edges.len();
            node.touched_end = edges.iter().take_while(|edge| edge.child.is_some()).count() as u16;
            search.edges.extend(edges);
        }
        search.nodes[2].outcome = reply_outcome;
        match reply_outcome {
            Some(Outcome::Win) => search.nodes[4].outcome = Some(Outcome::Loss),
            Some(Outcome::Draw) => search.proofs.as_mut().unwrap()[4].upper = 0,
            _ => {}
        }
        search.shared_tree = Some(Tree::from_search(&search)?);
        let (pos, history) = startpos()?;
        Ok((search, pos, history, line))
    }

    #[test]
    fn shared_tree_trims_deep_branches_and_keeps_visits_between_moves() -> Result<()> {
        for trim in [false, true] {
            let (mut search, mut pos, mut history, [played, reply, target]) =
                shared_tree_pruning_fixture(None)?;
            let old_root = search.child_after(search.view().root(), played).unwrap();
            let old_reply = search.child_after(old_root, reply).unwrap();
            let node_stats = |node: crate::Node| (node.visits, node.value_sum.to_bits());
            let root_and_child_stats = |search: &Search, root| {
                let view = search.view();
                let children = view
                    .edge_ids(root)
                    .map(|id| {
                        let edge = view.edge(id);
                        (edge.mv, edge.child.map(|child| node_stats(view.node(child))))
                    })
                    .collect::<Vec<_>>();
                (node_stats(view.node(root)), children)
            };
            let target_edge = |search: &Search, root| {
                let view = search.view();
                view.edge_ids(root)
                    .map(|id| view.edge(id))
                    .find(|edge| edge.mv == target)
                    .unwrap()
            };
            let stats_before = root_and_child_stats(&search, old_root);
            let before = target_edge(&search, old_reply);
            assert!(before.child.is_some() && before.visits > 0);
            play(&mut pos, &mut history, played);
            if trim {
                search.config.reuse_subtree_max_nodes = 1;
                assert_eq!(
                    search.retain_shared_root(old_root, true, &|| Ok(())),
                    Err(crate::reuse::Discard::CopyLimit)
                );
                search.config.reuse_subtree_max_nodes = 0;
                search.compact_shared_tree_after_move_until(&history, 1, || false);
            } else {
                let tree = search.shared_tree.as_mut().unwrap();
                tree.compact((1..16).collect(), search.edge_limit, false, &|| Ok(())).unwrap();
                search.previous_root = Some((1, history.clone()));
            }
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!(tree.exceeds_reuse_budget(), !trim);
            assert_eq!(root_and_child_stats(&search, tree.root()), stats_before);
            let reply_node = search.child_after(tree.root(), reply).unwrap();
            let after = target_edge(&search, reply_node);
            assert_eq!(after.child.is_none(), trim);
            assert_eq!(after.visits, before.visits);
            assert_eq!(after.value_sum.to_bits(), before.value_sum.to_bits());

            play(&mut pos, &mut history, reply);
            search.reuse_for_next_run(1);
            let mut evaluator = slots(Dummy::default())?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(4),
                &AtomicBool::new(false),
            )?;
            assert_eq!(search.inherited_visits, 83);
            assert_eq!(
                result.memory_full,
                !trim,
                "trim={trim} visits={} free_space={:?}",
                result.visits,
                search.shared_tree.as_ref().unwrap().free_space()
            );
            if trim {
                assert_eq!(result.visits, 4);
                let after = target_edge(&search, search.view().root());
                assert!(after.visits > before.visits);
                assert!(search.view().node(after.child.unwrap()).expanded);
            } else {
                assert!(result.visits < 4);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_tree_pruning_keeps_the_moves_that_preserve_win_or_draw() -> Result<()> {
        for outcome in [Outcome::Win, Outcome::Draw] {
            let (mut search, mut pos, mut history, [played, reply, target]) =
                shared_tree_pruning_fixture(Some(outcome))?;
            play(&mut pos, &mut history, played);
            search.compact_shared_tree_after_move_until(&history, 1, || false);
            assert!(!search.shared_tree.as_ref().unwrap().exceeds_reuse_budget());
            let opponent_reply = search.child_after(0, reply).unwrap();
            assert!(search.child_after(opponent_reply, target).is_some());
            play(&mut pos, &mut history, reply);
            search.reuse_for_next_run(1);
            let mut evaluator = slots(Dummy::default())?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(8),
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 0);
            assert_eq!(result.best_move, target);
        }
        Ok(())
    }

    #[test]
    fn shared_tree_does_not_prune_if_a_marked_edge_requires_more_than_half_the_arena() -> Result<()>
    {
        let (mut search, mut pos, mut history, [played, reply, target]) =
            shared_tree_pruning_fixture(None)?;
        let tree = search.shared_tree.as_mut().unwrap();
        let marked = tree.snapshot_node(2).first_edge;
        tree.edge(marked).set_outcome(Some(Outcome::Win));
        play(&mut pos, &mut history, played);
        search.compact_shared_tree_after_move_until(&history, 1, || false);
        let tree = search.shared_tree.as_ref().unwrap();
        assert_eq!(tree.root(), 0);
        assert_eq!(tree.node_count(), 15);
        assert!(tree.exceeds_reuse_budget());
        let reply_node = search.child_after(0, reply).unwrap();
        assert!(search.child_after(reply_node, target).is_some());
        let marked = tree.edge(tree.snapshot_node(reply_node).first_edge);
        assert_eq!(marked.outcome(), Some(Outcome::Win));
        assert_eq!(tree.snapshot_node(marked.child().unwrap()).edge_count, 512);
        Ok(())
    }

    #[test]
    fn post_move_compaction_interrupt_keeps_or_releases_the_tree_before_the_next_search()
    -> Result<()> {
        let (mut search, mut pos, mut history, [played, _, _]) = shared_tree_pruning_fixture(None)?;
        play(&mut pos, &mut history, played);
        let checks = std::cell::Cell::new(0);
        search.compact_shared_tree_after_move_until(&history, 1, || {
            checks.set(checks.get() + 1);
            false
        });

        let mut kept = 0;
        let mut released = 0;
        for interrupt_at in 1..=checks.get() {
            let (mut search, mut pos, mut history, [played, reply, _]) =
                shared_tree_pruning_fixture(None)?;
            let before = search.shared_tree.as_ref().unwrap().allocated_chunks();
            play(&mut pos, &mut history, played);
            let polls = std::cell::Cell::new(0);
            search.compact_shared_tree_after_move_until(&history, 1, || {
                polls.set(polls.get() + 1);
                polls.get() == interrupt_at
            });
            let tree = search.shared_tree.as_ref().unwrap();
            let inherited = if tree.allocated_chunks() == before {
                assert_eq!(tree.node_count(), 16);
                assert_eq!(search.child_after(tree.root(), played), Some(1));
                kept += 1;
                83
            } else {
                assert_eq!(tree.allocated_chunks(), (1, 0));
                assert_eq!((tree.node_count(), tree.edge_count()), (1, 0));
                released += 1;
                0
            };
            play(&mut pos, &mut history, reply);
            search.reuse_for_next_run(1);
            let mut evaluator = slots(Dummy::default())?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(4),
                &AtomicBool::new(false),
            )?;
            assert_eq!(search.inherited_visits, inherited, "poll {interrupt_at}");
            if inherited == 0 {
                assert_eq!(result.visits, 4, "poll {interrupt_at}");
                assert!(!result.memory_full, "poll {interrupt_at}");
            }
        }
        assert!(kept > 1 && released > 1, "kept {kept}, released {released}");
        Ok(())
    }

    #[test]
    fn small_shared_tree_reclaims_space_after_each_played_move() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            move_path_subtree_reuse: true,
            ..config()
        })?;
        let mut evaluator = slots(Dummy::default())?;
        let stop = AtomicBool::new(false);
        let mut expected_root = 0;
        let mut inherited = 0;
        let (mut total_nodes, mut total_edges) = (1, 0);
        for (ply, visits) in [300, 460, 460, 460, 460].into_iter().enumerate() {
            search.reuse_for_next_run(1);
            let result =
                search.run(&mut pos, &mut history, &mut evaluator, fixed(visits), &stop)?;
            assert_eq!(search.inherited_visits, inherited, "ply {ply}");
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!(
                tree.root(),
                if tree.start_compaction.is_some() {
                    0
                } else {
                    expected_root
                },
                "ply {ply}"
            );
            let (nodes, edges) = tree.free_space();
            total_nodes += tree.start_space.0 - nodes;
            total_edges += tree.start_space.1 - edges;
            assert_eq!(result.visits, visits, "ply {ply}");
            assert!(!result.memory_full, "ply {ply}");

            let (mv, reply) = search
                .root_move_visits()
                .filter_map(|(mv, _)| {
                    let child = search.child_after(search.view().root(), mv)?;
                    let view = search.view();
                    let reply = view
                        .edge_ids(child)
                        .map(|id| view.edge(id))
                        .filter_map(|edge| Some((edge.mv, view.node(edge.child?).visits)))
                        .min_by_key(|&(_, visits)| visits)?;
                    Some((mv, reply.0, reply.1))
                })
                .filter(|&(_, _, reply_visits)| reply_visits > 0)
                .min_by_key(|&(_, _, reply_visits)| reply_visits)
                .map(|(mv, reply, _)| (mv, reply))
                .expect("着手と応手の枝がある");
            let edges = search.shared_tree.as_ref().unwrap().edge_count();
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
            search.compact_shared_tree_after_move_until(&history, 1, || false);
            let tree = search.shared_tree.as_ref().unwrap();
            assert_eq!(tree.root(), 0);
            assert!(tree.edge_count() < edges);
            expected_root = search.child_after(0, reply).unwrap();
            inherited = search.view().node(expected_root).visits;
            pos.do_move(reply, pos.gives_check(reply));
            history.push(&pos);
        }
        assert!(
            total_nodes > search.node_limit || total_edges > search.edge_limit,
            "cumulative allocation: {total_nodes} nodes, {total_edges} edges"
        );
        Ok(())
    }

    fn one_worker_pair(config: Config) -> Result<(Search, Search)> {
        let mut shared = Search::new(Config {
            threads: 2,
            ..config.clone()
        })?;
        shared.config.threads = 1;
        Ok((Search::new(config)?, shared))
    }

    fn compare_fixed(
        config: Config,
        pos: &mut Position,
        history: &mut History,
        preferred: Option<Move>,
        visits: u64,
    ) -> Result<(Search, SearchResult)> {
        let (mut serial, mut shared) = one_worker_pair(config)?;
        let stop = AtomicBool::new(false);
        let dummy = Dummy {
            preferred: preferred.map(|mv| make_move_label(mv, pos.side_to_move())),
            ..Dummy::default()
        };
        let a = serial.run(pos, history, &mut slots(dummy.clone())?, fixed(visits), &stop)?;
        let b = shared.run(pos, history, &mut slots(dummy)?, fixed(visits), &stop)?;
        assert_same_tree_and_result(&serial, &shared, &a, &b);
        Ok((shared, b))
    }

    fn assert_same_tree_and_result(
        serial: &Search,
        shared: &Search,
        a: &SearchResult,
        b: &SearchResult,
    ) {
        assert_eq!(a.outcome, b.outcome);
        assert_eq!(a.best_move, b.best_move);
        assert_eq!(a.value.to_bits(), b.value.to_bits());
        assert_eq!(a.best_move_value.map(f32::to_bits), b.best_move_value.map(f32::to_bits));
        assert_eq!(a.visits, b.visits);
        assert_eq!(a.evaluations, b.evaluations);
        assert_eq!(a.pv, b.pv);
        assert_eq!(
            serial.root_move_visits().collect::<Vec<_>>(),
            shared.root_move_visits().collect::<Vec<_>>()
        );

        let mut pairs = vec![(0, 0)];
        while let Some((a, b)) = pairs.pop() {
            let left = serial.view();
            let right = shared.view();
            let na = left.node(a);
            let nb = right.node(b);
            assert_eq!(na.outcome, nb.outcome);
            assert_eq!(na.visits, nb.visits);
            assert_eq!(na.value_sum.to_bits(), nb.value_sum.to_bits());
            let bounds = |p: Proof| (p.lower, p.upper, p.distance);
            assert_eq!(left.proof(a).map(bounds), right.proof(b).map(bounds));
            assert_eq!(left.mate_move(a), right.mate_move(b));
            assert_eq!(na.edge_count, nb.edge_count);
            for (ea, eb) in left
                .edge_ids(a)
                .map(|i| left.edge(i))
                .zip(right.edge_ids(b).map(|i| right.edge(i)))
            {
                assert_eq!(ea.mv, eb.mv);
                assert_eq!(ea.prior.to_bits(), eb.prior.to_bits());
                assert_eq!(ea.visits, eb.visits);
                assert_eq!(ea.value_sum.to_bits(), eb.value_sum.to_bits());
                match (ea.child, eb.child) {
                    (Some(a), Some(b)) => pairs.push((a, b)),
                    (None, None) => (),
                    _ => panic!("child mismatch for {}", ea.mv.to_usi()),
                }
            }
        }
    }

    #[test]
    fn one_worker_single_batch_matches_synchronous_serial_search() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        for discard_pending_leaf_collisions in [false, true] {
            let (mut serial, mut shared) = one_worker_pair(Config {
                threads: 1,
                worker_batches: 1,
                tree_memory_mb: 4,
                discard_pending_leaf_collisions,
                ..config()
            })?;
            let backend = Dummy {
                distinct_logits: true,
                ..Dummy::default()
            };
            let mut a = CachedEvaluator::with_batch_capacity(backend.clone(), 8, 8)?;
            let mut b = CachedEvaluator::new(slots(backend.clone())?, 8)?;
            let stop = AtomicBool::new(false);
            for visits in [192, 600] {
                let left = serial.run(&mut pos, &mut history, &mut a, fixed(visits), &stop)?;
                let right = shared.run(&mut pos, &mut history, &mut b, fixed(visits), &stop)?;
                assert_eq!(left.visits, visits);
                assert_same_tree_and_result(&serial, &shared, &left, &right);
            }
            assert!(backend.max_batch.load(Relaxed) > 1);
        }
        Ok(())
    }

    #[test]
    fn one_worker_matches_serial_with_overlapping_batches_and_deferred_cache_hits() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let (mut serial, mut shared) = one_worker_pair(Config {
            threads: 1,
            tree_memory_mb: 4,
            batch_tree_percent: 0,
            discard_pending_leaf_collisions: false,
            immediate_cache_hits: false,
            ..config()
        })?;
        let serial_backend = Dummy::default();
        let shared_backend = Dummy::default();
        let mut a = CachedEvaluator::new(slots(serial_backend.clone())?, 64)?;
        let mut b = CachedEvaluator::new(slots(shared_backend.clone())?, 64)?;
        let stop = AtomicBool::new(false);

        for visits in [192, 600] {
            a.reset_stats();
            b.reset_stats();
            let left = serial.run(&mut pos, &mut history, &mut a, fixed(visits), &stop)?;
            let right = shared.run(&mut pos, &mut history, &mut b, fixed(visits), &stop)?;
            assert_eq!(left.visits, visits);
            assert_same_tree_and_result(&serial, &shared, &left, &right);
        }
        for backend in [serial_backend, shared_backend] {
            assert!(backend.max_batch.load(Relaxed) > 1);
        }
        for stats in [a.stats(), b.stats()] {
            assert!(stats.nn_calls > 2);
            assert!(stats.hits > 1);
        }
        Ok(())
    }

    #[test]
    fn one_worker_matches_serial_selection_and_statistics() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        for outgoing_visit_stats in [false, true] {
            for fpu_mode in [FpuMode::Fixed, FpuMode::Cumulative, FpuMode::Visited] {
                for stdev_scale in [0.0, 0.6] {
                    compare_fixed(
                        Config {
                            threads: 1,
                            outgoing_visit_stats,
                            fpu_mode,
                            stdev_scale,
                            batch_tree_percent: 1,
                            ..config()
                        },
                        &mut pos,
                        &mut history,
                        None,
                        80,
                    )?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn one_worker_matches_serial_with_reordered_policy_priors() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let (mut serial, mut shared) = one_worker_pair(Config {
            threads: 1,
            tree_memory_mb: 4,
            fpu_mode: FpuMode::Cumulative,
            ..config()
        })?;
        let mut legal = MoveList::new();
        serial.generate_moves(&pos, &mut legal);

        let dummy = Dummy {
            distinct_logits: true,
            ..Dummy::default()
        };
        let stop = AtomicBool::new(false);
        let visits = 512;
        let a =
            serial.run(&mut pos, &mut history, &mut slots(dummy.clone())?, fixed(visits), &stop)?;
        let b = shared.run(&mut pos, &mut history, &mut slots(dummy)?, fixed(visits), &stop)?;
        assert_eq!(a.visits, visits);
        assert_same_tree_and_result(&serial, &shared, &a, &b);

        for search in [&serial, &shared] {
            let moves: Vec<_> = search.root_move_stats().collect();
            assert_eq!(moves.len(), legal.len());
            assert!(moves.windows(2).all(|pair| pair[0].prior > pair[1].prior));
            assert!(moves.iter().map(|stats| stats.mv).ne(legal.as_slice().iter().copied()));
        }
        Ok(())
    }

    #[test]
    fn leaf_mate_is_proven_with_hand_repetition_leaf_value() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("7lk/6R2/9/9/9/9/g8/9/4K4 w G 1")?;
        let mut history = History::new(&pos);
        let entry = pos.to_move(Move::from_usi("9g8g").unwrap()).unwrap();
        for (leaf_mate_plies, leaf_dfpn_nodes_limit) in [(1, 0), (0, 1000)] {
            for outcome_bounds in [false, true] {
                let (shared, result) = compare_fixed(
                    Config {
                        threads: 1,
                        batch_tree_percent: 1,
                        history_window_repetition: false,
                        hand_repetition: HandRepetitionMode::LeafValue,
                        leaf_mate_plies,
                        leaf_dfpn_nodes_limit,
                        outcome_bounds,
                        prefer_mate_distance: true,
                        ..config()
                    },
                    &mut pos,
                    &mut history,
                    Some(entry),
                    2,
                )?;
                let child = shared.child_after(0, entry).unwrap();
                assert_eq!(shared.view().node(child).outcome, Some(Outcome::Win));
                assert_eq!(shared.view().proof(child).unwrap().distance, 1);
                assert_eq!(shared.reply_variation(entry)[0].to_usi(), "G*1b");
                assert_eq!(result.evaluations, 1);
            }
        }
        Ok(())
    }

    #[test]
    fn promoted_root_keeps_leaf_mate_proof_without_inference() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("7lk/6R2/9/9/9/9/g8/9/4K4 w G 1")?;
        let mut history = History::new(&pos);
        let entry = pos.to_move(Move::from_usi("9g8g").unwrap()).unwrap();
        let mut shared = Search::new(Config {
            leaf_mate_plies: 1,
            prefer_mate_distance: true,
            batch_tree_percent: 1,
            move_path_subtree_reuse: true,
            ..config()
        })?;
        let mut evaluator = slots(Dummy {
            preferred: Some(make_move_label(entry, pos.side_to_move())),
            ..Dummy::default()
        })?;
        let stop = AtomicBool::new(false);
        shared.reuse_for_next_run(1);
        shared.run(&mut pos, &mut history, &mut evaluator, fixed(2), &stop)?;
        let child = shared.child_after(0, entry).unwrap();
        assert_eq!(shared.view().proof(child).unwrap().distance, 1);
        let inherited = shared.view().node(child).visits;

        pos.do_move(entry, pos.gives_check(entry));
        history.push(&pos);
        shared.reuse_for_next_run(1);
        let reused = shared.run(&mut pos, &mut history, &mut evaluator, fixed(8), &stop)?;
        assert_eq!(shared.view().root(), child);
        assert_eq!(shared.view().proof(child).unwrap().distance, 1);
        assert_eq!(shared.inherited_visits, inherited);
        assert_eq!((reused.visits, reused.evaluations, reused.outcome), (0, 0, Some(Outcome::Win)));
        assert_eq!(reused.best_move.to_usi(), "G*1b");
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
            let repetition_modes: &[bool] = if hand == "-" {
                &[false, true]
            } else {
                &[false]
            };
            for &history_window_repetition in repetition_modes {
                for mode in [
                    HandRepetitionMode::Disabled,
                    HandRepetitionMode::LeafValue,
                    HandRepetitionMode::Proven,
                ] {
                    for outcome_bounds in [false, true] {
                        let (search, result) = compare_fixed(
                            Config {
                                threads: 1,
                                batch_tree_percent: 1,
                                history_window_repetition,
                                draw_value_mode: DrawValueMode::Mover,
                                mover_draw_values: [0.25, 0.75],
                                hand_repetition: mode,
                                outcome_bounds,
                                prefer_mate_distance: true,
                                ..config()
                            },
                            &mut pos,
                            &mut history,
                            Some(mv),
                            2,
                        )?;
                        let child = search.child_after(0, mv).unwrap();
                        let expected = if hand == "-" || mode == HandRepetitionMode::Proven {
                            outcome
                        } else {
                            None
                        };
                        assert_eq!(search.view().node(child).outcome, expected, "{hand}");
                        assert_eq!(
                            result.evaluations,
                            if hand != "-" && mode == HandRepetitionMode::Disabled {
                                2
                            } else {
                                1
                            }
                        );
                        if expected == Some(Outcome::Draw) {
                            assert_eq!(search.view().node(child).value_sum, 0.25);
                            assert_eq!(result.outcome, None);
                        }
                        if expected == Some(Outcome::Loss) {
                            assert_eq!(result.outcome, Some(Outcome::Win));
                            assert_eq!(search.view().proof(0).unwrap().distance, 1);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
