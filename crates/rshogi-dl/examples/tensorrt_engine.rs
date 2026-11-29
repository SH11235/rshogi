mod support;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use rshogi_core::position::Position;
use rshogi_dl::onnx::{
    ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions, tensorrt_engine_cache_dir,
};
use rshogi_dl::{Evaluator, InputBatchBuffer};

const USAGE: &str = "usage: tensorrt_engine MODEL DEVICE MAX_BATCH CACHE_DIR [OPTIONS]
  --per-configuration       TensorRTCachePerConfiguration=true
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
        intra_threads: 1,
        gpu_provider: Default::default(),
    };
    ensure!(config.gpu_id >= 0, "DEVICE must be a CUDA device id");
    ensure!((1..=256).contains(&config.batch_size), "MAX_BATCH must be 1..=256");
    Ok(Arguments { config, cuda_graph })
}

fn engine_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "engine") {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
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
    // 形状の範囲の両端を実行し、保存したエンジンで推論できることまで確かめる。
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
    let directory = tensorrt_engine_cache_dir(&config, format)?
        .ok_or_else(|| anyhow::anyhow!("engine cache directory is not set"))?;
    let engines = engine_files(&directory)?;
    ensure!(!engines.is_empty(), "no engine file exists in {}", directory.display());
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
        let parsed = parse(&arguments(
            "model.onnx 0 8 cache --timing-cache --context-memory-sharing --layer-norm-fp32",
        ))?;
        assert_eq!(
            parsed.config.tensorrt,
            TensorRtOptions {
                cache_per_configuration: false,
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

    #[test]
    fn only_engine_files_directly_in_the_directory_are_listed() -> Result<()> {
        let root = std::env::temp_dir()
            .join(format!("rshogi-dl-tensorrt-engine-example-{}", std::process::id()));
        std::fs::create_dir_all(root.join("nested"))?;
        for name in ["b.engine", "a.engine", "a.profile", "nested/c.engine"] {
            std::fs::write(root.join(name), b"")?;
        }
        let found = engine_files(&root);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(found?, [root.join("a.engine"), root.join("b.engine")]);
        Ok(())
    }
}
