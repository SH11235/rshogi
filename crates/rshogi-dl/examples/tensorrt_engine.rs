mod support;

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Result, bail, ensure};
use rshogi_core::position::Position;
use rshogi_dl::onnx::{ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions};
use rshogi_dl::{Evaluator, InputBatchBuffer};

const USAGE: &str = "usage: tensorrt_engine MODEL DEVICE MAX_BATCH CACHE_DIR [OPTIONS]
  --per-configuration       TensorRTCachePerConfiguration=true (default)
  --cuda-graph              TensorRTGraph=true
  --timing-cache            TensorRTTimingCache=true
  --context-memory-sharing  TensorRTContextMemorySharing=true
  --layer-norm-fp32         TensorRTLayerNormFP32=true";

fn main() {
    support::finish(run_command());
}

struct Arguments {
    config: OnnxConfig,
    cuda_graph: bool,
}

fn parse(args: &[String]) -> Result<Arguments> {
    ensure!(args.len() >= 4, USAGE);
    let mut tensorrt = TensorRtOptions {
        cache_per_configuration: true,
        ..Default::default()
    };
    let mut cuda_graph = false;
    for flag in &args[4..] {
        match flag.as_str() {
            "--per-configuration" => tensorrt.cache_per_configuration = true,
            "--cuda-graph" => cuda_graph = true,
            "--timing-cache" => tensorrt.timing_cache = true,
            "--layer-norm-fp32" => tensorrt.layer_norm_fp32 = true,
            "--context-memory-sharing" => tensorrt.context_memory_sharing = true,
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    let config = OnnxConfig {
        model_path: PathBuf::from(&args[0]),
        gpu_id: args[1].parse()?,
        use_tensorrt: true,
        tensorrt_cache: Some(PathBuf::from(&args[3])),
        batch_size: args[2].parse()?,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt,
        intra_threads: 1,
        gpu_provider: Default::default(),
    };
    ensure!(config.gpu_id >= 0, "DEVICE must be a CUDA device id");
    ensure!((1..=256).contains(&config.batch_size), "MAX_BATCH must be 1..=256");
    Ok(Arguments { config, cuda_graph })
}

type EngineFiles = BTreeMap<PathBuf, (u64, SystemTime)>;

fn engine_files(directory: &Path) -> Result<EngineFiles> {
    let mut files = EngineFiles::new();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "engine") {
            let metadata = entry.metadata()?;
            if metadata.is_file() {
                files.insert(path, (metadata.len(), metadata.modified()?));
            }
        }
    }
    Ok(files)
}

fn report_engines(directory: &Path, before: &EngineFiles, mut out: impl Write) -> Result<()> {
    let mut after = engine_files(directory)?;
    after.retain(|_, (size, _)| *size > 0);
    ensure!(!after.is_empty(), "no engine file exists in {}", directory.display());
    let mut changed = false;
    for (path, stamp) in after {
        let status = match before.get(&path) {
            None => "new",
            Some(previous) if *previous != stamp => "updated",
            Some(_) => "existing",
        };
        changed |= status != "existing";
        writeln!(out, "{status} candidate\t{}", path.display())?;
    }
    if !changed {
        writeln!(
            out,
            "No new or updated engines; existing cache candidates may have been reused."
        )?;
    }
    Ok(())
}

fn run_command() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Arguments { config, cuda_graph } = parse(&args)?;
    eprintln!("TensorRTCachePerConfiguration: true");
    let options = ModelOptions::default();
    let mut snapshot = None;
    let mut evaluator =
        ModelEvaluator::with_cache_observer(&config, &options, cuda_graph, |path| {
            snapshot = Some((path.to_owned(), engine_files(path)?));
            Ok(())
        })?;
    let (directory, before) =
        snapshot.ok_or_else(|| anyhow::anyhow!("engine cache directory is not set"))?;
    let format = evaluator
        .input_format()
        .ok_or_else(|| anyhow::anyhow!("model has no declared input format"))?;
    let mut position = Position::new();
    position.set_hirate();
    for rows in [1, config.batch_size] {
        let mut inputs = InputBatchBuffer::new(format, rows)?;
        for _ in 0..rows {
            inputs.push(&position)?;
        }
        let mut values = vec![0.0; rows];
        let mut policies = vec![0.0; rows * rshogi_dl::features::MAX_MOVE_LABEL_NUM];
        evaluator.evaluate_encoded_batch(inputs.view(), &mut values, &mut policies)?;
    }
    drop(evaluator);
    report_engines(&directory, &before, std::io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_new_updated_and_existing_candidates_in_the_session_directory() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("rshogi-dl-engine-report-{}", std::process::id()));
        let directory = root.join("session");
        let empty = engine_files(&directory)?;
        std::fs::create_dir_all(&directory)?;
        std::fs::write(root.join("outside.engine"), b"other configuration")?;
        std::fs::write(directory.join("cache.profile"), b"profile")?;
        std::fs::write(directory.join("empty.engine"), b"")?;
        assert!(report_engines(&directory, &empty, Vec::new()).is_err());

        let old = directory.join("old.engine");
        let updated = directory.join("updated.engine");
        let new = directory.join("new.engine");
        std::fs::write(&old, b"x")?;
        std::fs::write(&updated, b"old")?;
        let before = engine_files(&directory)?;
        std::fs::write(&updated, b"rewritten")?;
        std::fs::write(&new, b"engine")?;

        let mut output = Vec::new();
        report_engines(&directory, &before, &mut output)?;
        assert_eq!(
            String::from_utf8(output)?,
            format!(
                "new candidate\t{}\nexisting candidate\t{}\nupdated candidate\t{}\n",
                new.display(),
                old.display(),
                updated.display()
            )
        );
        let mut output = Vec::new();
        report_engines(&directory, &engine_files(&directory)?, &mut output)?;
        let report = String::from_utf8(output)?;
        assert_eq!(report.lines().filter(|line| line.starts_with("existing candidate")).count(), 3);
        assert!(report.contains("No new or updated engines"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn arguments(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn arguments_use_default_tensorrt_options_and_reject_invalid_values() -> Result<()> {
        let parsed = parse(&arguments("model.onnx 0 16 cache"))?;
        assert!(parsed.config.use_tensorrt && !parsed.cuda_graph);
        assert_eq!(
            parsed.config.tensorrt,
            TensorRtOptions {
                cache_per_configuration: true,
                ..Default::default()
            }
        );
        assert_eq!(parsed.config.batch_size, 16);
        assert_eq!(parsed.config.tensorrt_cache, Some("cache".into()));
        let parsed = parse(&arguments("model.onnx 1 8 cache --cuda-graph --per-configuration"))?;
        assert!(parsed.cuda_graph && parsed.config.tensorrt.cache_per_configuration);
        assert_eq!(parsed.config.gpu_id, 1);
        let parsed = parse(&arguments(
            "model.onnx 0 8 cache --timing-cache --context-memory-sharing --layer-norm-fp32",
        ))?;
        assert_eq!(
            parsed.config.tensorrt,
            TensorRtOptions {
                cache_per_configuration: true,
                timing_cache: true,
                context_memory_sharing: true,
                layer_norm_fp32: true,
            }
        );
        for invalid in [
            "model.onnx 0 16",
            "model.onnx -1 16 cache",
            "model.onnx 0 0 cache",
            "model.onnx 0 257 cache",
            "model.onnx 0 16 cache --unknown",
        ] {
            assert!(parse(&arguments(invalid)).is_err());
        }
        Ok(())
    }
}
