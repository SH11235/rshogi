use std::sync::atomic::AtomicBool;
use std::time::Instant;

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

#[derive(Default)]
struct Dummy {
    slots: Option<InferenceSlots>,
}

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

    fn inference_slots(&mut self) -> Option<&mut InferenceSlots> {
        self.slots.as_mut()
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
        let (rows, _) = policies.as_chunks_mut::<MAX_MOVE_LABEL_NUM>();
        for (index, (value, logits)) in values.iter_mut().zip(rows).enumerate() {
            let (board, hands) = input
                .row(index)
                .and_then(EncodedInput::basic)
                .context("missing basic input row")?;
            *value = predict(board, hands, logits);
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

fn parity_config() -> Config {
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
        dlshogi_parent_stats: true,
        virtual_loss: true,
        discard_pending_leaf_collisions: true,
        generate_all_legal_moves: false,
        dlshogi_repetition: true,
        draw_value_mode: DrawValueMode::Mover,
        max_game_ply: 100_000,
        outcome_bounds: true,
        dlshogi_subtree_reuse: true,
        tree_memory_mb: 1024,
        batch_size: BATCH_SIZE,
        leaf_mate_plies: 5,
        ..Config::default()
    }
}

fn search_thread_cpu_ns() -> Result<u64> {
    std::fs::read_to_string("/proc/thread-self/schedstat")?
        .split_ascii_whitespace()
        .next()
        .context("missing search thread CPU time")?
        .parse()
        .context("invalid search thread CPU time")
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "parity".into());
    let visits = args.next().map_or(Ok(2048), |arg| arg.parse::<u64>())?;
    let repeats = args.next().map_or(Ok(1), |arg| arg.parse::<usize>())?;
    let position = args.next();
    ensure!(
        visits > 0
            && repeats > 0
            && args.next().is_none()
            && position.as_ref().is_none_or(|name| POSITIONS.iter().any(|(n, _)| n == name)),
        "usage: dl_search_bench [parity|default] [visits] [repeats] [position]"
    );
    let (config, cache_mib, slots) = match mode.as_str() {
        "default" => (Config::default(), 0, None),
        "parity" => (parity_config(), 951, Some(InferenceSlots::new(2, || Ok(Dummy::default()))?)),
        _ => anyhow::bail!("unknown search configuration {mode}"),
    };
    let mut evaluator = CachedEvaluator::with_batch_capacity_and_storage(
        Dummy { slots },
        cache_mib,
        config.batch_size,
        PolicyStorage::FullPolicy,
    )?;
    let mut search = Search::new(config)?;
    let stop = AtomicBool::new(false);
    let limits = Limits { visits, time: None };
    for (name, sfen) in POSITIONS {
        if position.as_deref().is_some_and(|requested| requested != name) {
            continue;
        }
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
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
            let cpu_start = search_thread_cpu_ns().ok();
            let start = Instant::now();
            let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
            let elapsed = start.elapsed();
            let cpu = cpu_start.zip(search_thread_cpu_ns().ok()).map(|(start, end)| {
                format!("{:.3}", (end - start) as f64 / 1000.0 / result.visits as f64)
            });
            ensure!(
                result.visits == visits,
                "{name}: completed {} of {visits} visits",
                result.visits
            );
            let stats = evaluator.stats();
            println!(
                "{mode} {name} {visits} visits cpu_us/visit={} wall_us/visit={:.3} cache_hits={}/{}",
                cpu.as_deref().unwrap_or("n/a"),
                elapsed.as_secs_f64() * 1e6 / visits as f64,
                stats.hits,
                stats.requests,
            );
            println!(
                "result {mode} {name} best={} value={:08x} pv={:?} distribution={:?}",
                result.best_move.to_usi(),
                result.value.to_bits(),
                result.pv.iter().map(|mv| mv.to_usi()).collect::<Vec<_>>(),
                search.root_move_visits().map(|(mv, n)| (mv.to_usi(), n)).collect::<Vec<_>>(),
            );
        }
    }
    Ok(())
}
