mod support;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_dl::onnx::{
    ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions, parse_tensorrt_batch_profiles,
};
use rshogi_dl::{
    Evaluator, InferenceStage, InferenceTimings, InputBatchBuffer, InputFormat,
    features::MAX_MOVE_LABEL_NUM,
};

struct Config {
    onnx: OnnxConfig,
    options: ModelOptions,
    rows: usize,
    runs: u32,
    reference: Option<PathBuf>,
    compare_tolerance: Option<f32>,
}

impl Config {
    fn parse(args: &[String]) -> Result<Self> {
        let [model, cache, rows, runs, options @ ..] = args else {
            anyhow::bail!(
                "usage: inference_call MODEL CACHE_DIR|cpu BATCH RUNS [--capacity N] [--profiles BOUNDS] [--compare BASELINE_MODEL] [--compare-tolerance MAX_ABS_DIFF] [--profile PREFIX]"
            );
        };
        let rows: usize = rows.parse()?;
        let runs: u32 = runs.parse()?;
        ensure!(
            (1..=256).contains(&rows) && runs > 0,
            "expected batch 1..=256 and positive runs"
        );
        let mut settings = ModelOptions::default();
        let mut capacity = rows;
        let mut reference = None;
        let mut compare_tolerance: Option<f32> = None;
        let mut profiles = Vec::new();
        let mut option = options.iter();
        while let Some(name) = option.next() {
            let value = option.next().with_context(|| format!("missing value for {name}"))?;
            match name.as_str() {
                "--capacity" => capacity = value.parse()?,
                "--compare" => reference = Some(PathBuf::from(value)),
                "--compare-tolerance" => compare_tolerance = Some(value.parse()?),
                "--profiles" => profiles = parse_tensorrt_batch_profiles(value)?,
                "--profile" => settings.profiling = Some(PathBuf::from(value)),
                _ => anyhow::bail!("unknown argument {name}"),
            }
        }
        ensure!((rows..=256).contains(&capacity), "expected batch <= capacity <= 256");
        if let Some(tolerance) = compare_tolerance {
            ensure!(
                reference.is_some() && tolerance.is_finite() && tolerance >= 0.0,
                "--compare-tolerance requires --compare and a non-negative finite tolerance"
            );
        }
        let gpu = cache != "cpu";
        Ok(Self {
            onnx: OnnxConfig {
                model_path: model.into(),
                gpu_id: if gpu { 0 } else { -1 },
                use_tensorrt: gpu,
                tensorrt_cache: gpu.then(|| PathBuf::from(cache)),
                batch_size: capacity,
                tensorrt_batch_profiles: profiles,
                tensorrt: TensorRtOptions {
                    cache_per_configuration: gpu,
                    ..Default::default()
                },
                intra_threads: 1,
                gpu_provider: Default::default(),
            },
            options: settings,
            rows,
            runs,
            reference,
            compare_tolerance,
        })
    }
}

fn main() {
    support::finish(run(Config::parse(&std::env::args().skip(1).collect::<Vec<_>>())));
}

fn run(config: Result<Config>) -> Result<()> {
    let Config {
        mut onnx,
        options,
        rows,
        runs,
        reference,
        compare_tolerance,
    } = config?;
    let mut evaluator = ModelEvaluator::with_options(&onnx, &options)?;
    ensure!(evaluator.input_format() == Some(InputFormat::Basic), "basic model required");

    let prep = Instant::now();
    let positions = encoded_positions(rows, 0x64a4_b956_2fd2_0873)?;
    let prep = prep.elapsed();
    let mut values = vec![0.0; rows];
    let mut policies = vec![0.0; rows * MAX_MOVE_LABEL_NUM];
    const WARMUP: u32 = 5;
    for _ in 0..WARMUP {
        evaluator.evaluate_encoded_batch(positions.view(), &mut values, &mut policies)?;
    }
    let before = evaluator.inference_timings().context("missing inference timings")?;
    let start = Instant::now();
    for _ in 0..runs {
        evaluator.evaluate_encoded_batch(positions.view(), &mut values, &mut policies)?;
    }
    let total = start.elapsed();
    let delta = evaluator
        .inference_timings()
        .and_then(|after| after.checked_since(before))
        .context("invalid inference timings")?;
    ensure!(delta.forward_calls == u64::from(runs), "unexpected forward call count");
    println!("batch={rows} capacity={} runs={runs} warmup={WARMUP}", onnx.batch_size);
    println!("position_generation_and_encode_once_us={:.3}", prep.as_secs_f64() * 1e6);
    print_timings(delta, runs);
    println!("total_us_per_call={:.3}", total.as_secs_f64() * 1e6 / f64::from(runs));

    if options.profiling.is_some() {
        println!("ort_profile={}", evaluator.end_profiling()?);
    }
    if let Some(path) = reference {
        onnx.model_path = path;
        onnx.tensorrt_batch_profiles.clear();
        let mut reference = ModelEvaluator::new(&onnx)?;
        let mut expected_values = vec![0.0; rows];
        let mut expected_policies = vec![0.0; rows * MAX_MOVE_LABEL_NUM];
        let second_batch = encoded_positions(rows, 0x1237_cdf0_30a1_8927)?;
        let mut value_diff = Comparison::default();
        let mut policy_diff = Comparison::default();
        for (i, batch) in [&positions, &second_batch].into_iter().enumerate() {
            if i != 0 {
                evaluator.evaluate_encoded_batch(batch.view(), &mut values, &mut policies)?;
            }
            reference.evaluate_encoded_batch(
                batch.view(),
                &mut expected_values,
                &mut expected_policies,
            )?;
            value_diff.update(&values, &expected_values);
            policy_diff.update(&policies, &expected_policies);
        }
        let bitwise_equal = !value_diff.bits_differ && !policy_diff.bits_differ;
        println!("value_and_policy_bitwise_equal={bitwise_equal}");
        println!("value_max_abs_diff={}", value_diff.max_abs_diff);
        println!("policy_max_abs_diff={}", policy_diff.max_abs_diff);
        if let Some(tolerance) = compare_tolerance {
            ensure!(
                value_diff.max_abs_diff.max(policy_diff.max_abs_diff) <= tolerance,
                "output difference exceeds tolerance {tolerance}"
            );
        } else {
            ensure!(bitwise_equal, "outputs differ bitwise");
        }
    }
    Ok(())
}

#[derive(Default)]
struct Comparison {
    bits_differ: bool,
    max_abs_diff: f32,
}

impl Comparison {
    fn update(&mut self, actual: &[f32], expected: &[f32]) {
        for (&actual, &expected) in actual.iter().zip(expected) {
            self.bits_differ |= actual.to_bits() != expected.to_bits();
            self.max_abs_diff = self.max_abs_diff.max((actual - expected).abs());
        }
    }
}

fn encoded_positions(rows: usize, mut seed: u64) -> Result<InputBatchBuffer> {
    let mut positions = InputBatchBuffer::new(InputFormat::Basic, rows)?;
    let mut pos = Position::new();
    pos.set_hirate();
    for row in 0..rows {
        let mut legal = MoveList::new();
        generate_legal_all(&pos, &mut legal);
        if legal.is_empty() || row % 128 == 127 {
            pos.set_hirate();
        } else {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let mv = legal[(seed >> 32) as usize % legal.len()];
            pos.do_move(mv, pos.gives_check(mv));
        }
        positions.push(&pos)?;
    }
    Ok(positions)
}

fn print_timings(delta: InferenceTimings, runs: u32) {
    let get = |stage: InferenceStage| delta.stages[stage as usize].nanoseconds;
    let us = |ns: u64| ns as f64 / f64::from(runs) / 1e3;
    for stage in InferenceStage::ALL {
        println!("{}_us_per_call={:.3}", stage.name(), us(get(stage)));
    }
    let binding = get(InferenceStage::BindingSetup)
        + get(InferenceStage::InputBind)
        + get(InferenceStage::OutputBind);
    println!("binding_total_us_per_call={:.3}", us(binding));
}
