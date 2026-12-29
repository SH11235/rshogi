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

fn engine_files(directory: &Path, cuda_graph: bool) -> Result<EngineFiles> {
    let mut files = EngineFiles::new();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if cuda_graph && entry.file_type()?.is_dir() {
            files.extend(engine_files(&path, true)?);
        } else if path.extension().is_some_and(|ext| ext == "engine") {
            let metadata = entry.metadata()?;
            if metadata.is_file() {
                files.insert(path, (metadata.len(), metadata.modified()?));
            }
        }
    }
    Ok(files)
}

fn report_engines(
    directory: &Path,
    cuda_graph: bool,
    before: &EngineFiles,
    mut out: impl Write,
) -> Result<()> {
    let mut after = engine_files(directory, cuda_graph)?;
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
            snapshot = Some((path.to_owned(), engine_files(path, cuda_graph)?));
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
    report_engines(&directory, cuda_graph, &before, std::io::stdout().lock())
}

#[test]
fn graph_report_includes_fixed_width_engines() -> Result<()> {
    let directory = std::env::temp_dir().join(format!(
        "rshogi-engine-report-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_nanos()
    ));
    std::fs::create_dir(&directory)?;
    let fixed = directory.join("fixed-rows4").join("provider-level");
    let dynamic = directory.join("dynamic.engine");
    let graph = fixed.join("graph.engine");
    std::fs::write(&dynamic, [1])?;
    let before = engine_files(&directory, true)?;
    std::fs::create_dir_all(&fixed)?;
    std::fs::write(&graph, [2])?;
    assert_eq!(engine_files(&directory, false)?, before);
    let mut output = Vec::new();
    report_engines(&directory, true, &before, &mut output)?;
    let output = String::from_utf8(output)?;
    assert!(output.contains(&format!("existing candidate\t{}", dynamic.display())));
    assert!(output.contains(&format!("new candidate\t{}", graph.display())));
    std::fs::remove_dir_all(directory)?;
    Ok(())
}
