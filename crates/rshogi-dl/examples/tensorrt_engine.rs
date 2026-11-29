mod support;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use rshogi_core::position::Position;
use rshogi_dl::onnx::{
    ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions, tensorrt_engine_cache_dir,
    tensorrt_model_cache_root,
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
    ensure!(!found.is_empty(), "no engine file exists in {}", directory.display());
    Ok(found)
}

fn prepare_cache(config: &mut OnnxConfig) -> Result<()> {
    if !config.tensorrt.cache_per_configuration {
        let root = config
            .tensorrt_cache
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("engine cache directory is not set"))?;
        let directory = tensorrt_model_cache_root(root, &config.model_path)?;
        std::fs::create_dir_all(&directory)?;
        eprintln!("TensorRTCacheDir: {}", directory.display());
        config.tensorrt_cache = Some(directory);
    }
    Ok(())
}

fn run_command() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Arguments {
        mut config,
        cuda_graph,
    } = parse(&args)?;
    prepare_cache(&mut config)?;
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
    fn arguments_use_default_tensorrt_options_and_reject_invalid_values() -> Result<()> {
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
    fn only_existing_engines_for_the_requested_model_are_reported() -> Result<()> {
        let root = std::env::temp_dir()
            .join(format!("rshogi-dl-tensorrt-engine-example-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let model = root.join("model.onnx");
        std::fs::write(&model, b"A")?;
        let cache_directory = || -> Result<PathBuf> {
            let mut config = parse(&arguments("model.onnx 0 16 cache"))?.config;
            config.model_path = model.clone();
            config.tensorrt_cache = Some(root.clone());
            prepare_cache(&mut config)?;
            Ok(tensorrt_engine_cache_dir(&config, rshogi_dl::InputFormat::StmTokensV1)?.unwrap())
        };
        let other = cache_directory()?;
        std::fs::write(other.join("other.engine"), b"")?;
        std::fs::write(root.join("unrelated.engine"), b"")?;
        std::fs::write(&model, b"B")?;
        let target = cache_directory()?;
        std::fs::create_dir_all(target.join("nested"))?;
        for name in ["a.profile", "nested/c.engine"] {
            std::fs::write(target.join(name), b"")?;
        }
        assert!(engine_files(&target).is_err());
        for name in ["b.engine", "a.engine"] {
            std::fs::write(target.join(name), b"")?;
        }
        let found = engine_files(&cache_directory()?);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(found?, [target.join("a.engine"), target.join("b.engine")]);
        Ok(())
    }
}
