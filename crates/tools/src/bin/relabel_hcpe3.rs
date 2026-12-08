use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use rshogi_dl::onnx::{ModelEvaluator, OnnxConfig};
use tools::hcpe3::relabel::{Mix, relabel};

#[derive(Parser)]
#[command(about = "HCPE3 の訪問分布と手別評価値に ONNX モデルの教師を混ぜる")]
struct Args {
    /// 入力 HCPE3。
    input: PathBuf,
    /// 書き出す新規 HCPE3。
    output: PathBuf,
    /// 基本 plane または stm-tokens-v1 の ONNX モデル。混合率が正なら必須。
    #[arg(long)]
    model: Option<PathBuf>,
    /// CUDA デバイス番号。負値は CPU。
    #[arg(long, default_value_t = -1, allow_hyphen_values = true)]
    gpu_id: i32,
    /// 1 回の推論に渡す最大局面数。
    #[arg(long, default_value_t = 32)]
    batch_size: usize,
    #[command(flatten)]
    mix: Mix,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(!args.mix.needs_model() || args.model.is_some(), "混合には --model が必要です");
    let input =
        BufReader::new(File::open(&args.input).with_context(|| args.input.display().to_string())?);
    ensure!(!args.output.exists(), "出力先が既に存在します");
    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let mut output = BufWriter::new(tmp.as_file_mut());
    let mut model = None;
    relabel(input, &mut output, &args.mix, args.batch_size, |positions, values, policy| {
        if model.is_none() {
            model = Some(ModelEvaluator::new(&OnnxConfig {
                model_path: args.model.clone().context("混合には --model が必要です")?,
                gpu_id: args.gpu_id,
                use_tensorrt: false,
                tensorrt_cache: None,
                batch_size: args.batch_size,
                tensorrt_batch_profiles: Vec::new(),
                tensorrt: Default::default(),
                intra_threads: 1,
                gpu_provider: Default::default(),
            })?);
        }
        model
            .as_mut()
            .context("モデルがありません")?
            .evaluate_with_policy(positions, values, policy)
    })?;
    output.flush()?;
    drop(output);
    tmp.persist_noclobber(args.output)?;
    Ok(())
}
