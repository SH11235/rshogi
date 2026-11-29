mod support;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use rshogi_core::position::Position;
use rshogi_dl::onnx::{ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions};
use rshogi_dl::{Evaluator, InputBatchBuffer};

const USAGE: &str = "usage: tensorrt_engine MODEL DEVICE MAX_BATCH CACHE_DIR [--per-configuration] [--cuda-graph] [--timing-cache] [--context-memory-sharing] [--layer-norm-fp32]";

fn main() {
    support::finish(run_command());
}

struct Arguments {
    config: OnnxConfig,
    cuda_graph: bool,
}

fn parse(args: &[String]) -> Result<Arguments> {
    ensure!(args.len() >= 4, USAGE);
    let mut tensorrt = TensorRtOptions::default();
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
        tensorrt,
    };
    ensure!(config.gpu_id >= 0, "DEVICE must be a CUDA device id");
    ensure!((1..=256).contains(&config.batch_size), "MAX_BATCH must be 1..=256");
    Ok(Arguments { config, cuda_graph })
}

fn engine_files(directory: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            engine_files(&path, found)?;
        } else if path.extension().is_some_and(|extension| extension == "engine") {
            found.push(path);
        }
    }
    Ok(())
}

fn run_command() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Arguments { config, cuda_graph } = parse(&args)?;
    let options = ModelOptions::default();
    let mut evaluator = if cuda_graph {
        ModelEvaluator::with_tensorrt_graph(&config, &options)?
    } else {
        ModelEvaluator::with_options(&config, &options)?
    };
    let format = evaluator
        .input_format()
        .ok_or_else(|| anyhow::anyhow!("model has no declared input format"))?;
    let mut position = Position::new();
    position.set_hirate();
    // USI エンジンの warmup と同じ 1 局面と最大 batch を流し、保存したエンジンで実行できることまで確かめる。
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
    let root = config.tensorrt_cache.as_deref().expect("cache directory was set");
    let mut engines = Vec::new();
    engine_files(root, &mut engines)?;
    ensure!(!engines.is_empty(), "no engine file was written under {}", root.display());
    engines.sort();
    for engine in engines {
        println!("{}", engine.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn arguments_default_to_the_flat_cache_and_reject_invalid_values() -> Result<()> {
        let parsed = parse(&arguments("model.onnx 0 16 cache"))?;
        assert!(parsed.config.use_tensorrt && !parsed.cuda_graph);
        assert_eq!(parsed.config.tensorrt, TensorRtOptions::default());
        assert_eq!(parsed.config.batch_size, 16);
        assert_eq!(parsed.config.tensorrt_cache, Some("cache".into()));
        let parsed = parse(&arguments("model.onnx 1 8 cache --cuda-graph --per-configuration"))?;
        assert!(parsed.cuda_graph && parsed.config.tensorrt.cache_per_configuration);
        assert_eq!(parsed.config.gpu_id, 1);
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

    #[test]
    fn engine_files_are_found_in_nested_directories() -> Result<()> {
        let root = std::env::temp_dir()
            .join(format!("rshogi-dl-tensorrt-engine-example-{}", std::process::id()));
        std::fs::create_dir_all(root.join("nested"))?;
        std::fs::write(root.join("nested").join("a.engine"), b"")?;
        std::fs::write(root.join("b.profile"), b"")?;
        let mut found = Vec::new();
        let result = engine_files(&root, &mut found);
        std::fs::remove_dir_all(&root)?;
        result?;
        assert_eq!(found, [root.join("nested").join("a.engine")]);
        Ok(())
    }
}
