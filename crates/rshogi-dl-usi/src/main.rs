use anyhow::{Result, bail};
use rshogi_core::position::Position;
use rshogi_core::types::Move;
use rshogi_dl::cache::{CacheStats, CachedEvaluator, PolicyStorage};
use rshogi_dl::features::winrate_to_cp;
use rshogi_dl::inference::InferenceSlots;
use rshogi_dl::onnx::{GpuProvider, ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions};
use rshogi_dl::{EncodedBatch, EncodedInput, Evaluator, InputBatchBuffer, InputFormat};
use rshogi_dl_usi::{ClockOptions, Go, TimeUsage, parse_position};
use rshogi_mcts::{
    Config, History, RootMoveStats, Search, SearchResult, SharedTreeMemory, TerminalRules,
};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

// 共有木は展開のたびに探索スレッドが節点・辺・子の配列を確保し、旧根を別スレッドがまとめて解放する。
// 将棋の辺の配列は数 KB になり、glibc ではスレッドごとの高速経路に乗らない。mimalloc は大きさごとの
// 空きをスレッドごとに持つので、探索中の確保と解放の費用がほぼ消え、長時間の断片化も抑えられる。
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod options;
mod root_mate;
mod turn_start;

const DEFAULT_ROOT_VISIT_LIMIT: u64 = 10_000_000;
const QUIT_SEARCH_GRACE: Duration = Duration::from_millis(250);
const QUIT_GRACE: Duration = Duration::from_millis(500);

type WorkerResult<E = EngineEvaluator> = (Runtime<E>, Option<(Duration, Duration)>);
type Runtime<E = EngineEvaluator> = (CachedEvaluator<E>, Search, Option<root_mate::Worker>);

enum EngineEvaluator {
    Sync(Box<ModelEvaluator>),
    Slotted(InferenceSlots),
}

impl Evaluator for EngineEvaluator {
    fn input_format(&self) -> Option<InputFormat> {
        match self {
            Self::Sync(evaluator) => evaluator.input_format(),
            Self::Slotted(slots) => slots.input_format(),
        }
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        match self {
            Self::Sync(evaluator) => evaluator.encoded_batch_capacity(),
            Self::Slotted(_) => None,
        }
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        match self {
            Self::Sync(evaluator) => evaluator.evaluate_encoded_batch(input, values, logits),
            Self::Slotted(_) => bail!("encoded batch requires an inference slot"),
        }
    }

    fn evaluate_encoded(
        &mut self,
        input: EncodedInput<'_>,
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        match self {
            Self::Sync(evaluator) => evaluator.evaluate_encoded(input, logits),
            Self::Slotted(_) => Ok(None),
        }
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        match self {
            Self::Sync(evaluator) => evaluator.evaluate(position, logits),
            Self::Slotted(slots) => slots.evaluate(position, logits),
        }
    }

    fn evaluate_traced(
        &mut self,
        position: &Position,
        logits: &mut [f32],
        trace: &rshogi_dl::FirstInference,
    ) -> Result<f32> {
        match self {
            Self::Sync(evaluator) => evaluator.evaluate_traced(position, logits, trace),
            Self::Slotted(slots) => slots.evaluate_traced(position, logits, trace),
        }
    }

    fn inference_slots(&mut self) -> Option<&mut InferenceSlots> {
        match self {
            Self::Sync(_) => None,
            Self::Slotted(slots) => Some(slots),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct OutputOptions {
    ponder: bool,
    coefficient: f32,
    from_best_move: bool,
    multi_pv: usize,
    debug_moves: bool,
    resign_threshold: u16,
    shared_tree: bool,
}

struct PendingPonder {
    go: Go,
    hit_deadline: Arc<OnceLock<Option<Instant>>>,
    timing: turn_start::Ponder,
}

#[derive(PartialEq, Eq)]
struct RootMateSettings {
    enabled: bool,
    nodes: u64,
    hash_mib: usize,
    rules: TerminalRules,
}

struct Engine {
    root_mate_enabled: bool,
    root_mate_nodes: u64,
    root_mate_ms: u64,
    root_mate_hash: usize,
    stochastic_ponder: bool,
    pending_ponder: Option<PendingPonder>,
    previous_search: Option<turn_start::Previous>,
    turn_timing: Option<Arc<turn_start::SearchTiming>>,
    #[cfg(test)]
    test_output: Option<TestOutput>,
    #[cfg(test)]
    fail_search_spawn: bool,
    ponder_parent: Option<History>,
    reuse_subtree: bool,
    tree_generation: u64,
    visit_limit: u64,
    load_model_options: bool,
    explicit_options:
        std::collections::HashMap<&'static str, (&'static options::OptionSpec, String)>,
    model_defaults: Vec<(&'static str, String)>,
    display: OutputOptions,
    pv_interval: Duration,
    position: Position,
    history: History,
    config: Config,
    model: PathBuf,
    device: i32,
    gpu_provider: GpuProvider,
    cuda_tf32: bool,
    use_tensorrt: bool,
    tensorrt_graph: bool,
    min_batch: usize,
    pad_to_graph: bool,
    tensorrt_cache: Option<PathBuf>,
    tensorrt_batch_profiles: Vec<usize>,
    tensorrt: TensorRtOptions,
    inference_threads: usize,
    inference_slots: usize,
    cache_mib: usize,
    cache_storage: PolicyStorage,
    cache_ways: usize,
    count_duplicate_misses: bool,
    overhead: u64,
    clock: ClockOptions,
    track_time: bool,
    time_usage: TimeUsage,
    runtime: Option<Runtime>,
    retained_search: Option<Search>,
    shared_tree_memory: SharedTreeMemory,
    retained_root_mate: Option<root_mate::Worker>,
    worker: Option<JoinHandle<WorkerResult>>,
    reporting_result: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    mcts_stop: Arc<AtomicBool>,
    mate_cancel: Option<Arc<AtomicBool>>,
}

#[cfg(test)]
type TestOutput = Arc<dyn Fn(&str) + Send + Sync>;

fn output(line: &str) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{line}");
    let _ = lock.flush();
}

fn prepare_evaluator<E: Evaluator>(
    mut evaluator: E,
    position: &Position,
    cache_mib: usize,
    storage: PolicyStorage,
    batch_size: usize,
    ways: usize,
) -> Result<CachedEvaluator<E>> {
    warm_up_evaluator(&mut evaluator, position, batch_size)?;
    if batch_size == 1 {
        return CachedEvaluator::with_storage_and_ways(evaluator, cache_mib, storage, ways);
    }
    CachedEvaluator::with_batch_capacity_storage_and_ways(
        evaluator, cache_mib, batch_size, storage, ways,
    )
}

fn warm_up_evaluator(
    evaluator: &mut impl Evaluator,
    position: &Position,
    batch_size: usize,
) -> Result<()> {
    let mut logits = vec![0.0; rshogi_dl::features::MAX_MOVE_LABEL_NUM];
    evaluator.evaluate(position, &mut logits)?;
    if batch_size == 1 {
        return Ok(());
    }
    let format = evaluator
        .input_format()
        .ok_or_else(|| anyhow::anyhow!("batch inference requires an input format"))?;
    let mut inputs = InputBatchBuffer::new(format, batch_size)?;
    for _ in 0..batch_size {
        inputs.push(position)?;
    }
    let mut values = Vec::new();
    values.try_reserve_exact(batch_size)?;
    values.resize(batch_size, 0.0);
    let policy_len = batch_size
        .checked_mul(rshogi_dl::features::MAX_MOVE_LABEL_NUM)
        .ok_or_else(|| anyhow::anyhow!("batch policy size overflow"))?;
    let mut policies = Vec::new();
    policies.try_reserve_exact(policy_len)?;
    policies.resize(policy_len, 0.0);
    // cache の重複除去を通さず、最大 batch を実際に backend へ渡して検証する。
    evaluator.evaluate_encoded_batch(inputs.view(), &mut values, &mut policies)
}

fn batch_info(
    batch_size: usize,
    nn_calls: u64,
    nn_positions: u64,
    mcts_workspace: usize,
    cache_workspace: usize,
) -> Option<String> {
    (batch_size > 1).then(|| {
        let mean = if nn_calls == 0 { 0.0 } else { nn_positions as f64 / nn_calls as f64 };
        format!(
            "info string nn_positions {nn_positions} nn_batch_limit {batch_size} nn_batch_mean {mean:.3} mcts_batch_workspace_bytes {mcts_workspace} cache_batch_workspace_bytes {cache_workspace}"
        )
    })
}

impl Engine {
    fn new() -> Result<Self> {
        let (position, history) = parse_position("position startpos")?;
        Ok(Self {
            root_mate_enabled: true,
            root_mate_nodes: 0,
            root_mate_ms: 300,
            root_mate_hash: root_mate::DEFAULT_HASH_MIB,
            stochastic_ponder: false,
            pending_ponder: None,
            previous_search: None,
            turn_timing: None,
            #[cfg(test)]
            test_output: None,
            #[cfg(test)]
            fail_search_spawn: false,
            ponder_parent: None,
            reuse_subtree: false,
            tree_generation: 0,
            visit_limit: DEFAULT_ROOT_VISIT_LIMIT,
            load_model_options: false,
            explicit_options: Default::default(),
            model_defaults: Vec::new(),
            position,
            history,
            display: OutputOptions {
                ponder: false,
                coefficient: 600.0,
                from_best_move: false,
                multi_pv: 1,
                debug_moves: false,
                resign_threshold: 0,
                shared_tree: false,
            },
            pv_interval: Duration::ZERO,
            config: Config {
                tree_memory_mb: 0,
                best_move_mode: rshogi_mcts::BestMoveMode::LowerConfidenceBound,
                ..Config::default()
            },
            model: "model.onnx".into(),
            device: 0,
            gpu_provider: GpuProvider::Cuda,
            cuda_tf32: true,
            use_tensorrt: false,
            tensorrt_graph: false,
            min_batch: 1,
            pad_to_graph: false,
            tensorrt_cache: None,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            inference_threads: 1,
            inference_slots: 1,
            cache_mib: 0,
            cache_storage: PolicyStorage::FullPolicy,
            cache_ways: 1,
            count_duplicate_misses: false,
            overhead: 50,
            clock: ClockOptions::default(),
            track_time: false,
            time_usage: TimeUsage::default(),
            runtime: None,
            retained_search: None,
            shared_tree_memory: SharedTreeMemory::default(),
            retained_root_mate: None,
            worker: None,
            reporting_result: Arc::default(),
            stop: Arc::new(AtomicBool::new(false)),
            mcts_stop: Arc::new(AtomicBool::new(false)),
            mate_cancel: None,
        })
    }
    fn interrupt_mcts(&self, trace: bool) -> Option<Instant> {
        self.stop.store(true, Ordering::Release);
        let notified = trace.then(Instant::now);
        self.mcts_stop.store(true, Ordering::Relaxed);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
        notified
    }

    fn request_stop(&self, trace: bool) -> Option<Instant> {
        if let Some(cancel) = &self.mate_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.interrupt_mcts(trace)
    }

    fn join(&mut self, stop: bool) -> Result<()> {
        if stop {
            let _ = self.request_stop(false);
        }
        self.join_worker(None)
    }

    fn stop_for_quit(&mut self) -> u8 {
        let _ = self.request_stop(false);
        let Some(worker) = self.worker.take() else {
            return 0;
        };
        let (done, completion) = std::sync::mpsc::channel();
        // スレッドの終了待ちにも期限を設け、返されたランタイムの解放は OS に任せる。
        let _ = thread::Builder::new().name("usi-quit".into()).spawn(move || {
            let result = worker.join().map(std::mem::forget);
            let _ = done.send(result.is_ok());
        });
        u8::from(completion.recv_timeout(QUIT_SEARCH_GRACE) == Ok(false))
    }

    fn join_worker(&mut self, previous: Option<&mut turn_start::Previous>) -> Result<()> {
        self.pending_ponder = None;
        self.turn_timing = None;
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if let Some(previous) = previous {
                previous.joined = Some(Instant::now());
            }
            let (mut runtime, sample) =
                result.map_err(|_| anyhow::anyhow!("search worker panicked"))?;
            if let Some((allocated, spent)) = sample {
                self.time_usage.record(allocated, spent);
            }
            if runtime.0.inference_slots().is_some_and(|slots| slots.is_disconnected()) {
                let (_, search, _) = runtime;
                self.retained_search = Some(search);
            } else {
                self.runtime = Some(runtime);
            }
        }
        Ok(())
    }
    fn initialize(&mut self) -> Result<()> {
        self.join(true)?;
        self.refresh_model_options()?;
        if self.runtime.is_none() {
            let config = self.model_config();
            let options = self.model_options();
            let batch_size = self.config.batch_size;
            let evaluator = if self.inference_slots == 1 {
                let evaluator = if self.tensorrt_graph {
                    ModelEvaluator::with_tensorrt_graph(&config, &options)?
                } else {
                    ModelEvaluator::with_options(&config, &options)?
                };
                prepare_evaluator(
                    EngineEvaluator::Sync(Box::new(evaluator)),
                    &self.position,
                    self.cache_mib,
                    self.cache_storage,
                    batch_size,
                    self.cache_ways,
                )?
            } else {
                let position = self.position.clone();
                let graph = self.tensorrt_graph;
                let slots = InferenceSlots::new(self.inference_slots, move || {
                    let mut evaluator = if graph {
                        ModelEvaluator::with_tensorrt_graph(&config, &options)?
                    } else {
                        ModelEvaluator::with_options(&config, &options)?
                    };
                    warm_up_evaluator(&mut evaluator, &position, batch_size)?;
                    if graph {
                        // TensorRT EP の capture はスレッド単位で、他スレッドの CUDA 呼び出しと重ねられない。
                        // ワーカーを直列に起動する間に、各ワーカーで通常実行と capture を済ませる。
                        for _ in 0..3 {
                            warm_up_evaluator(&mut evaluator, &position, batch_size)?;
                        }
                    }
                    Ok(evaluator)
                })?;
                CachedEvaluator::with_storage_and_ways(
                    EngineEvaluator::Slotted(slots),
                    self.cache_mib,
                    self.cache_storage,
                    self.cache_ways,
                )?
            };
            self.install_runtime(evaluator)?;
        }
        Ok(())
    }
    fn install_runtime(&mut self, evaluator: CachedEvaluator<EngineEvaluator>) -> Result<()> {
        let solver = match self.retained_root_mate.take() {
            Some(worker) => Some(worker),
            None => self.root_mate_worker()?,
        };
        let search = match self.retained_search.take() {
            Some(search) => search,
            None => Search::new_with_shared_tree_memory(
                self.config.clone(),
                self.shared_tree_memory.clone(),
            )?,
        };
        self.runtime = Some((evaluator, search, solver));
        Ok(())
    }
    fn root_mate_settings(&self) -> RootMateSettings {
        RootMateSettings {
            enabled: self.root_mate_enabled,
            nodes: self.root_mate_nodes,
            hash_mib: self.root_mate_hash,
            rules: self.config.terminal_rules(),
        }
    }
    fn invalidate_runtime(&mut self, previous_root_mate: RootMateSettings) {
        self.tree_generation += 1;
        self.retained_search = None;
        let runtime = self.runtime.take();
        if previous_root_mate != self.root_mate_settings() {
            self.retained_root_mate = None;
        } else if let Some((_, _, solver)) = runtime {
            self.retained_root_mate = solver;
        }
    }
    fn root_mate_worker(&self) -> Result<Option<root_mate::Worker>> {
        self.root_mate_enabled
            .then(|| {
                root_mate::Worker::new(&self.config, self.root_mate_nodes, self.root_mate_hash)
            })
            .transpose()
    }
    fn validate_search_options(&self) -> Result<()> {
        self.config.validate_threads()?;
        anyhow::ensure!(
            self.config.threads == 1 || self.inference_slots > 1,
            "UCT_Threads > 1 requires InferenceSlots > 1"
        );
        anyhow::ensure!(
            self.config.prefetch_rows == 0 || self.cache_mib > 0,
            "PrefetchRows requires NNCacheMiB > 0"
        );
        anyhow::ensure!(
            !(self.clock.early_stop
                && self.config.best_move_mode != rshogi_mcts::BestMoveMode::Visits),
            "{:?} best move selection is incompatible with VisitLeadEarlyStop",
            self.config.best_move_mode
        );
        anyhow::ensure!(
            !(self.clock.lcb_early_stop
                && self.config.best_move_mode != rshogi_mcts::BestMoveMode::LowerConfidenceBound),
            "{:?} best move selection is incompatible with LcbLeadEarlyStop",
            self.config.best_move_mode
        );
        if self.inference_slots > 1 {
            anyhow::ensure!(
                self.config.batch_size > 1,
                "InferenceSlots > 1 requires DNN_Batch_Size > 1"
            );
        }
        Ok(())
    }
    fn model_options(&self) -> ModelOptions {
        ModelOptions {
            cuda_tf32: self.cuda_tf32,
            profiling: None,
            min_batch: self.min_batch,
            pad_to_graph: self.pad_to_graph,
            position_rules: rshogi_dl::PositionRules {
                max_game_ply: self.config.max_game_ply,
                entering_king_rule: self.config.entering_king_rule,
            },
            ..ModelOptions::default()
        }
    }
    fn model_config(&self) -> OnnxConfig {
        OnnxConfig {
            model_path: self.model.clone(),
            gpu_id: self.device,
            use_tensorrt: self.use_tensorrt,
            tensorrt_cache: self.tensorrt_cache.clone(),
            batch_size: self.config.batch_size,
            tensorrt_batch_profiles: self.tensorrt_batch_profiles.clone(),
            tensorrt: self.tensorrt,
            intra_threads: self.inference_threads,
            gpu_provider: self.gpu_provider,
        }
    }
    fn option(&mut self, command: &str) -> Result<()> {
        self.previous_search = None;
        self.join(true)?;
        let text = command
            .strip_prefix("setoption name ")
            .ok_or_else(|| anyhow::anyhow!("expected option name"))?;
        let (name, value) = text.split_once(" value ").unwrap_or((text, ""));
        let Some(option) = options::find(name) else {
            if let Some(reason) = options::unsupported_reason(name) {
                bail!("unsupported option {name}: {reason}");
            }
            bail!("unknown option {name}");
        };
        let previous_root_mate = self.root_mate_settings();
        option.apply(self, value)?;
        self.explicit_options
            .insert(option.canonical_name(), (option, value.to_owned()));
        self.invalidate_runtime(previous_root_mate);
        Ok(())
    }
    fn search_limits(&self, go: &Go) -> rshogi_mcts::ClockLimits {
        go.clock_limits_with_usage(
            self.position.side_to_move(),
            self.position.game_ply(),
            self.config.max_game_ply,
            self.overhead,
            &self.clock,
            self.track_time.then_some(self.time_usage),
        )
    }

    fn join_for_turn(&mut self, previous: &mut turn_start::Previous, stop: bool) -> Result<()> {
        if self.worker.is_none() {
            return self.join(stop);
        }
        previous.timing = self.turn_timing.take();
        let trace = self.display.debug_moves || previous.timing.is_some();
        previous.notified = if stop {
            self.request_stop(trace)
        } else {
            self.interrupt_mcts(trace)
        };
        self.join_worker(trace.then_some(previous))
    }

    fn end_search(&mut self, stop: Option<Instant>) -> Result<()> {
        let mut previous = self.previous_search.take().unwrap_or_default();
        if let Some(pending) = self.pending_ponder.take() {
            previous.ponder = Some(pending.timing);
            previous.stop = stop;
        }
        let result = self.join_for_turn(&mut previous, true);
        if previous.ponder.is_some() || previous.joined.is_some() {
            self.previous_search = Some(previous);
        }
        result
    }

    fn go(&mut self, command: &str, start: Instant) -> Result<()> {
        let mut previous = self.previous_search.take().unwrap_or_default();
        if let Some(pending) = self.pending_ponder.take() {
            previous.ponder = Some(pending.timing);
        }
        self.join_for_turn(&mut previous, true)?;
        let go = Go::parse_with_ponder(command, self.display.ponder)?;
        if self.runtime.is_none() {
            self.initialize()?;
        }
        self.ponder_parent = None;
        if go.ponder && !self.reuse_subtree {
            self.tree_generation += 1;
        }
        self.start_search(go, start, false, previous)
    }

    fn ponderhit(&mut self, start: Instant) -> Result<()> {
        let Some(mut pending) = self.pending_ponder.take() else {
            bail!("unsupported command ponderhit");
        };
        self.previous_search = None;
        pending.go.ponder = false;
        let budget = self.search_limits(&pending.go).limits.time;
        let _ = pending.hit_deadline.set(budget.and_then(|time| start.checked_add(time)));
        let mut previous = turn_start::Previous {
            ponder: Some(pending.timing),
            ..Default::default()
        };
        let result = self.join_for_turn(&mut previous, false);
        if let Err(error) = result {
            self.ponderhit_failed(start, &previous, Some(&error));
            return Ok(());
        }
        if self.runtime.is_none() {
            self.ponderhit_failed(start, &previous, None);
            return Ok(());
        }
        self.start_search(pending.go, start, true, previous)
    }

    fn ponderhit_failed(
        &self,
        start: Instant,
        previous: &turn_start::Previous,
        error: Option<&anyhow::Error>,
    ) {
        let mut output = self.search_output();
        if let Some(error) = error {
            output(&format!("info string Error: {error}"));
        }
        if self.display.debug_moves {
            output(&turn_start::line(start, true, previous, None));
        }
        output("bestmove resign");
    }

    fn search_output(&self) -> impl FnMut(&str) + Send + 'static + use<> {
        #[cfg(test)]
        let test_output = self.test_output.clone();
        move |line| {
            #[cfg(test)]
            if let Some(output) = &test_output {
                output(line);
                return;
            }
            output(line);
        }
    }

    fn start_search(
        &mut self,
        go: Go,
        received: Instant,
        ponderhit: bool,
        previous: turn_start::Previous,
    ) -> Result<()> {
        let runtime = self
            .runtime
            .take()
            .ok_or_else(|| anyhow::anyhow!("runtime was not initialized"))?;
        let previous = self.display.debug_moves.then(|| Arc::new(previous));
        let output = self.search_output();
        match self.spawn_search(go, runtime, Some(received), ponderhit, previous.clone(), output) {
            Ok(worker) => self.worker = Some(worker),
            Err(error) if ponderhit => self.ponderhit_failed(
                received,
                previous.as_deref().unwrap_or(&turn_start::Previous::default()),
                Some(&error),
            ),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn spawn_search<E: Evaluator + Send + 'static>(
        &mut self,
        go: Go,
        (mut evaluator, mut search, mut solver): Runtime<E>,
        received: Option<Instant>,
        ponderhit: bool,
        previous: Option<Arc<turn_start::Previous>>,
        mut output: impl FnMut(&str) + Send + 'static,
    ) -> Result<JoinHandle<WorkerResult<E>>> {
        #[cfg(test)]
        anyhow::ensure!(!self.fail_search_spawn, "injected search launch failure");
        let start = received.unwrap_or_else(Instant::now);
        let pondering = go.ponder;
        let infinite = go.infinite;
        let wait_ms = if go.has_node_limit() {
            0
        } else {
            self.root_mate_ms
        };
        let limits = self.search_limits(&go);
        let track = self.track_time && go.tracks_time(self.position.side_to_move());
        let mut position = self.position.clone();
        let mut history = self.history.clone();
        if !ponderhit {
            self.mate_cancel = solver.as_ref().map(|_| Arc::default());
        }
        // 確率 ponder でも、返せる詰み手は予想着手後の局面の手に限る。
        let mate_job = self
            .mate_cancel
            .as_ref()
            .filter(|_| !ponderhit)
            .map(|cancel| (self.position.clone(), self.history.clone(), cancel.clone()));
        let prediction = if pondering && self.stochastic_ponder {
            history.undo_last_move(&mut position)
        } else {
            None
        };
        let ponder_parent = prediction.map(|_| history.clone());
        let hit_deadline = Arc::new(OnceLock::new());
        let timing: Option<Arc<turn_start::SearchTiming>> =
            self.display.debug_moves.then(Arc::default);
        let pending = pondering.then(|| PendingPonder {
            go,
            hit_deadline: hit_deadline.clone(),
            timing: turn_start::Ponder {
                go: start,
                stochastic: prediction.is_some(),
            },
        });
        let active_timing = timing.clone();
        self.stop = Arc::new(AtomicBool::new(false));
        self.mcts_stop = Arc::new(AtomicBool::new(false));
        let stop = self.stop.clone();
        let mcts_stop = self.mcts_stop.clone();
        self.reporting_result.store(false, Ordering::Release);
        let reporting_result = self.reporting_result.clone();
        let batch_size = self.config.batch_size;
        let prefetch = self.config.prefetch_rows > 0;
        evaluator.set_count_duplicate_misses(
            self.count_duplicate_misses && self.cache_mib > 0 && batch_size > 1,
        );
        let display = OutputOptions {
            shared_tree: self.config.threads > 1,
            ..self.display
        };
        let reuse = self.reuse_subtree;
        if self.visit_limit > 0 {
            search.set_next_run_root_visit_limit(self.visit_limit);
        }
        let generation = self.tree_generation;
        let continue_ponder = ponderhit && self.ponder_parent.is_none();
        let interval = if prediction.is_some() {
            Duration::ZERO
        } else {
            self.pv_interval
        };
        let worker = thread::Builder::new().name("mcts".into()).stack_size(8 * 1024 * 1024).spawn(
            move || {
                evaluator.reset_stats();
                if let Some(timing) = &timing {
                    search.trace_next_turn_start(timing.search.clone());
                }
                if let Some(mate) = &mut solver {
                    if let Some((position, history, cancel)) = mate_job {
                        let stop_on_proof = prediction.is_none().then(|| mcts_stop.clone());
                        if let Err(error) =
                            mate.start(position, history, start, cancel, stop_on_proof)
                        {
                            output(&format!("info string Error: {error}"));
                            solver = None;
                        }
                    } else {
                        mate.resume(mcts_stop.clone());
                    }
                }
                search.start_next_run_at(start);
                if pondering {
                    search.set_ponder_deadline(hit_deadline.clone());
                }
                if continue_ponder {
                    search.continue_ponder_at_root(generation);
                } else if reuse || pondering || ponderhit {
                    search.reuse_for_next_run(generation);
                }
                search.set_variation_count(display.multi_pv);
                macro_rules! run_search {
                    ($evaluator:expr) => {
                        search.run_with_progress(
                            &mut position,
                            &mut history,
                            $evaluator,
                            limits,
                            &mcts_stop,
                            (interval, |progress| {
                                write_search_info(progress, start.elapsed(), display, &mut output)
                            }),
                        )
                    };
                }
                let result = if let Some(timing) = &timing {
                    let (restored, result) = evaluator
                        .with_inference_trace(timing.search.inference(), |traced| {
                            run_search!(traced)
                        });
                    evaluator = restored;
                    result
                } else {
                    run_search!(&mut evaluator)
                };
                if pondering {
                    while !stop.load(Ordering::Acquire) {
                        thread::park();
                    }
                }
                if hit_deadline.get().is_some() {
                    if let Err(error) = result {
                        output(&format!("info string Error: search failed: {error}"));
                    }
                    return ((evaluator, search, solver), None);
                }
                let mut pv = None;
                if let Some(mate) = &mut solver {
                    let wait_ms = if result.is_ok() { wait_ms } else { 0 };
                    match mate.finish(&stop, infinite && result.is_ok(), wait_ms, limits, start) {
                        Ok(proof) if prediction.is_none() => pv = proof,
                        Ok(_) => (),
                        Err(error) => {
                            output(&format!("info string Error: {error}"));
                            solver = None;
                        }
                    }
                }
                if let Some(pv) = &pv {
                    let rank = if display.multi_pv > 1 {
                        " multipv 1"
                    } else {
                        ""
                    };
                    let moves = pv.iter().map(|mv| mv.to_usi()).collect::<Vec<_>>().join(" ");
                    output(&format!("info{rank} score mate {} pv {moves}", pv.len()));
                }
                if infinite {
                    while !stop.load(Ordering::Acquire) {
                        thread::park();
                    }
                }
                let spent = start.elapsed();
                let sample = limits
                    .limits
                    .time
                    .filter(|_| track && (pv.is_some() || result.is_ok()))
                    .map(|time| (time, spent));
                let best = if let Some(pv) = pv {
                    bestmove_line(pv[0], &pv, display.ponder)
                } else {
                    match (result, prediction) {
                        (Ok(_), Some(predicted)) => {
                            position.do_move(predicted, position.gives_check(predicted));
                            history.push(&position);
                            let (best, value, line) =
                                search.reply_after(predicted, &position, &history);
                            final_bestmove(best, value, &line, display)
                        }
                        (Ok(result), None) => write_result_info(
                            &result,
                            display,
                            spent,
                            evaluator.stats(),
                            evaluator.allocated_bytes(),
                            batch_info(
                                batch_size,
                                evaluator.stats().nn_calls,
                                evaluator.nn_positions(),
                                search.batch_workspace_bytes(),
                                evaluator.batch_allocated_bytes(),
                            )
                            .into_iter()
                            .chain(
                                evaluator
                                    .duplicate_misses()
                                    .map(|n| format!("info string nn_batch_duplicate_misses {n}")),
                            )
                            .chain(prefetch.then(|| {
                                format!(
                                    "info string nn_prefetch_rows {}",
                                    search.parallel_stats().prefetched_rows
                                )
                            }))
                            .chain(move_diagnostics(&search, display))
                            .chain(
                                search
                                    .transposition_stats()
                                    .map(|stats| format!("info string transpositions {stats}")),
                            )
                            .chain(
                                ((display.shared_tree || reuse || ponderhit)
                                    && display.debug_moves)
                                    .then(|| {
                                        format!("info string tree {}", search.reuse_diagnostics())
                                    }),
                            ),
                            &mut output,
                        ),
                        (Err(error), _) => {
                            output(&format!("info string Error: search failed: {error}"));
                            "bestmove resign".into()
                        }
                    }
                };
                if let Some(timing) = timing.as_deref().filter(|_| !pondering) {
                    output(&turn_start::line(
                        start,
                        ponderhit,
                        previous.as_deref().unwrap_or(&turn_start::Previous::default()),
                        Some(timing),
                    ));
                }
                reporting_result.store(true, Ordering::Release);
                output(&best);
                ((evaluator, search, solver), sample)
            },
        )?;
        self.ponder_parent = ponder_parent;
        self.pending_ponder = pending;
        self.turn_timing = active_timing;
        Ok(worker)
    }
    #[cfg(test)]
    fn command(&mut self, command: &str) -> Result<bool> {
        self.command_at(command, Instant::now())
    }

    fn command_at(&mut self, command: &str, received: Instant) -> Result<bool> {
        let command = command.trim();
        match command.split_whitespace().next().unwrap_or("") {
            "usi" => {
                output("id name rshogi DL");
                output("id author rshogi contributors");
                for option in options::advertised() {
                    output(&format!("option name {}", option.declaration()));
                }
                output("usiok");
            }
            "isready" => {
                self.previous_search = None;
                if self.pending_ponder.is_none() {
                    self.tree_generation += 1;
                    self.retained_search = None;
                    if self.worker.as_ref().is_none_or(JoinHandle::is_finished)
                        || self.reporting_result.load(Ordering::Acquire)
                    {
                        self.initialize()?;
                        self.retained_search = None;
                        if let Some((_, search, _)) = &mut self.runtime {
                            search.clear_shared_tree();
                        }
                    }
                }
                self.search_output()("readyok");
            }
            "setoption" => self.option(command)?,
            "position" => {
                self.end_search(None)?;
                let (position, history) = parse_position(command)?;
                if let Some(previous) = &mut self.previous_search {
                    previous.position = Some(received);
                }
                let previous = self.ponder_parent.take();
                let continued = history.continues(previous.as_ref().unwrap_or(&self.history));
                if self.reuse_subtree && !continued {
                    self.tree_generation += 1;
                }
                if self.track_time && !continued {
                    self.time_usage = TimeUsage::default();
                }
                self.position = position;
                self.history = history;
            }
            "go" => self.go(command, received)?,
            "ponderhit" => self.ponderhit(received)?,
            "stop" if !self.reporting_result.load(Ordering::Acquire) && self.worker.is_some() => {
                if let Some(timing) = &self.turn_timing {
                    let _ = timing.stop_received.set(received);
                }
                self.end_search(Some(received))?;
            }
            "stop" => {}
            "usinewgame" | "gameover" => {
                self.previous_search = None;
                self.join(true)?;
                self.tree_generation += 1;
                self.time_usage = TimeUsage::default();
                self.retained_search = None;
                if let Some((evaluator, search, _)) = &mut self.runtime {
                    evaluator.clear();
                    search.clear_shared_tree();
                }
            }
            "quit" => {
                self.previous_search = None;
                return Ok(false);
            }
            "" => {}
            other => bail!("unsupported command {other}"),
        }
        Ok(true)
    }
}

fn write_search_info(
    result: &SearchResult,
    elapsed: Duration,
    display: OutputOptions,
    mut write: impl FnMut(&str),
) {
    let hashfull = if display.shared_tree {
        String::new()
    } else {
        format!(" hashfull {}", result.hashfull)
    };
    let millis = elapsed.as_millis().max(1);
    let nps = (u128::from(result.visits) * 1000 / millis).min(u128::from(u64::MAX));
    let mut line = |rank: Option<usize>, value: Option<f32>, visits: u64, pv: &[Move]| {
        let score = value.map_or_else(String::new, |q| {
            format!(" score cp {}", winrate_to_cp(q, display.coefficient))
        });
        let depth = pv.len();
        let pv = pv.iter().map(|m| m.to_usi()).collect::<Vec<_>>().join(" ");
        let rank = rank.map_or_else(String::new, |rank| format!(" multipv {rank}"));
        write(&format!(
            "info depth {depth}{rank}{score} nodes {visits} time {millis} nps {nps}{hashfull} pv {pv}"
        ));
    };
    if display.multi_pv > 1 && !result.variations.is_empty() {
        for (i, (candidate, pv)) in result.variations.iter().enumerate() {
            let score = candidate.value.filter(|_| candidate.visits > 0);
            line(Some(i + 1), score, candidate.new_visits, pv);
        }
        return;
    }
    let value = if display.from_best_move {
        result.best_move_value.unwrap_or(result.value)
    } else {
        result.value
    };
    line(None, Some(value), result.visits, &result.pv);
}

fn move_diagnostics(search: &Search, display: OutputOptions) -> impl Iterator<Item = String> + '_ {
    display
        .debug_moves
        .then_some(search)
        .into_iter()
        .flat_map(Search::root_move_stats)
        .map(move_info)
}

fn move_info(candidate: RootMoveStats) -> String {
    let q = candidate.value.map_or_else(|| "none".into(), |q| format!("{q:.6}"));
    format!(
        "info string move {} visits {} prior {:.6} q {q}",
        candidate.mv.to_usi(),
        candidate.visits,
        candidate.prior
    )
}

fn write_result_info(
    result: &SearchResult,
    display: OutputOptions,
    elapsed: Duration,
    stats: CacheStats,
    cache_bytes: usize,
    diagnostics: impl IntoIterator<Item = String>,
    mut write: impl FnMut(&str),
) -> String {
    write_search_info(result, elapsed, display, &mut write);
    let (memory_status, reached) = if display.shared_tree {
        ("shared_memory_limit", result.shared_memory_limit)
    } else {
        ("memory_full", result.memory_full)
    };
    write(&format!(
        "info string evaluations {} {memory_status} {reached} outcome {:?}",
        result.evaluations, result.outcome
    ));
    write(&format!(
        "info string nn_calls {} cache_hits {} cache_bytes {cache_bytes}",
        stats.nn_calls, stats.hits
    ));
    for line in diagnostics {
        write(&line);
    }
    final_bestmove(result.best_move, result.best_move_value, &result.pv, display)
}

fn final_bestmove(best: Move, value: Option<f32>, pv: &[Move], display: OutputOptions) -> String {
    let best = if value.is_some_and(|q| q < f32::from(display.resign_threshold) / 1000.0) {
        Move::NONE
    } else {
        best
    };
    bestmove_line(best, pv, display.ponder)
}

fn bestmove_line(best: Move, pv: &[Move], ponder: bool) -> String {
    if best == Move::NONE {
        return "bestmove resign".into();
    }
    if ponder
        && let [first, reply, ..] = pv
        && *first == best
    {
        return format!("bestmove {} ponder {}", best.to_usi(), reply.to_usi());
    }
    format!("bestmove {}", best.to_usi())
}

struct TimedCommand {
    line: String,
    received: Instant,
}

fn receive_commands(
    input: impl BufRead + Send + 'static,
) -> io::Result<std::sync::mpsc::Receiver<io::Result<TimedCommand>>> {
    let (sender, commands) = std::sync::mpsc::channel();
    // 終了時に次の標準入力を待たない。受信側が閉じれば送信も終わる。
    thread::Builder::new().name("usi-input".into()).spawn(move || {
        for line in input.lines() {
            let received = Instant::now();
            let failed = line.is_err();
            if sender.send(line.map(|line| TimedCommand { line, received })).is_err() || failed {
                break;
            }
        }
    })?;
    Ok(commands)
}

#[derive(Debug, PartialEq, Eq)]
enum InputEnd {
    Quit,
    Eof,
}

fn run_with_input(engine: &mut Engine, input: impl BufRead + Send + 'static) -> Result<InputEnd> {
    let commands = receive_commands(input)?;
    let result = (|| -> Result<InputEnd> {
        for command in commands {
            let TimedCommand { line, received } = command?;
            match engine.command_at(&line, received) {
                Ok(false) => return Ok(InputEnd::Quit),
                Ok(true) => {}
                Err(error) => {
                    output(&format!("info string Error: {error}"));
                    if line.split_whitespace().next() == Some("go") {
                        output("bestmove resign");
                    }
                }
            }
        }
        Ok(InputEnd::Eof)
    })();
    if matches!(result, Ok(InputEnd::Quit)) {
        return result;
    }
    let cleanup = engine.join(true);
    engine.runtime = None;
    engine.retained_root_mate = None;
    engine.retained_search = None;
    match (result, cleanup) {
        (Err(primary), Err(secondary)) => {
            Err(primary.context(format!("worker cleanup also failed: {secondary:#}")))
        }
        (Err(primary), _) => Err(primary),
        (Ok(end), cleanup) => cleanup.map(|()| end),
    }
}

fn run() -> Result<()> {
    let mut engine = Engine::new()?;
    if run_with_input(&mut engine, io::BufReader::new(io::stdin()))? == InputEnd::Quit {
        let deadline = Instant::now() + QUIT_GRACE;
        let code = engine.stop_for_quit();
        finish_quit(code, deadline);
    }
    Ok(())
}

fn finish_quit(code: u8, deadline: Instant) -> ! {
    let (pending, completion) = std::sync::mpsc::channel::<()>();
    // ロック取得や pipe への書き込みが止まっても、USI スレッドで終了期限を守れるようにする。
    let _ = thread::Builder::new().name("usi-quit-output".into()).spawn(move || {
        let _pending = pending;
        let mut stderr = io::stderr().lock();
        if code != 0 {
            let _ = writeln!(stderr, "search worker panicked");
        }
        let _ = stderr.flush();
        let mut stdout = io::stdout().lock();
        let _ = stdout.flush();
        exit_after_quit(code);
    });
    let _ = completion.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    exit_after_quit(code);
}

#[cfg(unix)]
fn exit_after_quit(code: u8) -> ! {
    // SAFETY: プロセスを終了するだけで、実行中のワーカーが所有する Rust の値には触れない。
    unsafe { libc::_exit(i32::from(code)) }
}

#[cfg(windows)]
fn exit_after_quit(code: u8) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: 自プロセスの擬似ハンドルを渡す。実行中のワーカーと競合する DLL の終了処理を避ける。
    unsafe { TerminateProcess(GetCurrentProcess(), u32::from(code)) };
    std::process::abort()
}

#[cfg(not(any(unix, windows)))]
fn exit_after_quit(code: u8) -> ! {
    std::process::exit(i32::from(code))
}

#[cfg(unix)]
fn exit_success_without_ort_teardown() -> Result<()> {
    // worker と session は run() で解放済み。ORT の process-global な終了処理だけを避ける。
    let stdout = io::stdout().flush();
    let stderr = io::stderr().flush();
    stdout.and(stderr)?;
    // SAFETY: worker/session 解放後、全出力を flush 済みで呼ぶ。_exit は残る
    // デストラクタを実行せずプロセスを終了し、新たなメモリ安全性の前提を要しない。
    unsafe { libc::_exit(0) }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    #[cfg(unix)]
    if let Err(error) = exit_success_without_ort_teardown() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::ensure;
    use rshogi_dl::{EncodedBatch, InputFormat};
    use std::sync::Mutex;

    fn search_info(result: &SearchResult, elapsed: Duration, display: OutputOptions) -> String {
        let mut lines = Vec::new();
        write_search_info(result, elapsed, display, |line| lines.push(line.to_owned()));
        lines.join("\n")
    }

    #[test]
    fn node_limit_counts_inherited_visits_and_go_nodes_counts_only_new_visits() -> Result<()> {
        let mut engine = shared_tree_test_engine(true)?;
        assert_eq!(engine.visit_limit, 10_000_000);
        engine.option("setoption name UCT_NodeLimit value 8")?;
        install_mate_test_runtime(&mut engine)?;
        let rx = capture_search_output(&mut engine);
        for (command, expected) in [("go nodes 3", 3), ("go nodes 12", 5), ("go nodes 12", 0)] {
            engine.command(command)?;
            engine.join(false)?;
            let lines: Vec<_> = rx.try_iter().collect();
            assert_eq!(
                reported_visits(only_line(&lines, |line| reported_visits(line).is_some())),
                Some(expected)
            );
            only_line(&lines, |line| line.starts_with("bestmove "));
        }

        engine.option("setoption name UCT_NodeLimit value 0")?;
        assert_eq!(engine.visit_limit, 0);
        install_mate_test_runtime(&mut engine)?;
        engine.command("go nodes 12")?;
        engine.join(false)?;
        let lines: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            reported_visits(only_line(&lines, |line| reported_visits(line).is_some())),
            Some(12)
        );
        Ok(())
    }

    #[test]
    fn score_options_change_only_the_displayed_score() -> Result<()> {
        let mut engine = Engine::new()?;
        let mut result = SearchResult {
            best_move: Move::NONE,
            value: 0.75,
            best_move_value: Some(0.25),
            visits: 20,
            evaluations: 20,
            outcome: None,
            pv: Vec::new(),
            variations: Vec::new(),
            hashfull: 5,
            memory_full: false,
            shared_memory_limit: false,
        };
        let time = Duration::from_millis(10);
        assert_eq!(
            search_info(&result, time, engine.display),
            "info depth 0 score cp 659 nodes 20 time 10 nps 2000 hashfull 5 pv "
        );
        engine.option("setoption name Eval_Coef value 285")?;
        assert!(search_info(&result, time, engine.display).contains(" score cp 313 "));
        engine.option("setoption name ScoreFromBestMove value true")?;
        assert!(search_info(&result, time, engine.display).contains(" score cp -313 "));
        result.best_move_value = None;
        assert!(search_info(&result, time, engine.display).contains(" score cp 313 "));
        Ok(())
    }

    #[test]
    fn progress_reports_completed_visits_and_stop_preserves_the_reported_pv() -> Result<()> {
        for batch_size in [1, 4] {
            let mut engine = Engine::new()?;
            engine.config.batch_size = batch_size;
            let mut search = Search::new(engine.config.clone())?;
            let mut fake = Fake {
                calls: Arc::default(),
                fail_batch: false,
            };
            let limit = rshogi_mcts::Limits {
                visits: 32,
                time: None,
            };
            let stop = AtomicBool::new(false);
            let baseline = search.run_with_progress(
                &mut engine.position,
                &mut engine.history,
                &mut fake,
                limit,
                &stop,
                (engine.pv_interval, |_| panic!("unexpected info")),
            )?;
            engine.option("setoption name PV_Interval value 1")?;
            assert_eq!(engine.pv_interval, Duration::from_millis(1));
            let mut reports = Vec::new();
            let result = search.run_with_progress(
                &mut engine.position,
                &mut engine.history,
                &mut fake,
                limit,
                &stop,
                (Duration::from_nanos(1), |snapshot| {
                    reports.push((snapshot.visits, snapshot.best_move, snapshot.pv.clone()));
                }),
            )?;
            assert!(!reports.is_empty());
            assert!(reports.windows(2).all(|w| w[0].0 < w[1].0));
            assert_eq!(
                (result.best_move, result.pv, result.visits, result.value),
                (baseline.best_move, baseline.pv, baseline.visits, baseline.value)
            );
            let mut last = None;
            let result = search.run_with_progress(
                &mut engine.position,
                &mut engine.history,
                &mut fake,
                limit,
                &stop,
                (Duration::from_nanos(1), |snapshot| {
                    last = Some((snapshot.visits, snapshot.best_move, snapshot.pv.clone()));
                    stop.store(true, Ordering::Relaxed);
                }),
            )?;
            assert_eq!(last, Some((result.visits, result.best_move, result.pv)));
        }
        Ok(())
    }

    #[test]
    fn candidate_output_uses_completed_edges_and_preserves_the_selected_move() -> Result<()> {
        let mut engine = Engine::new()?;
        for name in [
            "LeafDfpnNodesLimit",
            "RootDfpnNodesLimit",
            "RootDfpnTimeMillis",
        ] {
            engine.option(&format!("setoption name {name} value 0"))?;
        }
        let mut search = Search::new(engine.config.clone())?;
        let mut fake = Fake {
            calls: Arc::default(),
            fail_batch: false,
        };
        let limit = rshogi_mcts::Limits {
            visits: 2,
            time: None,
        };
        let stop = AtomicBool::new(false);
        let baseline =
            search.run(&mut engine.position, &mut engine.history, &mut fake, limit, &stop)?;
        let render = |result: &SearchResult, search: &Search, display| {
            let mut lines = Vec::new();
            let best = write_result_info(
                result,
                display,
                Duration::from_millis(10),
                CacheStats::default(),
                0,
                move_diagnostics(search, display),
                |line| lines.push(line.to_string()),
            );
            lines.push(best);
            lines
        };
        assert_eq!(
            render(&baseline, &search, engine.display),
            [
                "info depth 2 score cp 0 nodes 2 time 10 nps 200 hashfull 0 pv 1g1f 1c1d",
                "info string evaluations 2 memory_full false outcome None",
                "info string nn_calls 0 cache_hits 0 cache_bytes 0",
                "bestmove 1g1f",
            ]
        );
        engine.option("setoption name MultiPV value 3")?;
        engine.option("setoption name DebugMessage value true")?;
        search.set_variation_count(engine.display.multi_pv);
        let result =
            search.run(&mut engine.position, &mut engine.history, &mut fake, limit, &stop)?;
        assert_eq!(result.best_move, baseline.best_move);
        assert_eq!(result.pv, baseline.pv);
        let lines = render(&result, &search, engine.display);
        assert_eq!(
            lines[0],
            "info depth 2 multipv 1 score cp 0 nodes 1 time 10 nps 200 hashfull 0 pv 1g1f 1c1d"
        );
        assert_eq!(lines[1], "info depth 1 multipv 2 nodes 0 time 10 nps 200 hashfull 0 pv 2g2f");
        assert_eq!(lines[2], "info depth 1 multipv 3 nodes 0 time 10 nps 200 hashfull 0 pv 3g3f");
        assert_eq!(lines.iter().filter(|l| l.starts_with("info string move ")).count(), 30);
        assert!(
            lines
                .iter()
                .any(|l| l == "info string move 1g1f visits 1 prior 0.033333 q 0.500000")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "info string move 2g2f visits 0 prior 0.033333 q none")
        );
        assert_eq!(lines.last().unwrap(), "bestmove 1g1f");
        Ok(())
    }

    #[test]
    fn resignation_uses_only_a_visited_best_move_strictly_below_threshold() -> Result<()> {
        let mut engine = Engine::new()?;
        let mut result = SearchResult {
            best_move: engine.position.to_move(Move::from_usi("7g7f").unwrap()).unwrap(),
            value: 0.9,
            best_move_value: Some(0.0),
            visits: 10,
            evaluations: 10,
            outcome: None,
            pv: vec![],
            variations: vec![],
            hashfull: 0,
            memory_full: false,
            shared_memory_limit: false,
        };
        let last_line = |result: &SearchResult, display| {
            write_result_info(result, display, Duration::ZERO, CacheStats::default(), 0, [], |_| {})
        };
        assert_eq!(last_line(&result, engine.display), "bestmove 7g7f");
        engine.option("setoption name Resign_Threshold value 250")?;
        assert_eq!(last_line(&result, engine.display), "bestmove resign");
        result.value = 0.0;
        result.best_move_value = Some(0.25);
        assert_eq!(last_line(&result, engine.display), "bestmove 7g7f");
        result.best_move_value = None;
        assert_eq!(last_line(&result, engine.display), "bestmove 7g7f");
        engine.option("setoption name Resign_Threshold value 900")?;
        result.value = 0.8;
        result.outcome = Some(rshogi_mcts::Outcome::Win);
        result.best_move_value = Some(1.0);
        assert_eq!(last_line(&result, engine.display), "bestmove 7g7f");
        engine.display.from_best_move = true;
        let score = format!(" score cp {} ", winrate_to_cp(1.0, engine.display.coefficient));
        assert!(search_info(&result, Duration::ZERO, engine.display).contains(&score));
        engine.display.multi_pv = 2;
        result.variations.push((
            RootMoveStats {
                mv: result.best_move,
                visits: 5,
                new_visits: 5,
                prior: 1.0,
                value: result.best_move_value,
            },
            vec![result.best_move],
        ));
        assert!(
            search_info(&result, Duration::ZERO, engine.display)
                .contains(&format!("multipv 1{score}"))
        );
        result.variations[0].0.visits = 0;
        assert!(!search_info(&result, Duration::ZERO, engine.display).contains(" score "));
        result.outcome = Some(rshogi_mcts::Outcome::Loss);
        result.best_move_value = Some(0.0);
        assert_eq!(last_line(&result, engine.display), "bestmove resign");
        Ok(())
    }

    struct Fake {
        calls: Arc<Mutex<Vec<usize>>>,
        fail_batch: bool,
    }

    impl Evaluator for Fake {
        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }
        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(256)
        }
        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            self.calls.lock().unwrap().push(1);
            logits.fill(0.0);
            Ok(0.5)
        }
        fn evaluate_encoded_batch(
            &mut self,
            input: EncodedBatch<'_>,
            values: &mut [f32],
            policies: &mut [f32],
        ) -> Result<()> {
            self.calls.lock().unwrap().push(input.len());
            ensure!(!self.fail_batch, "unsupported runtime batch");
            values.fill(0.5);
            policies.fill(0.0);
            Ok(())
        }
    }

    #[test]
    fn mover_draw_after_whites_reply_reports_a_negative_score_for_black() -> Result<()> {
        for batch_size in [1, 4] {
            let mut engine = Engine::new()?;
            for option in [
                "setoption name MaxMovesToDraw value 2",
                "setoption name DrawValueMode value Mover",
                "setoption name Draw_Value_Black value 1000",
                "setoption name Draw_Value_White value 1000",
                &format!("setoption name DNN_Batch_Size value {batch_size}"),
            ] {
                engine.option(option)?;
            }
            let (mut pos, mut history) =
                parse_position("position sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
            let mut evaluator = Fake {
                calls: Arc::default(),
                fail_batch: false,
            };
            let result = Search::new(engine.config)?.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                rshogi_mcts::Limits {
                    visits: 512,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.visits, 512);
            assert_eq!(result.outcome, None);
            assert_eq!(result.evaluations, 6);
            // 根と先手の合法手 5 通りだけが NN の 0.5 を受け、後手の応手はすべて先手視点で 0。
            assert_eq!(result.value, 3.0 / 512.0);
            let info = search_info(&result, Duration::from_millis(1), engine.display);
            assert!(info.contains(" score cp -"), "{info}");
        }
        Ok(())
    }

    fn install_waiting_worker(engine: &mut Engine) -> Result<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        let observed_stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let stop = engine.stop.clone();
        stop.store(false, Ordering::Relaxed);
        let observed = observed_stop.clone();
        let completed = finished.clone();
        let (started, ready) = std::sync::mpsc::channel();
        engine.worker = Some(thread::spawn(move || -> WorkerResult {
            started.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !stop.load(Ordering::Relaxed) {
                assert!(Instant::now() < deadline, "worker did not receive stop");
                thread::park_timeout(Duration::from_millis(1));
            }
            observed.store(true, Ordering::Relaxed);
            completed.store(true, Ordering::Relaxed);
            panic!("fake search worker panicked");
        }));
        if let Err(error) = ready.recv_timeout(Duration::from_secs(5)) {
            let _ = engine.join(true);
            return Err(error.into());
        }
        Ok((observed_stop, finished))
    }

    #[test]
    fn isready_joins_a_worker_reporting_bestmove_before_its_thread_returns() -> Result<()> {
        let mut engine = Engine::new()?;
        let (observed_stop, _) = install_waiting_worker(&mut engine)?;
        let generation = engine.tree_generation;
        engine.command("isready")?;
        assert_ne!(engine.tree_generation, generation);
        assert!(!observed_stop.load(Ordering::Relaxed));
        engine.reporting_result.store(true, Ordering::Release);
        assert!(!engine.worker.as_ref().unwrap().is_finished());
        assert_eq!(engine.command("isready").unwrap_err().to_string(), "search worker panicked");
        assert!(observed_stop.load(Ordering::Relaxed));
        assert!(engine.worker.is_none());
        Ok(())
    }

    #[test]
    fn usi_game_boundaries_and_option_changes_discard_completed_visits() -> Result<()> {
        let mut engine = Engine::new()?;
        assert!(!engine.reuse_subtree);
        engine.command("setoption name ReuseSubtree value true")?;
        assert!(engine.reuse_subtree);
        let mut search = Search::new(engine.config.clone())?;
        let mut fake = Fake {
            calls: Default::default(),
            fail_batch: false,
        };
        let mut run = |engine: &mut Engine, visits| -> Result<usize> {
            search.reuse_for_next_run(engine.tree_generation);
            search.run(
                &mut engine.position,
                &mut engine.history,
                &mut fake,
                rshogi_mcts::Limits { visits, time: None },
                &engine.stop,
            )?;
            Ok(search.root_move_visits().count())
        };
        for command in [
            "usinewgame",
            "gameover win",
            "setoption name C_init value 180",
            "setoption name InferenceThreads value 2",
            "setoption name DNN_Model value next.onnx",
        ] {
            engine.stop.store(false, Ordering::Relaxed);
            assert!(run(&mut engine, 32)? > 0);
            assert!(run(&mut engine, 0)? > 0);
            engine.command(command)?;
            assert_eq!(run(&mut engine, 0)?, 0, "{command}");
        }
        Ok(())
    }

    #[test]
    fn ready_and_game_boundaries_retire_the_shared_tree_before_the_next_go() -> Result<()> {
        let mut engine = shared_tree_test_engine(true)?;
        let rx = capture_search_output(&mut engine);
        for command in [
            "isready",
            "usinewgame",
            "gameover draw",
            "setoption name TreeMemoryMB value 2",
        ] {
            let generation = engine.tree_generation;
            engine.command("go nodes 32")?;
            engine.join(false)?;
            let lines: Vec<_> = rx.try_iter().collect();
            only_line(&lines, |line| line.starts_with("bestmove "));
            let (_, search, _) = engine.runtime.as_ref().unwrap();
            assert!(search.root_move_visits().count() > 0);

            engine.command(command)?;
            assert_ne!(engine.tree_generation, generation);
            if command == "isready" {
                assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["readyok"]);
            }
            if command.starts_with("setoption ") {
                assert!(engine.runtime.is_none());
                install_mate_test_runtime(&mut engine)?;
            }
            let (_, search, _) = engine.runtime.as_ref().unwrap();
            assert_eq!(search.root_move_stats().count(), 0);
            engine.shared_tree_memory.drain();
            assert_eq!(engine.shared_tree_memory.diagnostics().total_bytes, 0);
        }
        Ok(())
    }

    #[test]
    fn bestmove_keeps_the_root_until_the_next_go() -> Result<()> {
        let mut engine = Engine::new()?;
        for option in [
            "TreeMemoryMB value 2",
            "DNN_Batch_Size value 8",
            "UCT_Threads value 2",
            "InferenceSlots value 2",
            "ReuseSubtree value true",
            "MovePathSubtreeReuse value true",
            "RootMateSearch value false",
            "USI_Ponder value true",
        ] {
            engine.option(&format!("setoption name {option}"))?;
        }
        engine.display.debug_moves = true;
        install_mate_test_runtime(&mut engine)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let runtime = engine.runtime.take().unwrap();
        engine.worker = Some(engine.spawn_search(
            Go::parse("go nodes 512")?,
            runtime,
            None,
            false,
            None,
            move |line| tx.send(line.to_owned()).unwrap(),
        )?);
        let best = rx.iter().find(|line| line.starts_with("bestmove ")).expect("bestmove");
        engine.join(true)?;
        let parts: Vec<_> = best.split_whitespace().collect();
        let [_, played, "ponder", reply] = parts.as_slice() else {
            panic!("{best}");
        };
        let (_, search, _) = engine.runtime.as_ref().unwrap();
        assert!(search.root_move_visits().any(|(mv, _)| mv.to_usi() == *played), "{best}");
        assert!(rx.try_recv().is_err());

        engine.command(&format!("position startpos moves {played} {reply}"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let runtime = engine.runtime.take().unwrap();
        engine.worker = Some(engine.spawn_search(
            Go::parse("go nodes 8")?,
            runtime,
            None,
            false,
            None,
            move |line| tx.send(line.to_owned()).unwrap(),
        )?);
        engine.join(false)?;
        let lines: Vec<_> = rx.into_iter().collect();
        let info = only_line(&lines, |line| reported_visits(line).is_some());
        assert!(!info.split_whitespace().any(|word| word == "hashfull"), "{info}");
        assert!(
            lines.iter().any(|line| {
                line.strip_prefix("info string tree inherited_visits=")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|visits| visits.parse::<u64>().ok())
                    .is_some_and(|visits| visits > 0)
            }),
            "{lines:?}"
        );
        Ok(())
    }

    #[test]
    fn background_mate_threads_end_with_stop_ponderhit_and_quit() -> Result<()> {
        for threads in [1, 2] {
            for finish in ["stop", "ponderhit", "quit"] {
                let mut engine = shared_tree_test_engine(false)?;
                for option in [
                    format!("UCT_Threads value {threads}"),
                    "PV_Mate_Search_Threads value 1".to_owned(),
                    "RootChildMateSearchThreads value 1".to_owned(),
                    "RootChildMateSearchNodes value 2000000".to_owned(),
                ] {
                    engine.option(&format!("setoption name {option}"))?;
                }
                install_mate_test_runtime(&mut engine)?;
                engine.display.ponder = true;
                let rx = capture_search_output(&mut engine);
                // 黒の飛角だけでは、根の子の df-pn が 200 万ノード以内に終わらない。
                engine.command("position sfen 4k4/9/9/9/9/9/9/9/4K4 w RB 1")?;
                engine.command(if finish == "ponderhit" {
                    "go ponder btime 0 wtime 0 byoyomi 100"
                } else {
                    "go infinite"
                })?;
                thread::sleep(Duration::from_millis(300));
                let start = Instant::now();
                match finish {
                    "quit" => assert_eq!(engine.stop_for_quit(), 0),
                    command => {
                        engine.command(command)?;
                        engine.join(false)?;
                        let lines: Vec<_> = rx.try_iter().collect();
                        only_line(&lines, |line| line.starts_with("bestmove "));
                    }
                }
                // 打ち切らなければ根の子の df-pn は数秒かかる。
                assert!(start.elapsed() < Duration::from_millis(1500), "{threads} {finish}");
            }
        }
        Ok(())
    }

    fn shared_tree_test_engine(move_path_subtree_reuse: bool) -> Result<Engine> {
        let mut engine = Engine::new()?;
        for option in [
            "TreeMemoryMB value 1",
            "DNN_Batch_Size value 4",
            "UCT_Threads value 2",
            "InferenceSlots value 2",
            "ReuseSubtree value true",
            "RootMateSearch value false",
        ] {
            engine.option(&format!("setoption name {option}"))?;
        }
        engine.option(&format!(
            "setoption name MovePathSubtreeReuse value {move_path_subtree_reuse}"
        ))?;
        install_mate_test_runtime(&mut engine)?;
        Ok(engine)
    }

    #[test]
    fn isready_during_ponder_preserves_root_statistics_through_hit() -> Result<()> {
        let parent = "position sfen k8/9/9/9/9/9/6b1r/9/8K b - 1";
        let predicted = format!("{parent} moves 1i2i");
        for stochastic in [false, true] {
            let mut engine = shared_tree_test_engine(true)?;
            engine.display.ponder = true;
            engine.display.debug_moves = true;
            engine.stochastic_ponder = stochastic;
            let rx = capture_search_output(&mut engine);
            engine.command(&predicted)?;
            engine.command("go nodes 2")?;
            engine.join(false)?;
            let (_, search, _) = engine.runtime.as_ref().unwrap();
            let expected_edges: Vec<_> = search.root_move_diagnostics().collect();
            assert_eq!(expected_edges.iter().map(|edge| edge.2).sum::<u64>(), 1);
            if stochastic {
                engine.command(parent)?;
                engine.command("go nodes 3")?;
                engine.join(false)?;
                let (_, search, _) = engine.runtime.as_ref().unwrap();
                let moves: Vec<_> = search.root_move_visits().collect();
                assert_eq!(moves.len(), 1);
                assert_eq!(moves[0].0.to_usi(), "1i2i");
                assert_eq!(moves[0].1, 2);
                engine.command(&predicted)?;
            }
            rx.try_iter().for_each(drop);
            // 探索を追加すると、hit による継承と新規訪問を区別できない。
            engine.visit_limit = 1;
            engine.command("go ponder nodes 128")?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let timing = &engine.turn_timing.as_ref().unwrap().search;
            while timing.root().is_none() {
                assert!(Instant::now() < deadline, "ponder root preparation");
                thread::yield_now();
            }
            let generation = engine.tree_generation;
            engine.command("isready")?;
            assert_eq!(engine.tree_generation, generation);
            assert!(engine.pending_ponder.is_some());
            engine.command("ponderhit")?;
            engine.join(false)?;

            let lines: Vec<_> = rx.try_iter().collect();
            let ready = lines.iter().position(|line| line == "readyok").unwrap();
            let best = only_line(&lines, |line| line.starts_with("bestmove "));
            assert_eq!(lines.last().unwrap(), best);
            assert!(ready < lines.len() - 1);
            let trace = only_line(&lines, |line| line.starts_with("info string turn_start "));
            assert_eq!(diagnostic_field(trace, "inherited_visits"), "2");
            let pv = only_line(&lines, |line| reported_visits(line).is_some());
            assert_eq!(reported_visits(pv), Some(0));
            let (_, search, _) = engine.runtime.as_ref().unwrap();
            assert_eq!(search.root_move_diagnostics().collect::<Vec<_>>(), expected_edges);
            assert_eq!(
                diagnostic_field(trace, "mode"),
                if stochastic {
                    "stochastic_hit"
                } else {
                    "ponder_hit"
                }
            );
        }
        Ok(())
    }

    #[test]
    fn infinite_keeps_the_root_for_the_next_search() -> Result<()> {
        use std::sync::mpsc;

        let mut engine = shared_tree_test_engine(false)?;
        engine.visit_limit = 64;
        engine.pv_interval = Duration::from_nanos(1);
        let go = Go::parse("go infinite")?;
        assert!(engine.search_limits(&go).limits.visits > 64);
        let runtime = engine.runtime.take().unwrap();
        let (output, lines) = mpsc::channel();
        engine.worker = Some(engine.spawn_search(go, runtime, None, false, None, move |line| {
            output.send(line.to_owned()).unwrap()
        })?);
        loop {
            let line = lines.recv_timeout(Duration::from_secs(2))?;
            assert!(!line.starts_with("bestmove "), "{line}");
            if reported_visits(&line).is_some_and(|visits| visits > 0) {
                break;
            }
        }
        engine.join(true)?;
        let lines: Vec<_> = lines.into_iter().collect();
        let visits = lines.iter().filter_map(|line| reported_visits(line)).next_back().unwrap();
        assert!((1..=64).contains(&visits));
        let best = lines
            .into_iter()
            .find_map(|line| {
                line.strip_prefix("bestmove ")?.split_whitespace().next().map(str::to_owned)
            })
            .unwrap();
        let (evaluator, search, _) = engine.runtime.as_mut().unwrap();
        assert!(search.root_move_stats().any(|edge| edge.mv.to_usi() == best));
        search.reuse_for_next_run(engine.tree_generation);
        search.run(
            &mut engine.position,
            &mut engine.history,
            evaluator,
            rshogi_mcts::Limits {
                visits: 0,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        assert!(search.root_move_stats().any(|edge| edge.mv.to_usi() == best));
        Ok(())
    }

    #[test]
    fn go_clock_includes_position_waiting_to_join_the_previous_search() -> Result<()> {
        use std::sync::mpsc;

        let mut engine = Engine::new()?;
        for option in [
            "TreeMemoryMB value 2",
            "DNN_Batch_Size value 8",
            "UCT_Threads value 2",
            "InferenceSlots value 2",
            "ReuseSubtree value true",
            "MovePathSubtreeReuse value true",
            "RootMateSearch value false",
            "USI_Ponder value true",
        ] {
            engine.option(&format!("setoption name {option}"))?;
        }
        engine.overhead = 0;
        install_mate_test_runtime(&mut engine)?;
        let (bestmove, best) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let runtime = engine.runtime.take().unwrap();
        engine.worker = Some(engine.spawn_search(
            Go::parse("go nodes 512")?,
            runtime,
            None,
            false,
            None,
            move |line| {
                if line.starts_with("bestmove ") {
                    bestmove.send(line.to_owned()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            },
        )?);
        let line = best.recv_timeout(Duration::from_secs(5))?;
        let parts: Vec<_> = line.split_whitespace().collect();
        let [_, played, "ponder", reply] = parts.as_slice() else {
            panic!("{line}");
        };
        let input =
            io::Cursor::new(format!("position startpos moves {played} {reply}\ngo movetime 100\n"));
        let commands = receive_commands(input)?;
        let position = commands.recv_timeout(Duration::from_secs(5))??;
        let go = commands.recv_timeout(Duration::from_secs(5))??;
        let go_received = go.received;

        let stop = engine.stop.clone();
        let unblock = thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(5);
            while !stop.load(Ordering::Acquire) {
                assert!(Instant::now() < limit, "position did not join the worker");
                thread::yield_now();
            }
            thread::sleep(Duration::from_millis(120).saturating_sub(go_received.elapsed()));
            release.send(()).unwrap();
        });
        let (tx, rx) = mpsc::channel();
        engine.display.debug_moves = true;
        engine.test_output = Some(Arc::new(move |line| tx.send(line.to_owned()).unwrap()));
        let positioned = engine.command_at(&position.line, position.received);
        unblock.join().unwrap();
        positioned?;
        engine.command_at(&go.line, go.received)?;
        engine.join(false)?;

        let line = rx.try_iter().find(|line| line.starts_with("info string turn_start ")).unwrap();
        let field = |name| diagnostic_field(&line, name);
        assert_eq!(field("mode"), "go");
        assert!(field("join_us").parse::<u128>()? >= 100_000, "{line}");
        assert_eq!(field("go_wait_us"), field("join_us"));
        assert_eq!(field("first_leaf_us"), "-");
        assert_eq!(field("first_submit_us"), "-");

        let (_, search, _) = engine.runtime.as_ref().unwrap();
        assert!(search.root_move_stats().count() > 0);
        assert!(field("inherited_visits").parse::<u64>()? > 0, "{line}");
        assert_eq!(rx.try_iter().filter(|line| line.starts_with("bestmove ")).count(), 1);
        Ok(())
    }

    #[test]
    fn input_error_stops_and_joins_worker_without_losing_its_source() -> Result<()> {
        let mut engine = Engine::new()?;
        let (observed_stop, finished) = install_waiting_worker(&mut engine)?;
        let result = run_with_input(&mut engine, io::Cursor::new([0xff, b'\n']));
        let joined = engine.worker.is_none();
        let observed = observed_stop.load(Ordering::Relaxed);
        let completed = finished.load(Ordering::Relaxed);
        if engine.worker.is_some() {
            let _ = engine.join(true);
        }
        let error = result.unwrap_err();
        assert!(joined && observed && completed);
        assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), io::ErrorKind::InvalidData);
        assert!(format!("{error:#}").contains("search worker panicked"));
        Ok(())
    }

    #[test]
    fn input_error_without_worker_preserves_the_io_error() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.stop.store(false, Ordering::Relaxed);
        let error = run_with_input(&mut engine, io::Cursor::new([0xff, b'\n'])).unwrap_err();
        assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), io::ErrorKind::InvalidData);
        assert!(engine.stop.load(Ordering::Relaxed));
        assert!(engine.worker.is_none());
        Ok(())
    }

    #[test]
    fn eof_reports_worker_panic_when_input_succeeded() -> Result<()> {
        let mut engine = Engine::new()?;
        let (observed_stop, finished) = install_waiting_worker(&mut engine)?;
        let result = run_with_input(&mut engine, io::Cursor::new([]));
        let joined = engine.worker.is_none();
        let observed = observed_stop.load(Ordering::Relaxed);
        let completed = finished.load(Ordering::Relaxed);
        if engine.worker.is_some() {
            let _ = engine.join(true);
        }
        let error = result.unwrap_err();
        assert!(joined && observed && completed);
        assert_eq!(error.to_string(), "search worker panicked");
        assert!(error.downcast_ref::<io::Error>().is_none());
        Ok(())
    }

    #[test]
    fn quit_returns_failure_for_worker_panic_without_waiting_for_input_eof() -> Result<()> {
        use std::sync::mpsc;

        let mut engine = shared_tree_test_engine(true)?;
        let _search_output = capture_search_output(&mut engine);
        engine.command("go nodes 8")?;
        engine.join(false)?;
        let (_, search, _) = engine.runtime.take().unwrap();
        install_mate_test_runtime(&mut engine)?;
        engine.retained_search = Some(search);
        assert!(engine.shared_tree_memory.diagnostics().total_bytes > 0);
        let (observed_stop, finished) = install_waiting_worker(&mut engine)?;

        let (reader, mut writer) = io::pipe()?;
        writer.write_all(b"quit\n")?;
        let result = thread::scope(|scope| {
            let (done, result) = mpsc::channel();
            let engine = &mut engine;
            scope.spawn(move || {
                let outcome = run_with_input(engine, io::BufReader::new(reader)).map(|end| {
                    assert_eq!(end, InputEnd::Quit);
                    engine.stop_for_quit()
                });
                let _ = done.send(outcome);
            });
            let outcome = result.recv_timeout(Duration::from_secs(5));
            drop(writer);
            outcome
        })?;
        assert_eq!(result?, 1);
        assert!(observed_stop.load(Ordering::Relaxed));
        assert!(finished.load(Ordering::Relaxed));
        assert!(engine.worker.is_none());
        assert!(engine.runtime.is_some());
        assert!(engine.retained_search.is_some());
        assert!(engine.shared_tree_memory.diagnostics().total_bytes > 0);
        Ok(())
    }

    #[test]
    fn quit_stops_waiting_while_search_is_still_running() -> Result<()> {
        use std::sync::mpsc;

        let mut engine = Engine::new()?;
        let mate_cancel = Arc::new(AtomicBool::new(false));
        engine.mate_cancel = Some(mate_cancel.clone());
        let (entered, waiting) = mpsc::sync_channel(0);
        let (resume, blocked) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        engine.worker = Some(thread::spawn(move || {
            entered.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            finished.send(()).unwrap();
            panic!("fake search worker finished");
        }));

        waiting.recv_timeout(Duration::from_secs(5))?;
        let started = Instant::now();
        assert_eq!(run_with_input(&mut engine, io::Cursor::new(b"quit\n"))?, InputEnd::Quit);
        assert_eq!(engine.stop_for_quit(), 0);
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(1), "quit took {elapsed:?}");
        assert!(engine.stop.load(Ordering::Relaxed));
        assert!(engine.mcts_stop.load(Ordering::Relaxed));
        assert!(mate_cancel.load(Ordering::Relaxed));
        assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Empty));
        resume.send(())?;
        done.recv_timeout(Duration::from_secs(5))?;
        Ok(())
    }

    #[test]
    fn recoverable_command_error_keeps_reading_and_eof_stops_cleanly() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.stop.store(false, Ordering::Relaxed);
        run_with_input(
            &mut engine,
            io::Cursor::new(
                b"setoption name DNN_Batch_Size value 0\nsetoption name DNN_Batch_Size value 4\n",
            ),
        )?;
        assert_eq!(engine.config.batch_size, 4);
        assert!(engine.stop.load(Ordering::Relaxed));
        assert!(engine.worker.is_none());
        Ok(())
    }

    fn reported_visits(line: &str) -> Option<u64> {
        line.strip_prefix("info depth ")?
            .split_whitespace()
            .skip_while(|&word| word != "nodes")
            .nth(1)?
            .parse()
            .ok()
    }

    fn diagnostic_field<'a>(line: &'a str, name: &str) -> &'a str {
        line.split_whitespace()
            .filter_map(|word| word.split_once('='))
            .find_map(|(key, value)| (key == name).then_some(value))
            .unwrap_or_else(|| panic!("missing {name}: {line}"))
    }

    #[test]
    fn turn_start_reports_regular_go_and_both_ponder_modes() -> Result<()> {
        for (mode, ponder) in [
            ("go", None),
            ("ponder_hit", Some((false, true))),
            ("ponder_miss", Some((false, false))),
            ("stochastic_hit", Some((true, true))),
            ("stochastic_miss", Some((true, false))),
        ] {
            let mut engine = shared_tree_test_engine(true)?;
            engine.display.ponder = true;
            engine.display.debug_moves = true;
            engine.stochastic_ponder = ponder.is_some_and(|(stochastic, _)| stochastic);
            engine.pv_interval = Duration::from_nanos(1);
            let rx = capture_search_output(&mut engine);
            let position = "position startpos moves 7g7f 3c3d";
            engine.command(position)?;

            if let Some((stochastic, hit)) = ponder {
                engine.command("go ponder nodes 4")?;
                if !stochastic {
                    loop {
                        let line = rx.recv_timeout(Duration::from_secs(5))?;
                        assert!(!line.starts_with("bestmove "), "{line}");
                        if reported_visits(&line).is_some_and(|visits| visits > 0) {
                            break;
                        }
                    }
                }
                if hit {
                    engine.command("ponderhit")?;
                } else {
                    let queued = stochastic.then(|| Instant::now() - Duration::from_millis(1));
                    let received = queued.unwrap_or_else(Instant::now);
                    engine.command_at("stop", received)?;
                    let old: Vec<_> = rx.try_iter().collect();
                    assert_eq!(old.iter().filter(|l| l.starts_with("bestmove ")).count(), 1);
                    assert!(!old.iter().any(|l| l.starts_with("info string turn_start ")));
                    let position_received =
                        queued.map_or_else(Instant::now, |stop| stop + Duration::from_micros(1));
                    let replacement = "position startpos moves 7g7f 8c8d";
                    engine.command_at(replacement, position_received)?;
                    let go_received =
                        queued.map_or_else(Instant::now, |stop| stop + Duration::from_micros(2));
                    engine.command_at("go nodes 2", go_received)?;
                }
            } else {
                engine.command("go nodes 2")?;
            }
            engine.join(false)?;
            let lines: Vec<_> = rx.try_iter().collect();
            assert_eq!(lines.iter().filter(|l| l.starts_with("bestmove ")).count(), 1, "{mode}");
            let expected = if ponder.is_some_and(|(_, hit)| hit) {
                4
            } else {
                2
            };
            assert_eq!(
                lines.iter().filter_map(|line| reported_visits(line)).next_back(),
                Some(expected)
            );
            let line = only_line(&lines, |line| line.starts_with("info string turn_start "));
            assert!(
                lines.windows(2).any(|pair| pair[0] == line && pair[1].starts_with("bestmove "))
            );
            let field = |name| diagnostic_field(line, name);
            assert_eq!(field("mode"), mode);
            let time = |name| field(name).parse::<u128>().unwrap();
            assert!(time("root_prepare_us") <= time("root_ready_us"));
            assert!(
                time("root_transition_us") <= time("root_ready_us") - time("root_prepare_us") + 1
            );
            assert!(time("root_ready_us") <= time("first_leaf_us"));
            assert!(time("first_leaf_us") <= time("first_submit_us"));
            assert!(time("first_submit_us") <= time("first_ready_us"));
            if mode == "ponder_hit" {
                assert!(time("inherited_visits") > 0);
            }
            match ponder {
                Some((_, true)) => {
                    assert_eq!(field("ponderhit_us"), "0");
                    assert_eq!(field("go_us"), "-");
                    assert!(time("join_us") <= time("root_ready_us"));
                    assert_eq!(time("start_to_ready_us"), time("first_ready_us"));
                }
                Some((stochastic, false)) => {
                    assert_eq!(field("stop_us"), "0");
                    assert!(time("position_us") <= time("go_us"));
                    if stochastic {
                        assert!(time("go_wait_us") > 0);
                    } else {
                        assert!(time("join_us") <= time("position_us"));
                        assert_eq!(field("go_wait_us"), "0");
                    }
                    let prepare_from = time("go_us").max(time("join_us"));
                    assert!(
                        time("go_prepare_us").abs_diff(time("root_ready_us") - prepare_from) <= 1
                    );
                    assert!(
                        time("start_to_ready_us").abs_diff(time("first_ready_us") - time("go_us"))
                            <= 1
                    );
                }
                None => assert_eq!(field("go_us"), "0"),
            }
        }
        Ok(())
    }

    #[test]
    fn turn_start_stays_silent_with_debug_message_disabled() -> Result<()> {
        let mut engine = shared_tree_test_engine(false)?;
        let rx = capture_search_output(&mut engine);
        engine.command("go nodes 3")?;
        engine.join(false)?;
        let lines: Vec<_> = rx.try_iter().collect();
        assert_eq!(lines.iter().filter_map(|line| reported_visits(line)).next_back(), Some(3));
        assert!(!lines.iter().any(|line| line.starts_with("info string turn_start ")));
        Ok(())
    }

    fn capture_search_output(engine: &mut Engine) -> std::sync::mpsc::Receiver<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        engine.test_output = Some(Arc::new(move |line| tx.send(line.to_owned()).unwrap()));
        rx
    }

    fn only_line(lines: &[String], matches: impl Fn(&str) -> bool) -> &str {
        let mut matching = lines.iter().filter(|line| matches(line));
        let line = matching.next().unwrap_or_else(|| panic!("{lines:?}"));
        assert!(matching.next().is_none(), "{lines:?}");
        line
    }

    #[test]
    fn inherited_visit_limit_returns_one_pv_and_bestmove_without_new_visits() -> Result<()> {
        for mode in ["ponder_hit", "ponder_miss", "go"] {
            let mut engine = shared_tree_test_engine(true)?;
            engine.display.ponder = true;
            engine.display.debug_moves = true;
            let rx = capture_search_output(&mut engine);
            if mode == "go" {
                engine.command("go nodes 128")?;
                engine.join(false)?;
                let warmup: Vec<_> = rx.try_iter().collect();
                let best = only_line(&warmup, |line| line.starts_with("bestmove "));
                let played = best.split_whitespace().nth(1).unwrap();
                engine.command(&format!("position startpos moves {played}"))?;
            } else {
                engine.pv_interval = Duration::from_nanos(1);
                engine.command("go ponder nodes 128")?;
                loop {
                    let line = rx.recv_timeout(Duration::from_secs(5))?;
                    assert!(!line.starts_with("bestmove "), "{line}");
                    if let Some((_, pv)) = line.split_once(" pv ")
                        && pv.split_whitespace().count() >= 3
                    {
                        if mode == "ponder_miss" {
                            let played = pv.split_whitespace().next().unwrap();
                            engine.command(&format!("position startpos moves {played}"))?;
                            let old: Vec<_> = rx.try_iter().collect();
                            assert_eq!(
                                old.iter().filter(|l| l.starts_with("bestmove ")).count(),
                                1
                            );
                        }
                        break;
                    }
                }
            }
            let ponder_output = rx;
            let rx = capture_search_output(&mut engine);
            engine.visit_limit = 1;
            engine.pv_interval = Duration::ZERO;
            engine.command(match mode {
                "ponder_hit" => "ponderhit",
                "ponder_miss" => "go nodes 8",
                _ => "go infinite",
            })?;
            if mode == "go" {
                let deadline = Instant::now() + Duration::from_secs(5);
                let timing = &engine.turn_timing.as_ref().unwrap().search;
                while timing.root().is_none() {
                    assert!(Instant::now() < deadline, "infinite root preparation");
                    thread::yield_now();
                }
                assert!(rx.try_recv().is_err());
                engine.command("stop")?;
            }
            engine.join(false)?;
            if mode == "ponder_hit" {
                assert!(!ponder_output.try_iter().any(|line| line.starts_with("bestmove ")));
            }
            let lines: Vec<_> = rx.try_iter().collect();
            let best = only_line(&lines, |l| l.starts_with("bestmove "));
            let pv = only_line(&lines, |l| reported_visits(l).is_some() && l.contains(" pv "));
            assert_eq!(reported_visits(pv), Some(0), "{mode}: {pv}");
            assert_eq!(
                pv.split_once(" pv ").unwrap().1.split_whitespace().next(),
                best.split_whitespace().nth(1),
                "{mode}: {lines:?}"
            );
            let line = only_line(&lines, |l| l.starts_with("info string turn_start "));
            let field = |name| diagnostic_field(line, name);
            assert_eq!(field("mode"), mode);
            assert_eq!(field("stop_us"), "-");
            assert_eq!(field("first_submit_us"), "-");
            assert!(field("inherited_visits").parse::<u64>()? > 0, "{line}");
        }
        Ok(())
    }

    fn assert_failed_ponderhit(lines: &[String]) {
        assert_eq!(only_line(lines, |l| l.starts_with("bestmove ")), "bestmove resign");
        let trace = only_line(lines, |l| l.starts_with("info string turn_start mode=ponder_hit "));
        assert_eq!(diagnostic_field(trace, "first_ready_us"), "-");
    }

    #[test]
    fn ponderhit_join_or_launch_failure_returns_one_bestmove() -> Result<()> {
        for fail_join in [false, true] {
            let mut engine = shared_tree_test_engine(false)?;
            engine.display.ponder = true;
            engine.display.debug_moves = true;
            engine.pv_interval = Duration::from_nanos(1);
            let (tx, rx) = std::sync::mpsc::channel();
            engine.test_output = Some(Arc::new(move |line| {
                tx.send(line.to_owned()).unwrap();
                assert!(!fail_join || reported_visits(line).is_none(), "injected ponder panic");
            }));
            engine.command("go ponder nodes 4")?;
            if fail_join {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !engine.worker.as_ref().unwrap().is_finished() {
                    assert!(Instant::now() < deadline, "ponder failure");
                    thread::yield_now();
                }
            } else {
                loop {
                    let line = rx.recv_timeout(Duration::from_secs(5))?;
                    if reported_visits(&line).is_some() {
                        break;
                    }
                }
                assert!(engine.shared_tree_memory.diagnostics().total_bytes > 0);
                engine.fail_search_spawn = true;
            }
            engine.command("ponderhit")?;
            assert_failed_ponderhit(&rx.try_iter().collect::<Vec<_>>());
            engine.shared_tree_memory.drain();
            assert_eq!(engine.shared_tree_memory.diagnostics().total_bytes, 0);
        }
        Ok(())
    }

    #[test]
    fn ponderhit_keeps_the_tree_when_inference_worker_disconnects() -> Result<()> {
        struct Panics {
            started: std::sync::mpsc::Sender<()>,
            calls: Arc<std::sync::atomic::AtomicUsize>,
        }

        impl Evaluator for Panics {
            fn input_format(&self) -> Option<InputFormat> {
                Some(InputFormat::StmTokensV1)
            }

            fn encoded_batch_capacity(&self) -> Option<usize> {
                Some(2)
            }

            fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
                panic!("unexpected scalar inference");
            }

            fn evaluate_encoded_batch(
                &mut self,
                _: EncodedBatch<'_>,
                values: &mut [f32],
                logits: &mut [f32],
            ) -> Result<()> {
                if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    values.fill(0.5);
                    logits.fill(0.0);
                    return Ok(());
                }
                self.started.send(())?;
                panic!("injected worker panic");
            }
        }

        let mut engine = shared_tree_test_engine(true)?;
        engine.display.ponder = true;
        let (started, inference_started) = std::sync::mpsc::channel();
        let calls = Arc::default();
        let slots = InferenceSlots::new(2, move || {
            Ok(Panics {
                started: started.clone(),
                calls: Arc::clone(&calls),
            })
        })?;
        let evaluator = CachedEvaluator::with_storage(
            EngineEvaluator::Slotted(slots),
            0,
            PolicyStorage::FullPolicy,
        )?;
        engine.install_runtime(evaluator)?;
        engine.display.debug_moves = true;
        let rx = capture_search_output(&mut engine);
        engine.command("go ponder nodes 2")?;
        inference_started.recv_timeout(Duration::from_secs(2))?;
        engine.command("ponderhit")?;
        let lines: Vec<_> = rx.try_iter().collect();
        assert_failed_ponderhit(&lines);
        assert!(lines.iter().any(|line| line.contains("search failed:")), "{lines:?}");
        let trace = only_line(&lines, |line| line.starts_with("info string turn_start "));
        assert_eq!(diagnostic_field(trace, "old_inference_status"), "failed");
        assert!(engine.worker.is_none());
        assert!(engine.runtime.is_none());
        assert!(engine.retained_search.is_some());

        install_mate_test_runtime(&mut engine)?;
        engine.command("go nodes 8")?;
        engine.join(false)?;
        let rebuilt: Vec<_> = rx.try_iter().collect();
        let trace = only_line(&rebuilt, |line| line.starts_with("info string turn_start "));
        assert!(diagnostic_field(trace, "inherited_visits").parse::<u64>()? > 0, "{trace}");
        only_line(&rebuilt, |line| line.starts_with("bestmove "));
        Ok(())
    }

    #[test]
    fn batch_option_validates_before_changing_search_and_model_capacity() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.config.batch_size, 1);
        assert_eq!(engine.model_config().batch_size, 1);
        for batch in [256, 1, 4] {
            engine.stop.store(false, Ordering::Relaxed);
            engine.option(&format!("setoption name DNN_Batch_Size value {batch}"))?;
            assert!(engine.stop.load(Ordering::Relaxed));
            assert!(engine.runtime.is_none());
            assert_eq!(engine.config.batch_size, batch);
            assert_eq!(engine.model_config().batch_size, batch);
        }
        for value in ["0", "257", "-1", "abc", ""] {
            assert!(
                engine.option(&format!("setoption name DNN_Batch_Size value {value}")).is_err()
            );
            assert_eq!(engine.config.batch_size, 4);
            assert_eq!(engine.model_config().batch_size, 4);
        }
        Ok(())
    }

    #[test]
    fn cache_storage_defaults_to_full_policy_and_accepts_legal_moves() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.cache_storage, PolicyStorage::FullPolicy);
        engine.option("setoption name NNCacheStorage value LegalMoves")?;
        assert_eq!(engine.cache_storage, PolicyStorage::LegalMoves);
        assert!(engine.option("setoption name NNCacheStorage value legal").is_err());
        assert_eq!(engine.cache_storage, PolicyStorage::LegalMoves);
        engine.option("setoption name NNCacheStorage value FullPolicy")?;
        assert_eq!(engine.cache_storage, PolicyStorage::FullPolicy);
        for batch_size in [1, 4] {
            let fake = Fake {
                calls: Arc::new(Mutex::new(Vec::new())),
                fail_batch: false,
            };
            let (mut position, mut history) = parse_position("position startpos")?;
            let mut evaluator =
                prepare_evaluator(fake, &position, 1, PolicyStorage::LegalMoves, batch_size, 1)?;
            let mut search = Search::new(Config {
                batch_size,
                tree_memory_mb: 1,
                ..Config::default()
            })?;
            let limits = rshogi_mcts::Limits {
                visits: 9,
                time: None,
            };
            let stop = AtomicBool::new(false);
            for hits in [false, true] {
                evaluator.reset_stats();
                let result =
                    search.run(&mut position, &mut history, &mut evaluator, limits, &stop)?;
                assert_eq!(result.visits, 9);
                assert_eq!(evaluator.stats().hits > 0, hits);
            }
        }
        Ok(())
    }

    #[test]
    fn inference_threads_default_to_one_and_reach_model_configuration() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.model_config().intra_threads, 1);
        engine.option("setoption name InferenceThreads value 8")?;
        assert_eq!(engine.model_config().intra_threads, 8);
        for value in ["0", "257", "-1", "many"] {
            assert!(
                engine
                    .option(&format!("setoption name InferenceThreads value {value}"))
                    .is_err()
            );
            assert_eq!(engine.model_config().intra_threads, 8);
        }
        engine.option("setoption name UCT_Threads value 1")?;
        assert_eq!(engine.model_config().intra_threads, 8);
        Ok(())
    }

    #[test]
    fn gpu_provider_defaults_to_cuda_and_directml_rejects_tensorrt() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.model_config().gpu_provider, GpuProvider::Cuda);
        engine.option("setoption name GpuProvider value DirectML")?;
        assert_eq!(engine.model_config().gpu_provider, GpuProvider::DirectMl);
        assert!(engine.option("setoption name GpuProvider value directml").is_err());
        assert_eq!(engine.model_config().gpu_provider, GpuProvider::DirectMl);
        engine.option("setoption name TensorRT value true")?;
        assert_eq!(
            engine.initialize().unwrap_err().to_string(),
            "TensorRT requires the CUDA provider"
        );
        engine.option("setoption name GpuProvider value CUDA")?;
        assert_eq!(engine.model_config().gpu_provider, GpuProvider::Cuda);
        Ok(())
    }

    #[test]
    fn tensorrt_options_reach_model_configuration() -> Result<()> {
        let mut engine = Engine::new()?;
        assert!(!engine.model_config().use_tensorrt);
        assert_eq!(engine.model_config().tensorrt_cache, None);
        engine.option("setoption name TensorRT value true")?;
        engine.option("setoption name TensorRTCacheDir value engine cache")?;
        assert!(engine.model_config().use_tensorrt);
        assert_eq!(engine.model_config().tensorrt_cache, Some("engine cache".into()));
        engine.option("setoption name Device value -1")?;
        let error = engine.initialize().unwrap_err();
        assert_eq!(error.to_string(), "TensorRT requires a CUDA device");
        assert_eq!(engine.model_config().tensorrt, TensorRtOptions::default());
        assert!(!engine.model_config().tensorrt.cache_per_configuration);
        engine.option("setoption name TensorRTCachePerConfiguration value true")?;
        assert!(engine.model_config().tensorrt.cache_per_configuration);
        assert!(engine.option("setoption name TensorRTCachePerConfiguration value 1").is_err());
        engine.option("setoption name TensorRTCachePerConfiguration value false")?;
        engine.option("setoption name TensorRTTimingCache value true")?;
        engine.option("setoption name TensorRTContextMemorySharing value true")?;
        assert_eq!(
            engine.model_config().tensorrt,
            TensorRtOptions {
                timing_cache: true,
                context_memory_sharing: true,
                ..TensorRtOptions::default()
            }
        );
        engine.option("setoption name TensorRTLayerNormFP32 value true")?;
        assert!(engine.model_config().tensorrt.layer_norm_fp32);
        engine.option("setoption name TensorRTLayerNormFP32 value false")?;
        engine.option("setoption name TensorRTTimingCache value false")?;
        engine.option("setoption name TensorRTContextMemorySharing value false")?;
        assert_eq!(engine.model_config().tensorrt, TensorRtOptions::default());
        engine.option("setoption name TensorRTCacheDir value <empty>")?;
        engine.option("setoption name TensorRT value false")?;
        assert!(!engine.model_config().use_tensorrt);
        assert_eq!(engine.model_config().tensorrt_cache, None);
        Ok(())
    }

    #[test]
    fn batch_padding_options_validate_width_and_graph() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.min_batch, 1);
        assert!(!engine.pad_to_graph);
        for invalid in ["0", "257", "x"] {
            assert!(
                engine
                    .option(&format!("setoption name NNMinBatchSize value {invalid}"))
                    .is_err()
            );
        }
        engine.option("setoption name NNMinBatchSize value 4")?;
        assert_eq!(
            engine.initialize().unwrap_err().to_string(),
            "NNMinBatchSize must be between 1 and DNN_Batch_Size"
        );
        engine.option("setoption name DNN_Batch_Size value 8")?;
        engine.option("setoption name TensorRTPadToGraph value true")?;
        assert_eq!(
            engine.initialize().unwrap_err().to_string(),
            "TensorRTPadToGraph requires TensorRTGraph"
        );
        Ok(())
    }

    #[test]
    fn tensorrt_graph_requires_tensorrt_and_a_batched_search() -> Result<()> {
        let mut engine = Engine::new()?;
        assert!(!engine.tensorrt_graph);
        engine.option("setoption name TensorRTGraph value true")?;
        assert!(engine.tensorrt_graph);
        assert_eq!(engine.initialize().unwrap_err().to_string(), "TensorRTGraph requires TensorRT");
        engine.option("setoption name TensorRT value true")?;
        assert_eq!(
            engine.initialize().unwrap_err().to_string(),
            "TensorRTGraph requires DNN_Batch_Size greater than 1"
        );
        engine.option("setoption name TensorRTGraph value false")?;
        assert!(!engine.tensorrt_graph);
        Ok(())
    }

    #[test]
    fn scalar_default_and_batched_warmup_prepare_the_matching_search_path() -> Result<()> {
        for batch_size in [1, 4] {
            for cache_mib in [0, 1] {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let fake = Fake {
                    calls: calls.clone(),
                    fail_batch: false,
                };
                let (mut position, mut history) = parse_position("position startpos")?;
                let mut evaluator = prepare_evaluator(
                    fake,
                    &position,
                    cache_mib,
                    PolicyStorage::FullPolicy,
                    batch_size,
                    1,
                )?;
                assert_eq!(
                    *calls.lock().unwrap(),
                    if batch_size == 1 { vec![1] } else { vec![1, 4] }
                );
                assert_eq!(evaluator.stats(), CacheStats::default());
                assert_eq!(evaluator.nn_positions(), 0);
                assert_eq!(evaluator.batch_allocated_bytes() == 0, batch_size == 1);
                assert_eq!(
                    evaluator.encoded_batch_capacity(),
                    (batch_size > 1).then_some(batch_size)
                );
                let mut search = Search::new(Config {
                    batch_size,
                    tree_memory_mb: 1,
                    ..Config::default()
                })?;
                let result = search.run(
                    &mut position,
                    &mut history,
                    &mut evaluator,
                    rshogi_mcts::Limits {
                        visits: 9,
                        time: None,
                    },
                    &AtomicBool::new(false),
                )?;
                assert_eq!(result.visits, 9);
                assert_ne!(result.best_move, Move::NONE);
                assert_eq!(search.batch_workspace_bytes() == 0, batch_size == 1);
                assert!(evaluator.stats().nn_calls > 0);
                evaluator.clear();
                assert_eq!(evaluator.stats(), CacheStats::default());
                assert_eq!(evaluator.nn_positions(), 0);
            }
        }
        Ok(())
    }

    #[test]
    fn full_batch_warmup_error_is_returned_without_a_scalar_retry() -> Result<()> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            calls: calls.clone(),
            fail_batch: true,
        };
        let (position, _) = parse_position("position startpos")?;
        let result = prepare_evaluator(fake, &position, 1, PolicyStorage::FullPolicy, 4, 1);
        assert!(result.is_err());
        assert_eq!(*calls.lock().unwrap(), vec![1, 4]);
        Ok(())
    }

    #[test]
    fn synchronous_inference_diagnostics_distinguish_success_and_error() -> Result<()> {
        for (batch_size, fail_batch) in [(1, false), (4, true)] {
            let mut engine = Engine::new()?;
            engine.display.debug_moves = true;
            engine.config.batch_size = batch_size;
            let fake = Fake {
                calls: Arc::default(),
                fail_batch,
            };
            let evaluator = if fail_batch {
                CachedEvaluator::with_batch_capacity(fake, 0, batch_size)?
            } else {
                CachedEvaluator::new(fake, 0)?
            };
            let rx = capture_search_output(&mut engine);
            let worker = engine.spawn_search(
                Go::parse("go nodes 4")?,
                (evaluator, Search::new(engine.config.clone())?, None),
                None,
                false,
                None,
                engine.search_output(),
            )?;
            worker.join().expect("search worker panicked");
            let lines: Vec<_> = rx.try_iter().collect();
            let trace = only_line(&lines, |line| line.starts_with("info string turn_start "));
            let field = |name| diagnostic_field(trace, name);
            let submitted = field("first_submit_us").parse::<u128>()?;
            assert!(field("first_leaf_us").parse::<u128>()? <= submitted);
            if fail_batch {
                assert_eq!(field("inference_status"), "failed");
                assert_eq!(field("first_ready_us"), "-");
                assert_eq!(field("start_to_ready_us"), "-");
                assert_eq!(
                    only_line(&lines, |line| line.starts_with("bestmove ")),
                    "bestmove resign"
                );
            } else {
                assert_eq!(field("inference_status"), "ok");
                assert!(submitted <= field("first_ready_us").parse::<u128>()?);
            }
        }
        Ok(())
    }

    fn mate_test_runtime(engine: &Engine, calls: Arc<Mutex<Vec<usize>>>) -> Result<Runtime<Fake>> {
        let evaluator = prepare_evaluator(
            Fake {
                calls,
                fail_batch: false,
            },
            &engine.position,
            0,
            PolicyStorage::FullPolicy,
            1,
            1,
        )?;
        Ok((evaluator, Search::new(engine.config.clone())?, engine.root_mate_worker()?))
    }

    fn install_mate_test_runtime(engine: &mut Engine) -> Result<Option<thread::ThreadId>> {
        let slots = InferenceSlots::new(2, || {
            Ok(Fake {
                calls: Arc::default(),
                fail_batch: false,
            })
        })?;
        let evaluator = CachedEvaluator::with_storage(
            EngineEvaluator::Slotted(slots),
            0,
            PolicyStorage::FullPolicy,
        )?;
        engine.install_runtime(evaluator)?;
        Ok(engine.runtime.as_ref().unwrap().2.as_ref().map(root_mate::Worker::thread_id))
    }

    #[test]
    fn runtime_rebuild_keeps_the_root_mate_worker_when_its_settings_match() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.option("setoption name DfPn_Hash value 1")?;
        let worker = install_mate_test_runtime(&mut engine)?.unwrap();

        engine.option("setoption name MultiPV value 3")?;
        engine.option("setoption name RootDfpnTimeMillis value 0")?;
        engine.option("setoption name DfPn_Hash value 1")?;
        assert!(engine.runtime.is_none());
        assert_eq!(install_mate_test_runtime(&mut engine)?, Some(worker));
        Ok(())
    }

    #[test]
    fn runtime_rebuild_replaces_the_root_mate_worker_when_its_settings_change() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.option("setoption name DfPn_Hash value 1")?;
        let mut worker = install_mate_test_runtime(&mut engine)?.unwrap();

        for setting in [
            "RootDfpnNodesLimit value 1000",
            "DfPn_Hash value 2",
            "MaxMovesToDraw value 256",
            "EnteringKingRule value TryRule",
            "TwofoldRepetition value true",
            "HandRepetitionMode value Proven",
            "HistoryWindowRepetition value true",
        ] {
            engine.option("setoption name MultiPV value 3")?;
            engine.option(&format!("setoption name {setting}"))?;
            let next = install_mate_test_runtime(&mut engine)?.unwrap();
            assert_ne!(next, worker, "{setting}");
            worker = next;
        }

        engine.option("setoption name RootMateSearch value false")?;
        assert_eq!(install_mate_test_runtime(&mut engine)?, None);
        engine.option("setoption name RootMateSearch value true")?;
        assert_ne!(install_mate_test_runtime(&mut engine)?.unwrap(), worker);
        Ok(())
    }

    #[test]
    fn reloaded_root_mate_worker_rejects_a_mate_past_the_game_ply_limit() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.option("setoption name DfPn_Hash value 1")?;
        engine.option("setoption name MaxMovesToDraw value 11")?;
        engine.option("setoption name RootDfpnTimeMillis value 5000")?;
        engine.command("position sfen 9/6R1k/6N2/7G1/9/9/9/9/4K4 w G 10 moves 1b1a")?;
        engine.visit_limit = 512;

        for enabled in [false, true] {
            if enabled {
                engine.option("setoption name HistoryWindowRepetition value true")?;
            }
            install_mate_test_runtime(&mut engine)?;
            let runtime = engine.runtime.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let (runtime, _) = engine
                .spawn_search(
                    Go::parse("go movetime 5000")?,
                    runtime,
                    None,
                    false,
                    None,
                    move |line| tx.send(line.to_owned()).unwrap(),
                )?
                .join()
                .unwrap();
            let lines: Vec<_> = rx.into_iter().collect();
            let mate = lines.iter().any(|line| line == "info score mate 1 pv G*1b");
            assert_eq!(mate, !enabled, "{lines:?}");
            if enabled {
                assert!(lines.iter().all(|line| !line.contains("score mate")), "{lines:?}");
                assert!(lines.iter().any(|line| line.ends_with("outcome Some(Draw)")), "{lines:?}");
            }
            engine.runtime = Some(runtime);
        }
        Ok(())
    }

    #[test]
    fn root_mate_uses_the_proof_or_runs_normal_search() -> Result<()> {
        for (enabled, nodes, max_ply, proved) in [
            (false, 0, 512, false),
            (true, 1, 512, false),
            (true, 1000, 1, false),
            (true, 1000, 2, true),
            (true, 0, 2, true),
        ] {
            let mut engine = Engine::new()?;
            engine.command("position sfen 7Pk/6R2/9/9/9/9/9/9/4K4 b G 2")?;
            engine.option(&format!("setoption name RootMateSearch value {enabled}"))?;
            engine.option(&format!("setoption name RootDfpnNodesLimit value {nodes}"))?;
            engine.option(&format!("setoption name MaxMovesToDraw value {max_ply}"))?;
            engine.option("setoption name DfPn_Hash value 1")?;
            engine.option("setoption name MultiPV value 3")?;
            engine.display.resign_threshold = 1000;
            engine.visit_limit = 2;
            let runtime = mate_test_runtime(&engine, Arc::default())?;
            assert_eq!(runtime.2.is_some(), enabled);
            let (tx, rx) = std::sync::mpsc::channel();
            let ((eval, _, _), _) = engine
                .spawn_search(
                    Go::parse("go movetime 1000")?,
                    runtime,
                    None,
                    false,
                    None,
                    move |line| tx.send(line.to_owned()).unwrap(),
                )?
                .join()
                .unwrap();
            let lines: Vec<_> = rx.into_iter().collect();
            if proved {
                assert_eq!(lines, ["info multipv 1 score mate 1 pv G*1b", "bestmove G*1b"]);
            } else {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.contains("score cp") || line.contains(" multipv ")),
                    "{lines:?}"
                );
                assert!(!lines.iter().any(|line| line.contains("score mate")), "{nodes} {lines:?}");
                if max_ply >= 2 {
                    assert!(eval.stats().nn_calls > 0);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn root_adopts_a_branching_three_ply_proof_only_within_the_game_limit() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.command("position sfen 8k/9/7Rg/9/9/9/9/9/4K4 b p 1")?;
        engine.pv_interval = Duration::ZERO;
        engine.root_mate_nodes = 10000;
        engine.root_mate_hash = 1;
        engine.root_mate_ms = 0;
        let mut solver = rshogi_mcts::RootMateSearch::new(&engine.config, 10000, 1)?;
        let pv = solver
            .probe(
                &mut engine.position,
                &mut engine.history,
                0,
                rshogi_core::mate::dfpn::Instant::now(),
                &AtomicBool::new(false),
            )
            .expect("three-ply mate");
        assert_eq!(pv.len(), 3, "{pv:?}");
        engine.config.max_game_ply = 2;
        let mut normal = None;
        for enabled in [false, true] {
            engine.root_mate_enabled = enabled;
            let runtime = mate_test_runtime(&engine, Arc::default())?;
            let (tx, rx) = std::sync::mpsc::channel();
            let ((eval, search, _), _) = engine
                .spawn_search(Go::parse("go nodes 8")?, runtime, None, false, None, move |line| {
                    tx.send(line.to_owned()).unwrap()
                })?
                .join()
                .unwrap();
            let lines: Vec<_> = rx.into_iter().collect();
            assert!(!lines.iter().any(|line| line.contains("score mate")));
            let stats = (
                lines[0].split_once(" time ").unwrap().0.to_owned(),
                lines[0].split(" pv ").nth(1).unwrap().to_owned(),
                lines.last().unwrap().clone(),
                search.root_move_visits().collect::<Vec<_>>(),
                eval.stats().nn_calls,
            );
            if let Some(expected) = &normal {
                assert_eq!(expected, &stats);
            } else {
                normal = Some(stats);
            }
        }
        Ok(())
    }

    #[test]
    fn unsuccessful_root_probe_preserves_fixed_visit_output() -> Result<()> {
        for enabled in [false, true] {
            let mut engine = Engine::new()?;
            engine.pv_interval = Duration::ZERO;
            engine.option(&format!("setoption name RootMateSearch value {enabled}"))?;
            for (name, value) in [
                ("LeafDfpnNodesLimit", 0),
                ("RootDfpnTimeMillis", 0),
                ("DfPn_Hash", 1),
            ] {
                engine.option(&format!("setoption name {name} value {value}"))?;
            }
            let runtime = mate_test_runtime(&engine, Arc::default())?;
            let (tx, rx) = std::sync::mpsc::channel();
            let ((evaluator, search, _), _) = engine
                .spawn_search(Go::parse("go nodes 2")?, runtime, None, false, None, move |line| {
                    tx.send(line.to_owned()).unwrap()
                })?
                .join()
                .unwrap();
            let lines: Vec<_> = rx.into_iter().collect();
            let info = lines[0].split_whitespace().collect::<Vec<_>>();
            assert_eq!(&info[..8], ["info", "depth", "2", "score", "cp", "0", "nodes", "2"]);
            assert_eq!(&info[12..], ["hashfull", "0", "pv", "1g1f", "1c1d"]);
            assert_eq!(lines.last().unwrap(), "bestmove 1g1f");
            assert_eq!(evaluator.stats().nn_calls, 2);
            assert_eq!(
                search.root_move_visits().map(|(m, v)| (m.to_usi(), v)).collect::<Vec<_>>(),
                [("1g1f".into(), 1)]
            );
        }
        Ok(())
    }

    #[test]
    fn root_mate_does_not_add_visits_at_a_zero_node_limit_or_an_expired_clock() -> Result<()> {
        for (command, age) in [("go nodes 0 movetime 300", 0), ("go movetime 1", 100)] {
            let mut engine = Engine::new()?;
            engine.option("setoption name MoveOverhead value 0")?;
            engine.option("setoption name DfPn_Hash value 1")?;
            let runtime = mate_test_runtime(&engine, Arc::default())?;
            let (tx, rx) = std::sync::mpsc::channel();
            let received = Instant::now() - Duration::from_millis(age);
            let ((evaluator, _, _), _) = engine
                .spawn_search(
                    Go::parse(command)?,
                    runtime,
                    Some(received),
                    false,
                    None,
                    move |line| tx.send(line.to_owned()).unwrap(),
                )?
                .join()
                .unwrap();
            assert_eq!(evaluator.stats().nn_calls, 0);
            let lines: Vec<_> = rx.into_iter().collect();
            assert!(lines[0].contains(" nodes 0 "), "{lines:?}");
        }
        Ok(())
    }

    #[test]
    fn root_mate_in_infinite_search_holds_bestmove_until_stop() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.command("position sfen 7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
        engine.option("setoption name RootDfpnNodesLimit value 1000")?;
        engine.option("setoption name DfPn_Hash value 1")?;
        let runtime = mate_test_runtime(&engine, Arc::default())?;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = engine.spawn_search(
            Go::parse("go infinite")?,
            runtime,
            None,
            false,
            None,
            move |line| tx.send(line.to_owned()).unwrap(),
        )?;
        assert_eq!(rx.recv_timeout(Duration::from_secs(5))?, "info score mate 1 pv G*1b");
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(10)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        let _ = engine.request_stop(false);
        worker.thread().unpark();
        worker.join().unwrap();
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["bestmove G*1b"]);
        Ok(())
    }

    #[test]
    fn root_mate_is_carried_from_ponder_to_ponderhit() -> Result<()> {
        for stochastic in [false, true] {
            let mut engine = Engine::new()?;
            engine.command("position sfen 7P1/6R1k/9/9/9/9/9/9/4K4 w G 1 moves 1b1a")?;
            engine.stochastic_ponder = stochastic;
            engine.root_mate_hash = 1;
            engine.reuse_subtree = true;
            let runtime = mate_test_runtime(&engine, Arc::default())?;
            let go = Go::parse_with_ponder("go ponder movetime 1000", true)?;
            let ponder = engine.spawn_search(go, runtime, None, false, None, |_| {
                panic!("unexpected ponder output")
            })?;
            engine.pending_ponder.take().unwrap().hit_deadline.set(None).unwrap();
            let _ = engine.interrupt_mcts(false);
            ponder.thread().unpark();
            let (runtime, _) = ponder.join().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            engine
                .spawn_search(
                    Go::parse("go movetime 1000")?,
                    runtime,
                    Some(Instant::now()),
                    true,
                    None,
                    move |line| tx.send(line.to_owned()).unwrap(),
                )?
                .join()
                .unwrap();
            let lines: Vec<_> = rx.into_iter().collect();
            assert_eq!(lines, ["info score mate 1 pv G*1b", "bestmove G*1b"], "{stochastic}");
        }
        Ok(())
    }

    #[test]
    fn root_mate_panic_reports_a_usi_error_and_preserves_mcts() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.root_mate_enabled = false;
        engine.visit_limit = 2;
        let (evaluator, search, _) = mate_test_runtime(&engine, Arc::default())?;
        let solver = root_mate::Worker::spawn(|_, _, _| panic!("injected df-pn panic"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let ((evaluator, _, solver), _) = engine
            .spawn_search(
                Go::parse("go movetime 1000")?,
                (evaluator, search, Some(solver)),
                None,
                false,
                None,
                move |line| tx.send(line.to_owned()).unwrap(),
            )?
            .join()
            .unwrap();
        assert!(solver.is_none());
        assert_eq!(evaluator.stats().nn_calls, 2);
        let lines: Vec<_> = rx.into_iter().collect();
        assert_eq!(lines[0], "info string Error: root df-pn worker panicked");
        assert_eq!(lines.last().unwrap(), "bestmove 1g1f");
        Ok(())
    }

    #[test]
    fn go_reports_duplicate_misses_only_when_requested() -> Result<()> {
        for enabled in [false, true] {
            let mut engine = Engine::new()?;
            engine.option("setoption name DNN_Batch_Size value 4")?;
            engine.option("setoption name NNCacheMiB value 1")?;
            engine.option(&format!("setoption name CountBatchDuplicateMisses value {enabled}"))?;
            let evaluator = prepare_evaluator(
                Fake {
                    calls: Arc::default(),
                    fail_batch: false,
                },
                &engine.position,
                engine.cache_mib,
                engine.cache_storage,
                engine.config.batch_size,
                engine.cache_ways,
            )?;
            let search = Search::new(engine.config.clone())?;
            let (sender, receiver) = std::sync::mpsc::channel();
            engine
                .spawn_search(
                    Go::parse("go nodes 5")?,
                    (evaluator, search, None),
                    None,
                    false,
                    None,
                    move |line| {
                        sender.send(line.to_owned()).unwrap();
                    },
                )?
                .join()
                .unwrap();
            let lines: Vec<_> = receiver.into_iter().collect();
            assert!(lines.last().unwrap().starts_with("bestmove "));
            assert!(lines.iter().any(|line| line.contains(" nodes 5 ")));
            let diagnostics: Vec<_> = lines
                .iter()
                .map(String::as_str)
                .filter(|line| line.starts_with("info string nn_batch_duplicate_misses"))
                .collect();
            if enabled {
                assert_eq!(diagnostics, ["info string nn_batch_duplicate_misses 0"]);
            } else {
                assert!(diagnostics.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn batch_diagnostics_are_separate_and_absent_for_scalar_default() {
        assert!(batch_info(1, 3, 3, 0, 0).is_none());
        assert_eq!(
            batch_info(4, 3, 7, 100, 200).unwrap(),
            "info string nn_positions 7 nn_batch_limit 4 nn_batch_mean 2.333 mcts_batch_workspace_bytes 100 cache_batch_workspace_bytes 200"
        );
        assert!(batch_info(4, 0, 0, 0, 200).unwrap().contains("nn_batch_mean 0.000"));
    }

    #[test]
    fn options_and_non_loading_lifecycle_commands_keep_the_batch_setting() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.command("setoption name DNN_Batch_Size value 8")?;
        for command in [
            "usi",
            "position startpos moves 7g7f",
            "stop",
            "usinewgame",
            "gameover",
        ] {
            assert!(engine.command(command)?);
            assert_eq!(engine.config.batch_size, 8);
            assert!(engine.worker.is_none());
            assert!(engine.runtime.is_none());
        }
        assert!(!engine.command("quit")?);
        assert_eq!(engine.model_config().batch_size, 8);
        Ok(())
    }
    #[test]
    fn clock_history_follows_the_position_line_and_game_boundaries() -> Result<()> {
        let mut engine = Engine::new()?;
        engine.command("setoption name UseTimeHistory value true")?;
        let go = Go::parse("go btime 30000")?;
        let budget = |engine: &Engine| {
            go.clock_limits_with_usage(
                rshogi_core::types::Color::Black,
                1,
                512,
                0,
                &engine.clock,
                Some(engine.time_usage),
            )
            .limits
            .time
            .unwrap()
            .as_millis()
        };
        for command in [
            "usinewgame",
            "gameover win",
            "position startpos",
            "position startpos moves 2g2f",
            "position sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1",
        ] {
            engine.command("position startpos moves 7g7f")?;
            engine
                .time_usage
                .record(Duration::from_millis(1000), Duration::from_millis(500));
            engine.command("position startpos moves 7g7f 3c3d")?;
            assert_eq!(budget(&engine), 2000);
            engine.command(command)?;
            assert_eq!(budget(&engine), 1000, "{command}");
        }
        Ok(())
    }
}
