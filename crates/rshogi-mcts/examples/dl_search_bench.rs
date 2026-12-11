use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rshogi_core::position::{Position, SFEN_HIRATE};
use rshogi_dl::cache::{CachedEvaluator, PolicyStorage};
use rshogi_dl::features::{
    FEATURES1_SIZE, FEATURES2_SIZE, MAX_MOVE_LABEL_NUM, make_input_features,
};
use rshogi_dl::inference::InferenceSlots;
use rshogi_dl::{EncodedBatch, EncodedInput, Evaluator, InputFormat};
use rshogi_mcts::{Config, CpuctLog, DrawValueMode, FpuMode, History, Limits, Search};

const BATCH_SIZE: usize = 128;
const POSITIONS: [(&str, &str); 4] = [
    ("hirate", SFEN_HIRATE),
    (
        "middle",
        "lr5nl/3g1k1s1/p1nsp1bp1/2pp1gp1p/P6N1/2P1PSP1P/2BP5/1SG1KG3/LN5RL w 3P2p 56",
    ),
    (
        "tactical",
        "l4r2l/4g1ks1/p1n1p1np1/2pps1p1p/P4p3/2PBP1P1P/1S1PS4/2GK1G3/LN5RL w BG3Pnp 68",
    ),
    (
        "drops",
        "l4r2l/4g1ks1/p1n1p1np1/2p1sPp1p/P2p5/2P1PSP1P/1SBP5/1KG2G3/LN5RL b BG3Pnp 79",
    ),
];

struct Dummy(Duration);

fn predict(board: &[f32], hands: &[f32], logits: &mut [f32]) -> f32 {
    let seed = board.chunks(431).chain(hands.chunks(251)).fold(0u32, |seed, chunk| {
        seed.rotate_left(5).wrapping_mul(0x9e37_79b9) ^ (chunk[0] as u32 + 1)
    });
    for (label, logit) in logits.iter_mut().enumerate() {
        let bits = (label as u32 ^ seed).wrapping_mul(0x85eb_ca6b);
        *logit = ((bits ^ (bits >> 16)) & 255) as f32 * (1.0 / 64.0);
    }
    0.35 + (seed & 255) as f32 * (0.30 / 255.0)
}

impl Evaluator for Dummy {
    fn input_format(&self) -> Option<InputFormat> {
        Some(InputFormat::Basic)
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(BATCH_SIZE)
    }

    fn evaluate_encoded(
        &mut self,
        input: EncodedInput<'_>,
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        let (board, hands) = input.basic().context("expected basic input")?;
        Ok(Some(predict(board, hands, logits)))
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        let start = Instant::now();
        let (rows, _) = policies.as_chunks_mut::<MAX_MOVE_LABEL_NUM>();
        for (index, (value, logits)) in values.iter_mut().zip(rows).enumerate() {
            let (board, hands) = input
                .row(index)
                .and_then(EncodedInput::basic)
                .context("missing basic input row")?;
            *value = predict(board, hands, logits);
        }
        // 予測値の生成も模擬推論の指定時間に含める。
        let remaining = self.0.saturating_sub(start.elapsed());
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
        Ok(())
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        let mut board = [0.0; FEATURES1_SIZE];
        let mut hands = [0.0; FEATURES2_SIZE];
        make_input_features(position, &mut board, &mut hands);
        Ok(predict(&board, &hands, logits))
    }
}

fn wide_batch_config() -> Config {
    Config {
        temperature: 1.74,
        cpuct: 1.44,
        cpuct_log: CpuctLog {
            factor: 1.0,
            base: 28288,
            add_one: true,
        },
        root_has_own_cpuct: true,
        root_cpuct: 1.16,
        root_cpuct_log: CpuctLog {
            factor: 1.0,
            base: 25617,
            add_one: true,
        },
        fpu_mode: FpuMode::Cumulative,
        outgoing_visit_stats: true,
        virtual_loss: true,
        discard_pending_leaf_collisions: true,
        generate_all_legal_moves: false,
        history_window_repetition: true,
        draw_value_mode: DrawValueMode::Mover,
        max_game_ply: 100_000,
        outcome_bounds: true,
        move_path_subtree_reuse: true,
        tree_memory_mb: 1024,
        batch_size: BATCH_SIZE,
        leaf_mate_plies: 5,
        ..Config::default()
    }
}

fn process_cpu_ticks() -> Result<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let (_, fields) = stat.rsplit_once(')').context("invalid process stat")?;
    fields
        .split_whitespace()
        .skip(11)
        .take(2)
        .try_fold(0, |sum, ticks| Ok(sum + ticks.parse::<u64>()?))
}

#[derive(Default)]
struct BenchOptions {
    threads: Option<usize>,
    worker_batches: Option<usize>,
    slots: Option<usize>,
    delay: Duration,
    stop_after: Option<Duration>,
    cache_mib: Option<usize>,
    tree_mib: Option<usize>,
    prefetch_rows: usize,
    progress: Duration,
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "dual-slot-batch".into());
    let visits = args.next().map_or(Ok(2048), |arg| arg.parse::<u64>())?;
    let repeats = args.next().map_or(Ok(1), |arg| arg.parse::<usize>())?;
    let mut position = None;
    let mut positions_file = None;
    let mut model = None;
    let mut options = BenchOptions::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--positions" => positions_file = Some(args.next().context("missing SFEN file")?),
            "--threads" => {
                options.threads = Some(args.next().context("missing thread count")?.parse()?)
            }
            "--worker-batches" => {
                options.worker_batches =
                    Some(args.next().context("missing worker batch count")?.parse()?)
            }
            "--slots" => options.slots = Some(args.next().context("missing slot count")?.parse()?),
            "--delay-ms" => {
                options.delay =
                    Duration::from_millis(args.next().context("missing inference delay")?.parse()?)
            }
            "--stop-ms" => {
                options.stop_after =
                    Some(Duration::from_millis(args.next().context("missing stop time")?.parse()?))
            }
            "--cache-mib" => {
                options.cache_mib = Some(args.next().context("missing cache size")?.parse()?)
            }
            "--prefetch-rows" => {
                options.prefetch_rows = args.next().context("missing prefetch rows")?.parse()?
            }
            "--tree-mib" => {
                options.tree_mib = Some(args.next().context("missing tree memory limit")?.parse()?)
            }
            "--progress-ms" => {
                options.progress = Duration::from_millis(
                    args.next().context("missing progress interval")?.parse()?,
                )
            }
            "--model" => model = Some(args.next().context("missing ONNX file")?),
            _ if position.is_none() && POSITIONS.iter().any(|(name, _)| *name == arg) => {
                position = Some(arg);
            }
            _ => anyhow::bail!("unknown argument {arg}"),
        }
    }
    ensure!(visits > 0 && repeats > 0, "visits and repeats must be positive");
    ensure!(
        position.is_none() || positions_file.is_none(),
        "choose a position or an SFEN file"
    );
    let positions: Vec<_> = if let Some(path) = positions_file {
        std::fs::read_to_string(path)?
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .enumerate()
            .map(|(index, sfen)| (format!("sfen-{}", index + 1), sfen.to_owned()))
            .collect()
    } else {
        POSITIONS
            .iter()
            .filter(|(name, _)| position.as_deref().is_none_or(|requested| requested == *name))
            .map(|(name, sfen)| (name.to_string(), sfen.to_string()))
            .collect()
    };
    ensure!(!positions.is_empty(), "no positions");
    ensure!(
        !options.stop_after.is_some_and(|time| time.is_zero()),
        "stop time must be positive"
    );
    let mut config = match mode.as_str() {
        "default" => Config {
            tree_memory_mb: 4096,
            ..Config::default()
        },
        "dual-slot-batch" | "batch" => wide_batch_config(),
        _ => anyhow::bail!("unknown search configuration {mode}"),
    };
    config.threads = options.threads.unwrap_or(1);
    config.prefetch_rows = options.prefetch_rows;
    if let Some(tree_mib) = options.tree_mib {
        config.tree_memory_mb = tree_mib;
    }
    if let Some(worker_batches) = options.worker_batches {
        config.worker_batches = worker_batches;
    }
    let slots = options.slots.unwrap_or(if mode == "dual-slot-batch" { 2 } else { 1 });
    ensure!((1..=8).contains(&slots), "slot count must be 1..=8");
    let delay = options.delay;
    let bench = Bench {
        mode,
        visits,
        repeats,
        positions,
        options,
        slots,
    };
    if let Some(model) = model {
        #[cfg(feature = "onnx")]
        return bench.run_onnx(config, model);
        #[cfg(not(feature = "onnx"))]
        anyhow::bail!("--model {model} requires --features onnx");
    }
    if slots > 1 {
        bench.run(config, InferenceSlots::new(slots, move || Ok(Dummy(delay)))?)
    } else {
        bench.run(config, Dummy(delay))
    }
}

struct Bench {
    mode: String,
    visits: u64,
    repeats: usize,
    positions: Vec<(String, String)>,
    options: BenchOptions,
    slots: usize,
}

impl Bench {
    #[cfg(feature = "onnx")]
    fn run_onnx(self, config: Config, model: String) -> Result<()> {
        use rshogi_dl::onnx::{GpuProvider, ModelEvaluator, OnnxConfig, TensorRtOptions};

        let onnx = OnnxConfig {
            model_path: model.into(),
            gpu_id: -1,
            use_tensorrt: false,
            tensorrt_cache: None,
            batch_size: config.batch_size,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::default(),
        };
        let slots = self.slots;
        if slots > 1 {
            self.run(config, InferenceSlots::new(slots, move || ModelEvaluator::new(&onnx))?)
        } else {
            self.run(config, ModelEvaluator::new(&onnx)?)
        }
    }

    fn run(self, config: Config, inner: impl Evaluator) -> Result<()> {
        let Self {
            mode,
            visits,
            repeats,
            positions,
            options,
            slots,
        } = self;
        let threads = config.threads;
        let worker_batches = config.worker_batches;
        let tree_mib = config.tree_memory_mb;
        let cache_mib = options.cache_mib.unwrap_or(if mode == "default" { 0 } else { 951 });
        let ticks_per_second = std::process::Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|value| value.trim().parse::<f64>().ok());
        let batch_size = config.batch_size;
        let mut evaluator = if slots == 1 && batch_size > 1 {
            CachedEvaluator::with_batch_capacity_and_storage(
                inner,
                cache_mib,
                batch_size,
                PolicyStorage::FullPolicy,
            )?
        } else {
            CachedEvaluator::with_storage(inner, cache_mib, PolicyStorage::FullPolicy)?
        };
        let mut search = Search::new(config)?;
        search.set_track_pending_leaves(true);
        let stop = AtomicBool::new(false);
        let limits = Limits { visits, time: None };
        for (name, sfen) in positions {
            let mut pos = Position::new();
            pos.set_sfen(&sfen)?;
            let mut history = History::new(&pos);
            search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 1,
                    time: None,
                },
                &stop,
            )?;
            for _ in 0..repeats {
                evaluator.reset_stats();
                stop.store(false, Relaxed);
                let cpu_start = process_cpu_ticks().ok();
                let start = Instant::now();
                let (result, end, stopped) = {
                    let done = AtomicBool::new(false);
                    std::thread::scope(|timer_scope| {
                        let timer = options.stop_after.map(|delay| {
                            timer_scope.spawn({
                                let done = &done;
                                let stop = &stop;
                                move || {
                                    while !done.load(Relaxed) {
                                        let remaining = delay.saturating_sub(start.elapsed());
                                        if remaining.is_zero() {
                                            let sent = Instant::now();
                                            stop.store(true, Relaxed);
                                            return Some(sent);
                                        }
                                        std::thread::park_timeout(remaining);
                                    }
                                    None
                                }
                            })
                        });
                        let result = search.run_with_progress(
                            &mut pos,
                            &mut history,
                            &mut evaluator,
                            limits,
                            &stop,
                            (options.progress, |_| {}),
                        );
                        let end = Instant::now();
                        done.store(true, Relaxed);
                        let stopped = timer.and_then(|timer| {
                            timer.thread().unpark();
                            timer.join().expect("stop timer")
                        });
                        (result, end, stopped)
                    })
                };
                let result = result?;
                let elapsed = end - start;
                let cpu = cpu_start
                    .filter(|_| result.visits > 0)
                    .zip(process_cpu_ticks().ok())
                    .zip(ticks_per_second)
                    .map(|((start, end), ticks)| {
                        format!("{:.3}", (end - start) as f64 * 1e6 / ticks / result.visits as f64)
                    });
                ensure!(
                    options.stop_after.is_some()
                        || result.shared_memory_limit
                        || result.visits == visits,
                    "{name}: completed {} of {visits} visits",
                    result.visits
                );
                let stats = evaluator.stats();
                let shared = search.parallel_stats();
                let stop_ms = stopped.filter(|&sent| sent <= end).map_or_else(
                    || "n/a".to_owned(),
                    |sent| format!("{:.3}", (end - sent).as_secs_f64() * 1e3),
                );
                println!(
                    "{mode} {name} visits={} threads={threads} slots={slots} visits/s={:.1} process_cpu_us/visit={} collisions={} lock_waits={} lock_wait_us={:.1} stop_ms={stop_ms} cache_hits={}/{} nn_rows={} nn_batches={}",
                    result.visits,
                    result.visits as f64 / elapsed.as_secs_f64(),
                    cpu.as_deref().unwrap_or("n/a"),
                    shared.collisions,
                    shared.lock_waits,
                    shared.lock_wait.as_secs_f64() * 1e6,
                    stats.hits,
                    stats.requests,
                    evaluator.nn_positions(),
                    stats.nn_calls,
                );
                if let Some(memory) = search.shared_tree_memory_stats() {
                    println!(
                        "shared_tree {name} tree_mib_setting={tree_mib} tree_bytes={} active_bytes_min={} active_bytes_max={} retired_bytes_known={} retired_bytes_upper={} retired_roots={} oldest_retired_us={} memory_limit={}",
                        memory.total_bytes,
                        memory.total_bytes.saturating_sub(memory.retired_upper_bytes),
                        memory.total_bytes.saturating_sub(memory.retired_known_bytes),
                        memory.retired_known_bytes,
                        memory.retired_upper_bytes,
                        memory.retired_roots,
                        memory.oldest_retired.as_micros(),
                        u8::from(result.shared_memory_limit),
                    );
                }
                if shared.batches > 0 {
                    let batches = shared.batches as f64;
                    println!(
                        "handoff {name} threads={threads} worker_batches={worker_batches} max_pending_leaves={} prefetched_rows={} queue_us={:.2} ready_us={:.2}",
                        shared.max_pending_leaves,
                        shared.prefetched_rows,
                        shared.queue_delay.as_secs_f64() * 1e6 / batches,
                        shared.completion_delay.as_secs_f64() * 1e6 / batches,
                    );
                }
                #[cfg(feature = "inference-diagnostics")]
                if shared.batch_timings.batches > 0 {
                    let timing = shared.batch_timings;
                    let batches = timing.batches as f64;
                    println!(
                        "batch_timing {name} batches={} rows={} rows/s={:.1} elapsed_ms={:.3} collect_us={:.2} queue_us={:.2} inference_us={:.2} apply_us={:.2}",
                        timing.batches,
                        timing.rows,
                        timing.rows as f64 / elapsed.as_secs_f64(),
                        elapsed.as_secs_f64() * 1e3,
                        timing.collect.as_secs_f64() * 1e6 / batches,
                        timing.queue.as_secs_f64() * 1e6 / batches,
                        timing.inference.as_secs_f64() * 1e6 / batches,
                        timing.apply.as_secs_f64() * 1e6 / batches,
                    );
                }
                println!(
                    "result {mode} {name} best={} value={:08x} pv={:?} distribution={:?}",
                    result.best_move.to_usi(),
                    result.value.to_bits(),
                    result.pv.iter().map(|mv| mv.to_usi()).collect::<Vec<_>>(),
                    search
                        .root_move_stats()
                        .map(|stats| (stats.mv.to_usi(), stats.visits))
                        .collect::<Vec<_>>(),
                );
            }
        }
        Ok(())
    }
}
