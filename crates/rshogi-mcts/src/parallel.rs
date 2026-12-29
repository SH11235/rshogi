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

mod tree;
mod worker;

pub(super) use tree::{
    LockWait, SharedEdge, SharedNode, SharedTree as Tree, Stage, automatic_tree_memory_bytes,
};
pub use tree::{SharedTreeMemory, SharedTreeMemoryStats};

const WORKER_RETRY: Duration = Duration::from_micros(100);
const CLOCK_INTERVAL: Duration = Duration::from_millis(5);
const COLLISION_STOP_POLL: Duration = Duration::from_millis(5);
/// 別スレッドの詰み探索の結果を書き、次の局面を渡す間隔。
const BACKGROUND_MATE_POLL: Duration = Duration::from_millis(2);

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
    tree: &'a Tree,
    root: &'a SharedNode,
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
    /// 時計の予算から見積もった残り訪問数。根の手の除外に使う。
    futile_time_visits: AtomicU64,
    completed: AtomicU64,
    evaluations: AtomicU64,
    cancelled: AtomicBool,
    memory_limit: AtomicBool,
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
            || self.memory_limit.load(Relaxed)
            || self.completed.load(Relaxed) == self.visits
            || self.root.state().outcome.is_some()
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
    /// 末尾に加えた先読みの行数。木には反映せず、キャッシュにだけ登録する。
    prefetched: usize,
    #[cfg(feature = "inference-diagnostics")]
    timing: BatchTiming,
}

impl Packet {
    fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Ok(Self {
            batch: Some(InferenceBatch::new(format, capacity)?),
            labels: vec![LegalLabels::END; capacity * MAX_MOVES],
            prefetched: 0,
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
        self.cache.record_prefetch(request.packet.prefetched);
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
    search: &Search,
    sample: &mut Option<Box<DistributionSample>>,
    pos: &mut Position,
    start: Instant,
) -> bool {
    let clock = budget.clock.expect("clock budget");
    let elapsed = search_elapsed(start);
    if elapsed >= clock.deadline.min(clock.maximum) {
        return true;
    }

    let view = search.view();
    let root = view.node(view.root());
    let mut edges = [Edge {
        mv: Move::NONE,
        prior: 0.0,
        child: None,
        visits: 0,
        value_sum: 0.0,
    }; MAX_MOVES];
    let edges = &mut edges[..root.edge_count];
    let shared_root = search.shared_tree.as_ref().and_then(Tree::root).expect("shared root");
    let root_edges = shared_root.edges();
    for (snapshot, edge) in edges.iter_mut().zip(root_edges) {
        *snapshot = edge.snapshot();
    }
    let mut expired = sample.as_mut().is_some_and(|sample| {
        root.visits
            .saturating_sub(u64::from(!search.config.outgoing_visit_stats))
            .saturating_sub(sample.total)
            >= clock.distribution.interval.max(1)
            && sample.update(budget, clock, edges, elapsed)
    });
    let work = (
        root.visits - search.inherited_visits,
        elapsed.saturating_sub(search.search_delay),
    );
    if !expired {
        expired = budget.clock_expired_ranked(
            elapsed,
            edges,
            |i, _| view.rank(EdgeRef::Shared(i, shared_root)),
            (search.inherited_visits > 0 || !search.search_delay.is_zero()).then_some(work),
            |a, b| {
                view.lines_converge(
                    pos,
                    EdgeRef::Shared(a, shared_root),
                    EdgeRef::Shared(b, shared_root),
                )
            },
            |left| view.lcb_choice_settled(left),
        );
        if clock.extend
            && budget.clock.is_some_and(|c| !c.extend)
            && let Some(sample) = sample
        {
            sample.extended = true;
        }
    }
    expired
}

/// 共有木の探索で、時計の予算から見積もった残り訪問数を根の手の除外のために更新する。
fn update_futile_time_visits(run: &Run<'_, '_>, search: &Search, budget: &ClockLimits) {
    let elapsed = search_elapsed(run.start);
    let visits = search.view().root_node().visits - search.inherited_visits;
    let work = (visits, elapsed.saturating_sub(search.search_delay));
    run.futile_time_visits.store(budget.visits_left_by_time(elapsed, work), Relaxed);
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
) -> Result<bool> {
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
) -> Result<bool> {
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
    ensure!(
        config.prefetch_rows < capacity,
        "PrefetchRows must be less than the evaluator batch capacity"
    );
    if expired(control.stop, control.start, hard_limit, deadline) {
        return Ok(false);
    }
    if search.shared_tree.as_ref().expect("shared tree").at_limit() {
        return Ok(true);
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
    let mut background = search.background_mate.take();
    let tree = search.shared_tree.as_ref().expect("shared tree");
    let run = Run {
        tree,
        root: tree.root().expect("prepared root"),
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
        futile_time_visits: AtomicU64::new(u64::MAX),
        completed: AtomicU64::new(0),
        evaluations: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        memory_limit: AtomicBool::new(false),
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
    let mut stats = ParallelStats::default();
    let mut distribution_sample = search.distribution_sample.take();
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
            #[cfg(test)]
            let panic_worker = search.panic_search_worker && id == 0;
            let handle = thread::Builder::new()
                .name(format!("dl-search-{id}"))
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        #[cfg(test)]
                        assert!(!panic_worker, "injected search worker panic");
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
        let futile_updates =
            config.futile_visits_threshold_milli > 0 && budget.limits.time.is_some();
        let mut last_futile = Instant::now();
        'search: loop {
            if !run.cancelled.load(Relaxed) && run.expired() {
                run.cancel();
            }
            if let Some(mate) = &mut background {
                mate::write_shared_mates(search, &mate.take_proven());
                mate.dispatch(&search.view());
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
                    if clock_expired(
                        &mut budget,
                        search,
                        &mut distribution_sample,
                        pos,
                        control.start,
                    ) {
                        run.cancel();
                    }
                    last_clock = Instant::now();
                }
                if report {
                    progress(&search.view().snapshot(
                        fallback,
                        false,
                        run.evaluations.load(Relaxed),
                    ));
                    last_progress = Instant::now();
                }
            }
            if futile_updates
                && !run.cancelled.load(Relaxed)
                && last_futile.elapsed() >= CLOCK_INTERVAL
            {
                update_futile_time_visits(&run, search, &budget);
                last_futile = Instant::now();
            }
            if let Some(coordinator) = &mut coordinator {
                coordinator.receive::<TRACE>(run.turn_start);
                while let Some(slot) = coordinator.inflight.iter().position(Option::is_none) {
                    match coordinator.requests.try_recv() {
                        Ok(request) => {
                            if run.expired() || run.memory_limit.load(Relaxed) {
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
            let mate_wait = background.as_ref().map(|_| BACKGROUND_MATE_POLL);
            let futile_wait =
                futile_updates.then(|| CLOCK_INTERVAL.saturating_sub(last_futile.elapsed()));
            let wait = clock_wait
                .into_iter()
                .chain(futile_wait)
                .chain(mate_wait)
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
            stats.queue_delay = coordinator.queue_delay;
            stats.completion_delay = coordinator.completion_delay;
            stats.batches = coordinator.batches;
        }
        let mut worker_panicked = false;
        for handle in workers_handles {
            let Ok((worker, worker_stats)) = handle.join() else {
                worker_panicked = true;
                result = Err(anyhow::anyhow!("search worker panicked"));
                continue;
            };
            if result.is_ok() {
                result = worker;
            }
            #[cfg(feature = "inference-diagnostics")]
            {
                stats.batch_timings += worker_stats.batch_timings;
            }
            stats.queue_delay += worker_stats.queue_delay;
            stats.completion_delay += worker_stats.completion_delay;
            stats.batches += worker_stats.batches;
            stats.prefetched_rows += worker_stats.prefetched_rows;
            stats.collisions += worker_stats.collisions;
            stats.lock_waits += worker_stats.lock_waits;
            stats.lock_wait += worker_stats.lock_wait;
        }
        (result, worker_panicked)
    });
    search.background_mate = background;
    if worker_panicked {
        search.clear_shared_tree();
        return result.map(|()| false);
    }
    debug_assert_eq!(run.remaining.load(Relaxed) + run.completed.load(Relaxed), visits);
    if let Some(pending) = &run.pending_leaves {
        debug_assert_eq!(pending.current.load(Relaxed), 0);
        stats.max_pending_leaves = pending.peak.load(Relaxed);
    }
    let memory_limit = run.memory_limit.load(Relaxed);
    search.parallel_stats = stats;
    search.distribution_sample = distribution_sample;
    search.evaluations = run.evaluations.load(Relaxed);
    result?;
    search.parallel_workspace = Some(workspace);
    Ok(memory_limit)
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    use rshogi_dl::cache::CachedEvaluator;
    use rshogi_dl::{EncodedBatch, InputFormat};

    use super::*;

    #[derive(Clone, Default)]
    pub(crate) struct Dummy {
        capacity: Option<usize>,
        pub preferred: Option<usize>,
        distinct_logits: bool,
        calls: Arc<AtomicUsize>,
        max_batch: Arc<AtomicUsize>,
        stop: Option<Arc<AtomicBool>>,
        ponder_deadline: Option<Arc<OnceLock<Option<Instant>>>>,
        disconnect: bool,
        fail: bool,
        first_call: Option<Arc<Barrier>>,
        pub(crate) delay: Duration,
    }

    impl Evaluator for Dummy {
        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }

        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(self.capacity.unwrap_or(8))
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
            ensure!(!self.fail || call != 1, "inference failed");
            if call == 0
                && let Some(barrier) = &self.first_call
            {
                barrier.wait();
            }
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

    pub(crate) fn config() -> Config {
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
    fn larger_replacement_slots_count_rows_in_overlap_and_shared_tree() -> Result<()> {
        for threads in [1, 2] {
            let small = slots(Dummy {
                capacity: Some(2),
                ..Dummy::default()
            })?;
            let mut evaluator = CachedEvaluator::new(small, 0)?;
            *evaluator.inference_slots().unwrap() = slots(Dummy::default())?;
            let mut search = Search::new(Config {
                threads,
                worker_batches: 2,
                ..config()
            })?;
            let (mut pos, mut history) = startpos()?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(65),
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 65);
            assert!(evaluator.batch_row_histogram().any(|(rows, _)| rows > 2));
            assert_eq!(
                evaluator.batch_row_histogram().map(|(_, n)| n).sum::<u64>(),
                evaluator.stats().nn_calls
            );
            assert_eq!(
                evaluator.batch_row_histogram().map(|(rows, n)| rows as u64 * n).sum::<u64>(),
                evaluator.nn_positions()
            );
        }
        Ok(())
    }

    #[test]
    fn real_rows_stop_collection_without_consuming_extra_visits() -> Result<()> {
        fn check_rows(
            search: &mut Search,
            mut evaluator: CachedEvaluator<impl Evaluator>,
        ) -> Result<()> {
            let (mut pos, mut history) = startpos()?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(65),
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 65);
            assert!(history.matches(&pos));
            assert_eq!(
                evaluator.batch_row_histogram().map(|(_, n)| n).sum::<u64>(),
                evaluator.stats().nn_calls
            );
            assert_eq!(
                evaluator.batch_row_histogram().map(|(rows, n)| rows as u64 * n).sum::<u64>(),
                evaluator.nn_positions()
            );
            evaluator.reset_stats();
            assert_eq!(evaluator.batch_row_histogram().next(), None);
            Ok(())
        }

        for limit in [1, 3, 8] {
            for (threads, worker_batches) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
                let mut search = Search::new(Config {
                    threads,
                    worker_batches,
                    max_batch_rows: limit,
                    ..config()
                })?;
                let backend = Dummy::default();
                let max = backend.max_batch.clone();
                let calls = backend.calls.clone();
                if threads == 1 && worker_batches == 1 {
                    check_rows(&mut search, CachedEvaluator::with_batch_capacity(backend, 0, 8)?)?;
                } else {
                    check_rows(&mut search, CachedEvaluator::new(slots(backend)?, 0)?)?;
                }
                assert!(max.load(Relaxed) <= limit);
                if threads == 1 {
                    assert_eq!(max.load(Relaxed), limit);
                }
                assert!(calls.load(Relaxed) > 1);
            }
        }
        Ok(())
    }

    #[test]
    fn prefetch_respects_real_row_limit_with_deferred_hits() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                discard_pending_leaf_collisions: false,
                max_batch_rows: 3,
                prefetch_rows: 1,
                ..config()
            })?;
            let mut evaluator = CachedEvaluator::new(slots(Dummy::default())?, 1)?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                fixed(129),
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 129);
            assert!(search.parallel_stats().prefetched_rows > 0);
            assert!(evaluator.batch_row_histogram().all(|(rows, _)| rows <= 3));
            assert_eq!(
                evaluator.nn_positions(),
                evaluator.stats().requests - evaluator.stats().hits
                    + search.parallel_stats().prefetched_rows
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_children_do_not_fill_real_rows() -> Result<()> {
        for (threads, worker_batches) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                threads,
                worker_batches,
                max_batch_rows: 1,
                max_game_ply: 1,
                ..config()
            })?;
            let mut backend = Dummy::default();
            let calls = backend.calls.clone();
            let stop = AtomicBool::new(false);
            let result = if threads == 1 && worker_batches == 1 {
                search.run(&mut pos, &mut history, &mut backend, fixed(17), &stop)?
            } else {
                search.run(&mut pos, &mut history, &mut slots(backend)?, fixed(17), &stop)?
            };
            assert_eq!(result.visits, 17);
            assert_eq!(calls.load(Relaxed), 1);
            assert_eq!(search.root_move_visits().map(|(_, v)| v).sum::<u64>(), 16);
        }
        Ok(())
    }

    #[test]
    fn real_row_limit_drains_on_stop_and_ponder_deadline() -> Result<()> {
        for (threads, worker_batches) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            for stop_during_inference in [false, true] {
                let (mut pos, mut history) = startpos()?;
                let mut search = Search::new(Config {
                    threads,
                    worker_batches,
                    max_batch_rows: 2,
                    ..config()
                })?;
                let stop = Arc::new(AtomicBool::new(false));
                let deadline = Arc::new(OnceLock::new());
                search.set_ponder_deadline(deadline.clone());
                let mut backend = Dummy {
                    stop: stop_during_inference.then(|| stop.clone()),
                    ponder_deadline: (!stop_during_inference).then_some(deadline.clone()),
                    ..Dummy::default()
                };
                let result = if threads == 1 && worker_batches == 1 {
                    let result =
                        search.run(&mut pos, &mut history, &mut backend, fixed(1000), &stop)?;
                    assert!(search.batch.as_ref().unwrap().is_idle());
                    result
                } else {
                    search.run(&mut pos, &mut history, &mut slots(backend)?, fixed(1000), &stop)?
                };
                assert!(result.visits < 1000);
                assert!(stop.load(Relaxed) || deadline.get().is_some());
                assert!(history.matches(&pos));
                stop.store(false, Relaxed);
                let mut evaluator = slots(Dummy::default())?;
                assert_eq!(
                    search.run(&mut pos, &mut history, &mut evaluator, fixed(17), &stop)?.visits,
                    17
                );
            }
        }
        Ok(())
    }

    #[test]
    fn progress_panic_collects_the_submitted_batch() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                ..config()
            })?;
            let barrier = Arc::new(Barrier::new(2));
            let dummy = Dummy {
                first_call: Some(barrier.clone()),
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
                    (Duration::from_nanos(1), |_| {
                        if calls.load(Relaxed) != 0 {
                            barrier.wait();
                            panic!("injected progress panic");
                        }
                    }),
                )
            }));
            assert!(unwind.is_err());
            assert!(!evaluator.is_disconnected());
            let resumed = search.run(&mut pos, &mut history, &mut evaluator, fixed(1), &stop)?;
            assert_eq!(resumed.visits, 1);
        }
        Ok(())
    }

    #[test]
    fn worker_panic_retires_the_tree_and_allows_fresh_search() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let memory = SharedTreeMemory::default();
            let mut search = Search::new_with_shared_tree_memory(
                Config {
                    worker_batches,
                    ..config()
                },
                memory.clone(),
            )?;
            let mut evaluator = slots(Dummy::default())?;
            let stop = AtomicBool::new(false);
            search.reuse_for_next_run(42);
            search.run(&mut pos, &mut history, &mut evaluator, fixed(8), &stop)?;
            assert!(memory.diagnostics().total_bytes > 0);
            search.panic_search_worker = true;
            search.continue_ponder_at_root(42);
            let error = search
                .run(&mut pos, &mut history, &mut evaluator, fixed(32), &stop)
                .unwrap_err();
            assert!(error.to_string().contains("search worker panicked"));
            assert!(search.previous_root.is_none());
            assert!(search.shared_tree.as_ref().unwrap().root().is_none());
            memory.drain();
            assert_eq!(memory.diagnostics().total_bytes, 0);
            search.panic_search_worker = false;
            search.continue_ponder_at_root(42);
            let recovered = search.run(&mut pos, &mut history, &mut evaluator, fixed(16), &stop)?;
            assert_eq!(recovered.visits, 16);
            assert_eq!(search.inherited_visits, 0);
        }
        Ok(())
    }

    #[test]
    fn inference_error_releases_reservations_and_retains_the_root() -> Result<()> {
        for worker_batches in [1, 2] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                worker_batches,
                ..config()
            })?;
            let mut evaluator = slots(Dummy {
                fail: true,
                ..Dummy::default()
            })?;
            let stop = AtomicBool::new(false);
            search.reuse_for_next_run(42);
            let error = search
                .run(&mut pos, &mut history, &mut evaluator, fixed(32), &stop)
                .unwrap_err();
            assert!(error.to_string().contains("inference failed"));
            let old_root = root_id(&search);
            let old_visits = search.view().root_node().visits;
            assert!(old_visits > 0);
            assert!(!evaluator.is_disconnected());
            search.continue_ponder_at_root(42);
            let recovered = search.run(&mut pos, &mut history, &mut evaluator, fixed(9), &stop)?;
            assert_eq!(recovered.visits, 9);
            assert_eq!(search.inherited_visits, old_visits);
            assert_eq!(root_id(&search), old_root);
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
    fn memory_limit_and_disconnect_allow_following_search() -> Result<()> {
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
            search.reuse_for_next_run(42);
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
            let old_root = root_id(&search);
            let old_visits = search.view().root_node().visits;
            assert!(old_visits > 0);
            let mut evaluator = slots(Dummy::default())?;
            search.continue_ponder_at_root(42);
            let result =
                search.run(&mut pos, &mut history, &mut evaluator, fixed(10_000), &stop)?;
            assert_eq!(root_id(&search), old_root);
            assert_eq!(search.inherited_visits, old_visits);
            assert!(result.shared_memory_limit);
            assert!(!result.memory_full);
            assert!(result.visits < 10_000);
            assert!(search.shared_tree_memory_stats().unwrap().total_bytes <= 1024 * 1024);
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
            let view = search.view();
            let old_child = view.child_after(view.root(), stopped.best_move).unwrap();
            let inherited = view.node(old_child).visits;
            let old_child = child_id(old_child);
            assert!(inherited > 0);
            pos.do_move(stopped.best_move, pos.gives_check(stopped.best_move));
            history.push(&pos);
            stop.store(false, Relaxed);
            search.reuse_for_next_run(42);
            let reused = search.run(&mut pos, &mut history, &mut evaluator, fixed(19), &stop)?;
            assert_eq!(search.inherited_visits, inherited);
            assert_eq!(reused.visits, 19);
            assert_eq!(root_id(&search), old_child);
            assert_eq!(search.view().root_node().visits, inherited + 19);
            assert_eq!(search.root_move_stats().map(|s| s.new_visits).sum::<u64>(), 19);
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
            let root = root_id(&search);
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
            assert_eq!(root_id(&search), root);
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
            assert!(search.reuse_diagnostics().contains("discard_time=0"));
            assert_eq!(root_id(&search), root);
            assert_eq!(expired.pv, ponder.pv);
        }
        Ok(())
    }

    fn play(pos: &mut Position, history: &mut History, mv: Move) {
        pos.do_move(mv, pos.gives_check(mv));
        history.push(pos);
    }

    fn root_id(search: &Search) -> usize {
        let tree = search.shared_tree.as_ref().expect("shared tree");
        std::ptr::from_ref(tree.root().expect("shared root")).addr()
    }

    fn child_id(node: NodeRef<'_>) -> usize {
        let NodeRef::Shared(Some(node)) = node else {
            panic!("shared child")
        };
        std::ptr::from_ref(node).addr()
    }

    #[test]
    fn promotes_multiple_moves_without_changing_statistics_or_proofs() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            reuse_subtree_max_nodes: 1000,
            batch_tree_percent: 4,
            ..config()
        })?;
        let mut evaluator = slots(Dummy::default())?;
        let stop = AtomicBool::new(false);
        search.reuse_for_next_run(1);
        let first = search.run(&mut pos, &mut history, &mut evaluator, fixed(320), &stop)?;
        let view = search.view();
        let child = view.child_after(view.root(), first.best_move).expect("played child");
        let reply = view.best_edge(child).expect("reply edge");
        let candidate = view.child(reply).expect("reply node");
        let mv = view.edge(reply).mv;
        let old_address = child_id(candidate);
        fn old_stats<'a>(view: &View<'a>, node: NodeRef<'a>) -> Vec<(Move, u32, u64, u64)> {
            view.edge_ids(node)
                .map(|i| {
                    let edge = view.edge(i);
                    (edge.mv, edge.prior.to_bits(), edge.visits, edge.value_sum.to_bits())
                })
                .collect()
        }
        let old_edges = old_stats(&view, candidate);
        let before = view.node(candidate);
        let proof = view.proof(candidate).map(|p| (p.lower, p.upper, p.distance));
        let NodeRef::Shared(Some(node)) = candidate else {
            unreachable!()
        };
        let previous_count = reuse::count_shared_nodes(node, 1000).unwrap();

        play(&mut pos, &mut history, first.best_move);
        play(&mut pos, &mut history, mv);
        search.reuse_for_next_run(1);
        stop.store(true, Relaxed);
        let promoted = search.run(&mut pos, &mut history, &mut evaluator, fixed(45), &stop)?;
        assert_eq!(root_id(&search), old_address);
        assert_eq!(search.inherited_visits, before.visits);
        assert_eq!((promoted.visits, promoted.evaluations), (0, 0));
        assert_eq!(promoted.outcome, before.outcome);
        let view = search.view();
        assert_eq!(view.root_node().value_sum.to_bits(), before.value_sum.to_bits());
        assert_eq!(view.proof(view.root()).map(|p| (p.lower, p.upper, p.distance)), proof);
        assert_eq!(old_stats(&view, view.root()), old_edges);
        assert_eq!(search.shared_tree.as_ref().unwrap().live_node_count(), previous_count);
        Ok(())
    }

    #[test]
    fn fresh_root_when_response_was_unexpanded_or_child_is_not_reusable() -> Result<()> {
        for rejected in [
            "missing",
            "repetition",
            "non_root",
            "limit",
            "generation",
            "sibling",
        ] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                reuse_subtree_max_nodes: usize::from(rejected == "limit"),
                ..config()
            })?;
            let mut evaluator = slots(Dummy::default())?;
            let stop = AtomicBool::new(false);
            search.reuse_for_next_run(1);
            let visits = if rejected == "missing" { 1 } else { 360 };
            search.run(&mut pos, &mut history, &mut evaluator, fixed(visits), &stop)?;
            let root = search.shared_tree.as_ref().unwrap().root().unwrap();
            let index = if rejected == "missing" {
                (0..root.edges().len()).find(|&index| root.child(index).is_none()).unwrap()
            } else {
                (0..root.edges().len())
                    .filter_map(|index| Some((index, root.child(index)?.stats.visits())))
                    .max_by_key(|&(_, visits)| visits)
                    .unwrap()
                    .0
            };
            let mv = root.edges()[index].mv();
            if rejected == "repetition" {
                root.child(index).unwrap().mark_game_repetition();
                root.mark_game_repetition();
            } else if rejected == "non_root" {
                root.child(index).unwrap().lock(&tree::LockWait::default()).scope =
                    TerminalScope::NonRoot;
            } else if rejected == "sibling" {
                (0..root.edges().len())
                    .filter(|&other| other != index)
                    .find_map(|other| root.child(other))
                    .unwrap()
                    .mark_game_repetition();
                root.mark_game_repetition();
            }
            play(&mut pos, &mut history, mv);
            search.reuse_for_next_run(if rejected == "generation" { 2 } else { 1 });
            let result = search.run(&mut pos, &mut history, &mut evaluator, fixed(0), &stop)?;
            assert_eq!((result.visits, result.evaluations), (0, 0));
            assert_eq!(search.inherited_visits > 0, rejected == "sibling", "{rejected}");
        }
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

        let mut pairs = vec![(serial.view().root(), shared.view().root())];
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
            for (left_edge, right_edge) in left.edge_ids(a).zip(right.edge_ids(b)) {
                let ea = left.edge(left_edge);
                let eb = right.edge(right_edge);
                assert_eq!(ea.mv, eb.mv);
                assert_eq!(ea.prior.to_bits(), eb.prior.to_bits());
                assert_eq!(ea.visits, eb.visits);
                assert_eq!(ea.value_sum.to_bits(), eb.value_sum.to_bits());
                match (left.child(left_edge), right.child(right_edge)) {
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
            for spread in [LcbSpread::Fixed, LcbSpread::Measured] {
                compare_fixed(
                    Config {
                        threads: 1,
                        outgoing_visit_stats,
                        best_move_mode: BestMoveMode::LowerConfidenceBound,
                        best_lcb_spread: spread,
                        best_lcb_min_visits_milli: 0,
                        best_lcb_in_variation: true,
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
        Ok(())
    }

    #[test]
    fn staged_expansion_matches_serial_and_runs_with_shared_workers() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let dummy = Dummy {
            distinct_logits: true,
            ..Dummy::default()
        };
        let stop = AtomicBool::new(false);
        for (discard, temperature) in [(true, 1.0), (false, 3.0)] {
            let staged = Config {
                staged_expansion: true,
                root_expansion_temperature: temperature,
                discard_pending_leaf_collisions: discard,
                tree_memory_mb: 4,
                ..config()
            };
            let (mut serial, mut shared) = one_worker_pair(Config {
                threads: 1,
                ..staged.clone()
            })?;
            let a = serial.run(
                &mut pos,
                &mut history,
                &mut slots(dummy.clone())?,
                fixed(512),
                &stop,
            )?;
            let b = shared.run(
                &mut pos,
                &mut history,
                &mut slots(dummy.clone())?,
                fixed(512),
                &stop,
            )?;
            assert_eq!(a.visits, 512);
            assert_same_tree_and_result(&serial, &shared, &a, &b);

            let mut workers = Search::new(Config {
                threads: 4,
                ..staged
            })?;
            let result = workers.run(
                &mut pos,
                &mut history,
                &mut slots(dummy.clone())?,
                fixed(512),
                &stop,
            )?;
            assert_eq!(result.visits, 512);
            assert!(workers.root_move_visits().count() > 1);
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
                let child = shared.view().child_after(shared.view().root(), entry).unwrap();
                assert_eq!(shared.view().node(child).outcome, Some(Outcome::Win));
                assert_eq!(shared.view().proof(child).unwrap().distance, 1);
                assert_eq!(shared.reply_variation(entry)[0].to_usi(), "G*1b");
                assert_eq!(result.evaluations, 1);
            }
        }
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
                        let child = search.view().child_after(search.view().root(), mv).unwrap();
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
                            assert_eq!(
                                search.view().proof(search.view().root()).unwrap().distance,
                                1
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
