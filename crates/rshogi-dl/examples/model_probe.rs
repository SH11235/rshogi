mod support;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};
use rshogi_dl::onnx::{ModelEvaluator, ModelOptions, OnnxConfig};
use rshogi_dl::output_difference::{OutputDifference, OutputDifferenceLimits};
use rshogi_dl::{Evaluator, InputBatchBuffer, InputBuffer, InputFormat};
use std::io::{self, BufRead};
use std::path::PathBuf;

fn main() {
    support::finish(run_command());
}

fn compare_arguments(args: &[String]) -> Option<&[String]> {
    match args {
        [_, command, option, ..] if command == "compare" && option.starts_with("--") => {
            Some(&args[2..])
        }
        _ => None,
    }
}

fn run_command() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if let Some(options) = compare_arguments(&args) {
        return compare(options);
    }
    ensure!(
        (4..=8).contains(&args.len()),
        "usage: model_probe MODEL DEVICE MAX_BATCH [PROFILE_PREFIX|-] [CUDA_TF32] [batch|parallel|values|encoded|encoded-batch] [auto|basic|tokens]; SFEN lines on stdin"
    );
    let api = args.get(6).map(String::as_str).unwrap_or("batch");
    let input_format = args.get(7).map(String::as_str).unwrap_or("auto");
    ensure!(
        matches!(api, "batch" | "parallel" | "values" | "encoded" | "encoded-batch"),
        "invalid API"
    );
    ensure!(matches!(input_format, "auto" | "basic" | "tokens"), "invalid input format");
    ensure!(
        matches!(api, "encoded" | "encoded-batch") || input_format == "auto",
        "input format override requires encoded API"
    );
    let config = OnnxConfig {
        model_path: args[1].clone().into(),
        gpu_id: args[2].parse()?,
        use_tensorrt: false,
        tensorrt_cache: None,
        batch_size: args[3].parse()?,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: Default::default(),
        intra_threads: 1,
        gpu_provider: Default::default(),
    };
    let options = ModelOptions {
        cuda_tf32: args.get(5).map(|value| value.parse()).transpose()?.unwrap_or(true),
        profiling: args.get(4).filter(|path| path.as_str() != "-").map(Into::into),
        ..ModelOptions::default()
    };
    let mut evaluator = ModelEvaluator::with_options(&config, &options)?;
    let mut positions = Vec::new();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let mut pos = Position::new();
        pos.set_sfen(&line)?;
        positions.push(pos);
        let limit = if api == "values" {
            1024
        } else {
            config.batch_size
        };
        ensure!(positions.len() <= limit, "input exceeds probe limit");
    }
    let output_capacity = if api == "values" { 0 } else { positions.len() };
    let mut values = Vec::with_capacity(output_capacity);
    let mut policy = Vec::with_capacity(output_capacity * rshogi_dl::features::MAX_MOVE_LABEL_NUM);
    if api == "values" {
        values = evaluator.evaluate_values(&positions)?;
    } else if api == "parallel" {
        evaluator.evaluate_with_policy_iter(positions.par_iter(), &mut values, &mut policy)?;
    } else if api != "batch" {
        let format = match input_format {
            "basic" => InputFormat::Basic,
            "tokens" => InputFormat::StmTokensV1,
            _ => evaluator
                .input_format()
                .ok_or_else(|| anyhow::anyhow!("missing input format"))?,
        };
        if api == "encoded-batch" {
            let mut buffer = InputBatchBuffer::new(format, config.batch_size)?;
            for position in &positions {
                buffer.push(position)?;
            }
            values.resize(positions.len(), 0.0);
            policy.resize(positions.len() * rshogi_dl::features::MAX_MOVE_LABEL_NUM, 0.0);
            evaluator.evaluate_encoded_batch(buffer.view(), &mut values, &mut policy)?;
        } else {
            let mut buffer = InputBuffer::new(format)?;
            for position in &positions {
                let start = policy.len();
                policy.resize(start + rshogi_dl::features::MAX_MOVE_LABEL_NUM, 0.0);
                let value = evaluator
                    .evaluate_encoded(buffer.encode(position)?, &mut policy[start..])?
                    .ok_or_else(|| anyhow::anyhow!("encoded scalar evaluation is unsupported"))?;
                values.push(value);
            }
        }
    } else {
        evaluator.evaluate_with_policy(&positions, &mut values, &mut policy)?;
    }
    let policy: Vec<_> = policy
        .as_chunks::<{ rshogi_dl::features::MAX_MOVE_LABEL_NUM }>()
        .0
        .iter()
        .map(|row| row.as_slice())
        .collect();
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({"policy":policy,"values":values}),
    )?;
    if options.profiling.is_some() {
        eprintln!("profile: {}", evaluator.end_profiling()?);
    }
    Ok(())
}

const COMPARE_USAGE: &str = "usage: model_probe compare --reference-model MODEL [--reference-device N] \
[--reference-precision fp32|tf32|tensorrt-fp16] [--candidate-model MODEL] [--candidate-device N] \
[--candidate-precision fp32|tf32|tensorrt-fp16] [--batch-size N] [--tensorrt-cache DIR] \
[--max-value-diff X] [--max-legal-total-variation X] [--max-policy-diff X] [--max-top-mismatches N]; SFEN lines on stdin";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Precision {
    Fp32,
    Tf32,
    TensorRtFp16,
}

impl Precision {
    fn parse(text: &str) -> Result<Self> {
        match text {
            "fp32" => Ok(Self::Fp32),
            "tf32" => Ok(Self::Tf32),
            "tensorrt-fp16" => Ok(Self::TensorRtFp16),
            _ => bail!("invalid precision: {text}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Fp32 => "fp32",
            Self::Tf32 => "tf32",
            Self::TensorRtFp16 => "tensorrt-fp16",
        }
    }
}

#[derive(PartialEq)]
struct Setting {
    model: PathBuf,
    device: i32,
    precision: Precision,
}

impl Setting {
    fn new(model: PathBuf, device: i32, precision: Precision) -> Result<Self> {
        let model = model
            .canonicalize()
            .with_context(|| format!("cannot resolve model {}", model.display()))?;
        Ok(Self {
            model,
            device: device.max(-1),
            precision,
        })
    }

    fn load(&self, batch_size: usize, tensorrt_cache: Option<&PathBuf>) -> Result<ModelEvaluator> {
        ensure!(self.device >= 0 || self.precision == Precision::Fp32, "CPU supports only fp32");
        let tensorrt = self.precision == Precision::TensorRtFp16;
        let config = OnnxConfig {
            model_path: self.model.clone(),
            gpu_id: self.device,
            use_tensorrt: tensorrt,
            tensorrt_cache: tensorrt_cache.filter(|_| tensorrt).cloned(),
            batch_size,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: Default::default(),
            intra_threads: 1,
            gpu_provider: Default::default(),
        };
        let options = ModelOptions {
            cuda_tf32: self.precision != Precision::Fp32,
            ..ModelOptions::default()
        };
        ModelEvaluator::with_options(&config, &options)
    }

    fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "model": self.model, "device": self.device, "precision": self.precision.name(),
        })
    }
}

fn compare(args: &[String]) -> Result<()> {
    let mut reference_model = None;
    let mut candidate_model = None;
    let mut reference_device = -1;
    let mut candidate_device = None;
    let mut reference_precision = Precision::Fp32;
    let mut candidate_precision = Precision::Fp32;
    let mut batch_size = 16usize;
    let mut tensorrt_cache = None;
    let mut limits = OutputDifferenceLimits::default();
    let mut rest = args.iter();
    while let Some(name) = rest.next() {
        let value =
            rest.next().with_context(|| format!("{name} needs a value\n{COMPARE_USAGE}"))?;
        let invalid = || format!("invalid {name}: {value}");
        let limit = || -> Result<f64> {
            let limit: f64 = value.parse().with_context(invalid)?;
            ensure!(limit >= 0.0, "{name} must be non-negative");
            Ok(limit)
        };
        match name.as_str() {
            "--reference-model" => reference_model = Some(PathBuf::from(value)),
            "--candidate-model" => candidate_model = Some(PathBuf::from(value)),
            "--reference-device" => reference_device = value.parse().with_context(invalid)?,
            "--candidate-device" => candidate_device = Some(value.parse().with_context(invalid)?),
            "--reference-precision" => reference_precision = Precision::parse(value)?,
            "--candidate-precision" => candidate_precision = Precision::parse(value)?,
            "--batch-size" => {
                batch_size = value.parse().with_context(invalid)?;
                ensure!(batch_size > 0, "--batch-size must be positive");
            }
            "--tensorrt-cache" => tensorrt_cache = Some(PathBuf::from(value)),
            "--max-value-diff" => limits.value_max_abs = Some(limit()?),
            "--max-legal-total-variation" => limits.legal_total_variation_max = Some(limit()?),
            "--max-policy-diff" => limits.policy_max_abs = Some(limit()?),
            "--max-top-mismatches" => {
                limits.legal_top_mismatches = Some(value.parse().with_context(invalid)?)
            }
            _ => bail!("unknown option: {name}\n{COMPARE_USAGE}"),
        }
    }
    let reference_model = reference_model.context(COMPARE_USAGE)?;
    let reference = Setting::new(reference_model.clone(), reference_device, reference_precision)?;
    let candidate = Setting::new(
        candidate_model.unwrap_or(reference_model),
        candidate_device.unwrap_or(reference_device),
        candidate_precision,
    )?;
    ensure!(reference != candidate, "reference and candidate are the same setting");
    let mut reference_evaluator = reference.load(batch_size, tensorrt_cache.as_ref())?;
    let mut candidate_evaluator = candidate.load(batch_size, tensorrt_cache.as_ref())?;

    let mut difference = OutputDifference::default();
    let mut positions = Vec::with_capacity(batch_size);
    let mut outputs = CompareOutputs::default();
    for (index, line) in io::stdin().lock().lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let mut position = Position::new();
        position.set_sfen(&line).with_context(|| format!("stdin line {}", index + 1))?;
        positions.push(position);
        if positions.len() == batch_size {
            outputs.add_batch(
                &positions,
                &mut reference_evaluator,
                &mut candidate_evaluator,
                &mut difference,
            )?;
            positions.clear();
        }
    }
    if !positions.is_empty() {
        outputs.add_batch(
            &positions,
            &mut reference_evaluator,
            &mut candidate_evaluator,
            &mut difference,
        )?;
    }
    ensure!(difference.positions() > 0, "no positions on stdin");

    let failures = difference.exceeded(&limits);
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({
            "reference": reference.describe(),
            "candidate": candidate.describe(),
            "batch_size": batch_size,
            "positions": difference.positions(),
            "positions_without_legal_moves": difference.positions_without_legal_moves(),
            "value_max_abs": difference.value_max_abs(),
            "value_mean_abs": difference.value_mean_abs(),
            "legal_total_variation_max": difference.legal_total_variation_max(),
            "legal_total_variation_mean": difference.legal_total_variation_mean(),
            "legal_top_mismatches": difference.legal_top_mismatches(),
            "policy_max_abs": difference.policy_max_abs(),
            "passed": failures.is_empty(),
            "failures": failures,
        }),
    )?;
    println!();
    ensure!(failures.is_empty(), "output difference exceeds limits: {}", failures.join("; "));
    Ok(())
}

#[derive(Default)]
struct CompareOutputs {
    reference_values: Vec<f32>,
    reference_policy: Vec<f32>,
    candidate_values: Vec<f32>,
    candidate_policy: Vec<f32>,
    legal_labels: Vec<usize>,
}

impl CompareOutputs {
    fn add_batch(
        &mut self,
        positions: &[Position],
        reference: &mut ModelEvaluator,
        candidate: &mut ModelEvaluator,
        difference: &mut OutputDifference,
    ) -> Result<()> {
        self.reference_values.clear();
        self.reference_policy.clear();
        self.candidate_values.clear();
        self.candidate_policy.clear();
        reference.evaluate_with_policy(
            positions,
            &mut self.reference_values,
            &mut self.reference_policy,
        )?;
        candidate.evaluate_with_policy(
            positions,
            &mut self.candidate_values,
            &mut self.candidate_policy,
        )?;
        for (index, position) in positions.iter().enumerate() {
            let mut legal = MoveList::new();
            generate_legal_all(position, &mut legal);
            let side = position.side_to_move();
            self.legal_labels.clear();
            self.legal_labels.extend(legal.iter().map(|m| make_move_label(*m, side)));
            let row = index * MAX_MOVE_LABEL_NUM..(index + 1) * MAX_MOVE_LABEL_NUM;
            difference
                .add(
                    &self.legal_labels,
                    self.reference_values[index],
                    &self.reference_policy[row.clone()],
                    self.candidate_values[index],
                    &self.candidate_policy[row],
                )
                .with_context(|| format!("position {}", position.to_sfen()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_model_name_and_compare_options() {
        let positional = ["model_probe", "compare", "-1", "1"].map(String::from);
        assert!(compare_arguments(&positional).is_none());
        let comparison = ["model_probe", "compare", "--reference-model", "m"].map(String::from);
        assert_eq!(compare_arguments(&comparison), Some(&comparison[2..]));
    }

    #[test]
    fn cpu_aliases_and_model_paths_refer_to_the_same_setting() -> Result<()> {
        let path = PathBuf::from("Cargo.toml");
        let cpu = Setting::new(path.clone(), -2, Precision::Fp32)?;
        assert_eq!(cpu.describe()["device"], -1);
        let args = [
            "--reference-model",
            "Cargo.toml",
            "--candidate-model",
            path.canonicalize()?.to_str().unwrap(),
            "--candidate-device",
            "-2",
        ]
        .map(String::from);
        assert_eq!(
            compare(&args).unwrap_err().to_string(),
            "reference and candidate are the same setting"
        );
        Ok(())
    }

    #[test]
    fn zero_batch_size_is_rejected_before_model_access() {
        let args = ["--batch-size", "0"].map(String::from);
        assert_eq!(compare(&args).unwrap_err().to_string(), "--batch-size must be positive");
    }
}
