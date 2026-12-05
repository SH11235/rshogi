//! expand_psv_from_policy - ポリシーネットワークで PSV を展開
//!
//! PSV ファイルの各局面に対して dlshogi 系 ONNX モデルのポリシー推論を行い、
//! 合法手の選択確率が閾値を超える手について次局面を生成し、新しい PSV ファイルに書き出す。
//!
//! AobaZero (`--onnx-model`) と dlshogi / stm-tokens-v1 (`--dlshogi-onnx-model`) に対応。
//!
//! # 使用例
//!
//! ```bash
//! # AobaZero モデル
//! ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
//! cargo run --release -p tools --features aobazero-onnx --bin expand_psv_from_policy -- \
//!   --input data.psv --output expanded.psv \
//!   --onnx-model aoba_model.onnx
//!
//! # 標準 dlshogi モデル (DL水匠等)
//! ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
//! cargo run --release -p tools --bin expand_psv_from_policy -- \
//!   --input data.psv --output expanded.psv \
//!   --dlshogi-onnx-model dlshogi_model.onnx
//! ```

use anyhow::Result;
use clap::Parser;
#[cfg(any(test, feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(any(test, feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
use tools::packed_sfen::PackedSfenValue;

/// ポリシーネットワークで PSV を展開
///
/// 各局面の合法手についてポリシー確率を計算し、
/// 閾値を超える手の次局面を新しい PSV として書き出す。
/// AobaZero と標準 dlshogi の両モデルに対応。
#[derive(Parser)]
#[command(
    name = "expand_psv_from_policy",
    version,
    about = "ポリシーネットワークで PSV を展開\n\n\
             各局面の合法手のうちポリシー確率が閾値を超えるものについて、\n\
             着手後の局面を新規 PSV レコードとして書き出す。\n\
             AobaZero (--onnx-model) と標準 dlshogi (--dlshogi-onnx-model) に対応。"
)]
struct Cli {
    /// 入力 PSV ファイル
    #[arg(short, long)]
    input: PathBuf,

    /// 出力 PSV ファイル
    #[arg(short, long)]
    output: PathBuf,

    /// AobaZero ONNX モデルファイル（--dlshogi-onnx-model と排他）
    #[arg(long)]
    onnx_model: Option<PathBuf>,

    /// dlshogi または stm-tokens-v1 ONNX モデルファイル（--onnx-model と排他）
    #[arg(long)]
    dlshogi_onnx_model: Option<PathBuf>,

    /// 引き分け手数（--onnx-model 使用時の手数特徴量調整、0=調整なし）
    #[arg(long, default_value_t = 0)]
    draw_ply: i32,

    /// ONNX 推論バッチサイズ（1 以上）
    #[arg(long, default_value_t = 1024, value_parser = clap::value_parser!(u64).range(1..))]
    batch_size: u64,

    /// GPU デバイス ID（-1 で CPU）
    #[arg(long, default_value_t = 0)]
    gpu_id: i32,

    /// TensorRT を使用する
    #[arg(long)]
    tensorrt: bool,

    /// TensorRT エンジンキャッシュディレクトリ
    #[arg(long)]
    tensorrt_cache: Option<PathBuf>,

    /// 選択確率の閾値（%）。この値を超える手の次局面を出力する
    #[arg(long, default_value_t = 10.0)]
    threshold: f32,
}

#[cfg(any(test, feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn readonly_resources<'a>(
    cli: &'a Cli,
    selected_model: &'a Path,
    ort_library: Option<&'a Path>,
) -> Vec<&'a Path> {
    let mut resources = vec![cli.input.as_path(), selected_model];
    resources.extend(ort_library);
    resources
}

#[cfg(any(test, feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn expanded_child(parent: &PackedSfenValue, sfen: [u8; 32]) -> PackedSfenValue {
    PackedSfenValue {
        sfen,
        score: 0,
        move16: 0,
        game_ply: parent.game_ply.saturating_add(1),
        game_result: 0,
        padding: parent.padding_after_move16_rewrite(),
    }
}

#[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn token_input_contract(
    session: &ort::session::Session,
    use_aoba: bool,
    use_tensorrt: bool,
    max_batch: usize,
) -> Result<bool> {
    use ort::value::{TensorElementType, ValueType};
    let metadata = session.metadata().map_err(|error| anyhow::anyhow!("{error}"))?;
    let keys = metadata.custom_keys().map_err(|error| anyhow::anyhow!("{error}"))?;
    let custom = |key: &str| -> Result<Option<String>> {
        if keys.iter().any(|name| name == key) {
            metadata
                .custom(key)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("cannot read metadata {key}"))
        } else {
            Ok(None)
        }
    };
    match custom("rshogi.input_format")?.as_deref() {
        None => return Ok(false),
        Some("stm-tokens-v1") => {}
        Some(other) => anyhow::bail!("unsupported ONNX input format: {other}"),
    }
    anyhow::ensure!(!use_aoba, "stm-tokens-v1 requires --dlshogi-onnx-model");
    anyhow::ensure!(
        !use_tensorrt,
        "stm-tokens-v1 with TensorRT is not supported; use CUDA or CPU EP"
    );
    for (key, expected) in [
        ("rshogi.policy_format", "direction-destination-2187-v1"),
        ("rshogi.value_format", "stm-expected-score-sigmoid-v1"),
    ] {
        anyhow::ensure!(
            custom(key)?.as_deref() == Some(expected),
            "missing or conflicting metadata {key}"
        );
    }
    for (outlets, expected, dtype) in [
        (
            session.inputs(),
            vec![("tokens", rshogi_dl::tokens::TOKEN_COUNT)],
            TensorElementType::Int64,
        ),
        (
            session.outputs(),
            vec![("output_policy", 2187), ("output_value", 1)],
            TensorElementType::Float32,
        ),
    ] {
        anyhow::ensure!(
            outlets.len() == expected.len(),
            "unexpected token model input/output count"
        );
        for (name, width) in expected {
            let outlet = outlets
                .iter()
                .find(|outlet| outlet.name() == name)
                .ok_or_else(|| anyhow::anyhow!("missing tensor {name}"))?;
            let ValueType::Tensor { ty, shape, .. } = outlet.dtype() else {
                anyhow::bail!("{name} must be a tensor");
            };
            anyhow::ensure!(
                *ty == dtype && shape.len() == 2 && shape[1] == width as i64,
                "incorrect token model dtype/shape: {name}"
            );
            anyhow::ensure!(
                shape[0] == -1 || (shape[0] == 1 && max_batch == 1),
                "{name} must support dynamic batches or batch1"
            );
        }
    }
    Ok(true)
}

#[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn validate_token_values(shape: &[i64], values: &[f32], rows: usize) -> Result<()> {
    anyhow::ensure!(
        shape == [rows as i64, 1] && values.len() == rows,
        "token output_value must have shape [{rows}, 1]"
    );
    anyhow::ensure!(
        values.iter().all(|value| value.is_finite() && (0.0..=1.0).contains(value)),
        "token output_value must contain finite probabilities in [0, 1]"
    );
    Ok(())
}

#[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn validate_token_policy(shape: &[i64], values: &[f32], rows: usize) -> Result<()> {
    anyhow::ensure!(
        shape == [rows as i64, 2187] && values.len() == rows * 2187,
        "token output_policy must have shape [{rows}, 2187]"
    );
    anyhow::ensure!(
        values.iter().all(|value| value.is_finite()),
        "token output_policy must contain finite logits"
    );
    Ok(())
}

#[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
fn run(cli: &Cli) -> Result<()> {
    use anyhow::Context;
    use indicatif::{ProgressBar, ProgressStyle};
    use ort::ep::ExecutionProvider;
    use ort::memory::{AllocationDevice, AllocatorType, MemoryInfo, MemoryType};
    use ort::value::TensorRef;
    use rayon::prelude::*;
    use std::fs::{self, File};
    use std::io::{BufWriter, Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use rshogi_core::movegen::{MoveList, generate_legal};
    use rshogi_core::position::Position;
    use tools::dlshogi_features::{MAX_MOVE_LABEL_NUM, make_move_label};
    use tools::output_path::{create_safe_output_file, ensure_safe_output_paths};
    use tools::packed_sfen::{pack_position, unpack_sfen};

    fn ort_err(e: ort::Error) -> anyhow::Error {
        anyhow::anyhow!("{e}")
    }

    fn softmax_normalize(logits: &[f32], out: &mut [f32]) {
        debug_assert_eq!(logits.len(), out.len());
        let max = logits.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        let mut sum = 0.0f32;
        for (o, &l) in out.iter_mut().zip(logits.iter()) {
            *o = (l - max).exp();
            sum += *o;
        }
        let inv = 1.0 / sum;
        for o in out.iter_mut() {
            *o *= inv;
        }
    }

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    // モデル選択の検証
    let use_aoba = cli.onnx_model.is_some();
    let use_dlshogi = cli.dlshogi_onnx_model.is_some();

    if use_aoba && use_dlshogi {
        anyhow::bail!("--onnx-model and --dlshogi-onnx-model are mutually exclusive");
    }
    if !use_aoba && !use_dlshogi {
        anyhow::bail!(
            "Either --onnx-model (AobaZero) or --dlshogi-onnx-model (standard dlshogi) is required"
        );
    }

    #[cfg(not(feature = "aobazero-onnx"))]
    if use_aoba {
        anyhow::bail!(
            "--onnx-model requires the 'aobazero-onnx' feature.\n\
             Rebuild with: cargo build --release -p tools --features aobazero-onnx \
             --bin expand_psv_from_policy"
        );
    }
    #[cfg(not(feature = "dlshogi-onnx"))]
    if use_dlshogi {
        anyhow::bail!(
            "--dlshogi-onnx-model requires the 'dlshogi-onnx' feature (on by default; this build disabled it).\n\
             Rebuild with default features: cargo build --release -p tools --bin expand_psv_from_policy"
        );
    }

    let onnx_path = if use_aoba {
        cli.onnx_model.as_ref().unwrap()
    } else {
        cli.dlshogi_onnx_model.as_ref().unwrap()
    };

    // 特徴量サイズの決定
    let (f1_size, f2_size, input1_ch, input2_ch, model_name) = if use_aoba {
        #[cfg(feature = "aobazero-onnx")]
        {
            use tools::aobazero_features as af;
            (
                af::FEATURES1_SIZE,
                af::FEATURES2_SIZE,
                af::INPUT1_CHANNELS,
                af::INPUT2_CHANNELS,
                "AobaZero",
            )
        }
        #[cfg(not(feature = "aobazero-onnx"))]
        unreachable!()
    } else {
        #[cfg(feature = "dlshogi-onnx")]
        {
            use tools::dlshogi_features as df;
            (
                df::FEATURES1_SIZE,
                df::FEATURES2_SIZE,
                df::INPUT1_CHANNELS,
                df::INPUT2_CHANNELS,
                "dlshogi",
            )
        }
        #[cfg(not(feature = "dlshogi-onnx"))]
        unreachable!()
    };

    ensure_safe_output_paths(&[&cli.output], &readonly_resources(cli, onnx_path, None))?;

    // ORT_DYLIB_PATH 検証
    let ort_library = match std::env::var("ORT_DYLIB_PATH") {
        Ok(path) if !path.is_empty() => {
            if !std::path::Path::new(&path).is_file() {
                anyhow::bail!(
                    "ORT_DYLIB_PATH is set to '{path}' but file does not exist.\n\
                     Download from: https://github.com/microsoft/onnxruntime/releases"
                );
            }
            eprintln!("ORT_DYLIB_PATH: {path}");
            PathBuf::from(path)
        }
        _ => {
            anyhow::bail!(
                "ORT_DYLIB_PATH environment variable is not set.\n\
                 Download from: https://github.com/microsoft/onnxruntime/releases\n\
                 Example:\n  ORT_DYLIB_PATH=/path/to/libonnxruntime.so cargo run ..."
            );
        }
    };
    let resources = readonly_resources(cli, onnx_path, Some(&ort_library));
    ensure_safe_output_paths(&[&cli.output], &resources)?;

    // ONNX セッション初期化
    eprintln!("Loading {model_name} ONNX model: {}", onnx_path.display());

    let mut builder = tools::onnx_env::session_builder()?
        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::All)
        .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?
        .with_intra_threads(1)
        .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?;

    let mut session = if cli.gpu_id >= 0 {
        if cli.tensorrt {
            eprintln!("Using TensorRT (FP16) on GPU {}", cli.gpu_id);

            let trt_ep = ort::execution_providers::TensorRTExecutionProvider::default()
                .with_device_id(cli.gpu_id)
                .with_fp16(true)
                .with_engine_cache(cli.tensorrt_cache.is_some());
            let trt_ep = if let Some(cache_path) = &cli.tensorrt_cache {
                let cache_str = cache_path.to_str().ok_or_else(|| {
                    anyhow::anyhow!("TensorRT cache path contains non-UTF-8 characters")
                })?;
                eprintln!("TensorRT engine cache: {}", cache_path.display());
                trt_ep.with_engine_cache_path(cache_str)
            } else {
                trt_ep
            };

            match trt_ep.is_available() {
                Ok(true) => eprintln!("TensorRT execution provider: available"),
                Ok(false) => {
                    anyhow::bail!(
                        "TensorRTExecutionProvider is NOT available.\n\
                         Ensure TensorRT (libnvinfer.so.10) is in LD_LIBRARY_PATH.\n\
                         To use CUDA EP instead, omit --tensorrt."
                    );
                }
                Err(e) => eprintln!("WARNING: TensorRT EP check: {e}"),
            }

            let cuda_ep = ort::execution_providers::CUDAExecutionProvider::default()
                .with_device_id(cli.gpu_id)
                .build()
                .error_on_failure();
            let trt_ep = trt_ep.build().error_on_failure();

            builder
                .with_execution_providers([trt_ep, cuda_ep])
                .map_err(|e| anyhow::anyhow!("TensorRT/CUDA EP failed: {e}"))?
                .commit_from_file(onnx_path)
                .map_err(ort_err)?
        } else {
            eprintln!("Using CUDA GPU {}", cli.gpu_id);
            let cuda_ep = ort::execution_providers::CUDAExecutionProvider::default()
                .with_device_id(cli.gpu_id);
            match cuda_ep.is_available() {
                Ok(true) => eprintln!("CUDA execution provider: available"),
                Ok(false) => {
                    anyhow::bail!(
                        "CUDAExecutionProvider not available.\n\
                         Check ORT_DYLIB_PATH points to a GPU-enabled onnxruntime."
                    );
                }
                Err(e) => eprintln!("WARNING: CUDA EP check: {e}"),
            }
            let ep = cuda_ep.build().error_on_failure();
            builder
                .with_execution_providers([ep])
                .map_err(|e| anyhow::anyhow!("CUDA EP failed: {e}"))?
                .commit_from_file(onnx_path)
                .map_err(ort_err)?
        }
    } else {
        eprintln!("Using CPU");
        builder.commit_from_file(onnx_path).map_err(ort_err)?
    };

    let batch_size = usize::try_from(cli.batch_size).context("batch size exceeds this platform")?;
    let token_inputs = token_input_contract(&session, use_aoba, cli.tensorrt, batch_size)?;
    let threshold = cli.threshold / 100.0; // % → 割合

    eprintln!("Model loaded. Batch size: {batch_size}, threshold: {:.1}%", cli.threshold);

    // 入力ファイルサイズからレコード数を計算
    let input_size = fs::metadata(&cli.input)
        .with_context(|| format!("Cannot stat {}", cli.input.display()))?
        .len();
    if input_size % PackedSfenValue::SIZE as u64 != 0 {
        anyhow::bail!(
            "Input file size ({input_size} bytes) is not a multiple of {} (PSV record size). \
             The file may be corrupted.",
            PackedSfenValue::SIZE
        );
    }
    let total_records = input_size / PackedSfenValue::SIZE as u64;
    eprintln!("Input: {} ({total_records} records)", cli.input.display());

    // 進捗バー
    let progress = ProgressBar::new(total_records);
    progress.set_style(
        ProgressStyle::default_bar()
            .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} ({per_sec}) {msg}")
            .expect("valid template"),
    );

    // Ctrl+C ハンドラ
    if let Err(e) = ctrlc::set_handler(move || {
        INTERRUPTED.store(true, Ordering::SeqCst);
        eprintln!("\nInterrupted. Finishing current batch...");
    }) {
        eprintln!("WARNING: Failed to set Ctrl+C handler: {e}");
    }

    let in_file = File::open(&cli.input)
        .with_context(|| format!("Failed to open {}", cli.input.display()))?;
    let mut reader = std::io::BufReader::new(in_file);

    let out_file = create_safe_output_file(&cli.output, &resources)
        .with_context(|| format!("Failed to create {}", cli.output.display()))?;
    let mut writer = BufWriter::new(out_file);

    let mut buffer = [0u8; PackedSfenValue::SIZE];

    let output_mem =
        MemoryInfo::new(AllocationDevice::CPU, 0, AllocatorType::Device, MemoryType::CPUOutput)
            .map_err(ort_err)?;

    let mut total_expanded: u64 = 0;
    let mut total_processed: u64 = 0;
    let mut error_count: u64 = 0;

    // 合法手 softmax 用バッファ（再利用）
    let mut logits_buf = Vec::with_capacity(600);
    let mut probs_buf = Vec::with_capacity(600);

    type FeatureBuilder = Box<dyn Fn(&Position, &mut [f32], &mut [f32], &PackedSfenValue) + Sync>;
    enum Inputs {
        Basic {
            f1: Vec<f32>,
            f2: Vec<f32>,
            build: FeatureBuilder,
        },
        Tokens(Vec<i64>),
    }
    let mut inputs = if token_inputs {
        Inputs::Tokens(vec![
            0;
            batch_size
                .checked_mul(rshogi_dl::tokens::TOKEN_COUNT)
                .context("token batch size overflow")?
        ])
    } else {
        // 特徴量構築クロージャ（モデル別）
        let build_features: FeatureBuilder = if use_aoba {
            #[cfg(feature = "aobazero-onnx")]
            {
                let draw_ply = cli.draw_ply;
                Box::new(move |pos, f1, f2, psv| {
                    tools::aobazero_features::make_input_features(
                        pos,
                        f1,
                        f2,
                        psv.game_ply as i32,
                        draw_ply,
                    );
                })
            }
            #[cfg(not(feature = "aobazero-onnx"))]
            unreachable!()
        } else {
            #[cfg(feature = "dlshogi-onnx")]
            {
                Box::new(|pos, f1, f2, _psv| {
                    tools::dlshogi_features::make_input_features(pos, f1, f2);
                })
            }
            #[cfg(not(feature = "dlshogi-onnx"))]
            unreachable!()
        };

        Inputs::Basic {
            f1: vec![0.0f32; batch_size * f1_size],
            f2: vec![0.0f32; batch_size * f2_size],
            build: build_features,
        }
    };

    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            break;
        }

        // バッチ分読み込み
        let mut batch_records: Vec<(PackedSfenValue, String)> = Vec::with_capacity(batch_size);
        while batch_records.len() < batch_size {
            if INTERRUPTED.load(Ordering::SeqCst) {
                break;
            }
            match reader.read_exact(&mut buffer) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    if token_inputs
                        && total_processed + (batch_records.len() as u64) < total_records
                    {
                        return Err(e)
                            .context("token PSV input ended before the declared record count");
                    }
                    break;
                }
                Err(e) => return Err(e.into()),
            }
            let psv = match PackedSfenValue::from_bytes(&buffer) {
                Some(p) => p,
                None => {
                    anyhow::ensure!(!token_inputs, "invalid PSV record for token model");
                    error_count += 1;
                    continue;
                }
            };
            let sfen = match unpack_sfen(&psv.sfen) {
                Ok(s) => s,
                Err(error) => {
                    anyhow::ensure!(!token_inputs, "invalid packed SFEN for token model: {error}");
                    error_count += 1;
                    continue;
                }
            };
            batch_records.push((psv, sfen));
        }

        let actual_batch = batch_records.len();
        if actual_batch == 0 {
            break;
        }

        let mut binding = match &mut inputs {
            Inputs::Basic { f1, f2, build } => {
                // 特徴量構築（rayon 並列）
                f1[..actual_batch * f1_size].fill(0.0);
                f2[..actual_batch * f2_size].fill(0.0);

                let batch_errors = AtomicU64::new(0);
                let f1_slices: Vec<&mut [f32]> =
                    f1[..actual_batch * f1_size].chunks_mut(f1_size).collect();
                let f2_slices: Vec<&mut [f32]> =
                    f2[..actual_batch * f2_size].chunks_mut(f2_size).collect();

                f1_slices.into_par_iter().zip(f2_slices).zip(batch_records.par_iter()).for_each(
                    |((f1, f2), (psv, sfen))| {
                        let mut pos = Position::new();
                        if pos.set_sfen(sfen).is_err() {
                            batch_errors.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        build(&pos, f1, f2, psv);
                    },
                );

                error_count += batch_errors.load(Ordering::Relaxed);

                // ONNX 推論
                let shape1: [usize; 4] = [actual_batch, input1_ch, 9, 9];
                let input1 =
                    TensorRef::<f32>::from_array_view((shape1, &f1[..actual_batch * f1_size]))
                        .map_err(ort_err)?;

                let shape2: [usize; 4] = [actual_batch, input2_ch, 9, 9];
                let input2 =
                    TensorRef::<f32>::from_array_view((shape2, &f2[..actual_batch * f2_size]))
                        .map_err(ort_err)?;

                let mut binding = session.create_binding().map_err(ort_err)?;
                binding.bind_input("input1", &input1).map_err(ort_err)?;
                binding.bind_input("input2", &input2).map_err(ort_err)?;

                binding
            }
            Inputs::Tokens(tokens) => {
                let active = &mut tokens[..actual_batch * rshogi_dl::tokens::TOKEN_COUNT];
                active
                    .par_chunks_mut(rshogi_dl::tokens::TOKEN_COUNT)
                    .zip(batch_records.par_iter())
                    .enumerate()
                    .try_for_each(|(row, (tokens, (_, sfen)))| -> Result<()> {
                        let mut position = Position::new();
                        position.set_sfen(sfen).with_context(|| {
                            format!("invalid token position at batch row {row}")
                        })?;
                        let encoded = rshogi_dl::tokens::encode(&position)?;
                        for (destination, token) in tokens.iter_mut().zip(encoded) {
                            *destination = i64::from(token);
                        }
                        Ok(())
                    })?;
                let tokens = TensorRef::<i64>::from_array_view((
                    [actual_batch, rshogi_dl::tokens::TOKEN_COUNT],
                    &*active,
                ))
                .map_err(ort_err)?;
                let mut binding = session.create_binding().map_err(ort_err)?;
                binding.bind_input("tokens", &tokens).map_err(ort_err)?;
                binding
            }
        };
        binding.bind_output_to_device("output_policy", &output_mem).map_err(ort_err)?;
        binding.bind_output_to_device("output_value", &output_mem).map_err(ort_err)?;

        let outputs = session.run_binding(&binding).map_err(ort_err)?;

        // ポリシー出力を取得: shape [batch, MAX_MOVE_LABEL_NUM]
        let (policy_shape, policy_data) =
            outputs["output_policy"].try_extract_tensor::<f32>().map_err(ort_err)?;
        if token_inputs {
            let (value_shape, values) =
                outputs["output_value"].try_extract_tensor::<f32>().map_err(ort_err)?;
            validate_token_values(&value_shape[..], values, actual_batch)?;
            validate_token_policy(&policy_shape[..], policy_data, actual_batch)?;
        }
        let expected_len = actual_batch * MAX_MOVE_LABEL_NUM;
        if policy_data.len() != expected_len {
            anyhow::bail!(
                "Policy output shape mismatch: expected [{actual_batch}, {MAX_MOVE_LABEL_NUM}] \
                 ({expected_len} elements), got shape {:?} ({} elements). \
                 Is the ONNX model a compatible policy network?",
                policy_shape,
                policy_data.len()
            );
        }

        // 各局面について合法手の確率を計算し、閾値超えの次局面を生成
        for (i, (psv, sfen)) in batch_records.iter().enumerate() {
            let mut pos = Position::new();
            if let Err(error) = pos.set_sfen(sfen) {
                anyhow::ensure!(!token_inputs, "invalid token expansion position: {error}");
                continue;
            }
            let color = pos.side_to_move();

            let mut list = MoveList::new();
            generate_legal(&pos, &mut list);

            if list.is_empty() {
                continue;
            }

            let policy_row = &policy_data[i * MAX_MOVE_LABEL_NUM..(i + 1) * MAX_MOVE_LABEL_NUM];

            // 合法手のロジットを収集
            logits_buf.clear();
            for mv in list.iter() {
                let label = make_move_label(*mv, color);
                logits_buf.push(policy_row[label]);
            }

            // softmax
            probs_buf.resize(logits_buf.len(), 0.0);
            softmax_normalize(&logits_buf, &mut probs_buf);

            // 閾値を超える手の次局面を書き出す
            for (j, mv) in list.iter().enumerate() {
                if probs_buf[j] > threshold {
                    let gives_check = pos.gives_check(*mv);
                    pos.do_move(*mv, gives_check);

                    let new_psv = expanded_child(psv, pack_position(&pos));
                    writer.write_all(&new_psv.to_bytes())?;
                    total_expanded += 1;

                    pos.undo_move(*mv);
                }
            }
        }

        total_processed += actual_batch as u64;
        progress.inc(actual_batch as u64);
    }

    writer.flush()?;
    progress.finish_with_message("Done");

    eprintln!("Processed: {total_processed} positions");
    eprintln!("Expanded: {total_expanded} new positions");
    if error_count > 0 {
        eprintln!("Errors: {error_count}");
    }
    eprintln!("Output: {}", cli.output.display());

    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    #[cfg(not(any(feature = "aobazero-onnx", feature = "dlshogi-onnx")))]
    {
        let _ = cli;
        anyhow::bail!(
            "This binary requires the 'dlshogi-onnx' (on by default) or 'aobazero-onnx' feature; this build has neither (e.g. --no-default-features).\n\
             Rebuild with default features: cargo build --release -p tools --bin expand_psv_from_policy\n\
             (add --features aobazero-onnx for AobaZero models)"
        );
    }

    #[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
    run(&cli)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::io::Write;
    use tempfile::{TempDir, tempdir};
    use tools::output_path::create_safe_output_file;

    #[test]
    fn expanded_child_preserves_only_tree_sample_padding() {
        let mut parent = PackedSfenValue {
            sfen: [0; 32],
            score: 123,
            move16: 42,
            game_ply: 1,
            game_result: 1,
            padding: 0,
        };
        for (padding, expected) in [(0, 0), (1, 0), (2, 2), (3, 2), (0x83, 2)] {
            parent.padding = padding;
            let child = expanded_child(&parent, [1; 32]);
            assert_eq!(child.padding, expected);
            assert_eq!(child.move16, 0);
        }
    }

    fn fixture() -> Result<(TempDir, Cli, PathBuf)> {
        let dir = tempdir()?;
        let cli = Cli::parse_from([
            OsString::from("expand_psv_from_policy"),
            OsString::from("--input"),
            dir.path().join("input.psv").into_os_string(),
            OsString::from("--output"),
            dir.path().join("expanded.psv").into_os_string(),
            OsString::from("--dlshogi-onnx-model"),
            dir.path().join("model.onnx").into_os_string(),
        ]);
        let library = dir.path().join("runtime.bin");
        fs::write(&cli.input, [1u8; 40])?;
        fs::write(cli.dlshogi_onnx_model.as_ref().unwrap(), b"model fixture")?;
        fs::write(&library, b"runtime fixture")?;
        Ok((dir, cli, library))
    }

    #[cfg(feature = "dlshogi-onnx")]
    fn constant_token_model(value: f32, policy: f32) -> Vec<u8> {
        fn varint(mut value: u64) -> Vec<u8> {
            let mut bytes = Vec::new();
            while value >= 128 {
                bytes.push(value as u8 | 128);
                value >>= 7;
            }
            bytes.push(value as u8);
            bytes
        }
        fn number(field: u64, value: u64) -> Vec<u8> {
            [varint(field << 3), varint(value)].concat()
        }
        fn bytes(field: u64, value: &[u8]) -> Vec<u8> {
            [
                varint((field << 3) | 2),
                varint(value.len() as u64),
                value.to_vec(),
            ]
            .concat()
        }
        fn value_info(name: &str, dtype: u64, width: u64) -> Vec<u8> {
            let shape = [bytes(1, &number(1, 1)), bytes(1, &number(1, width))].concat();
            let tensor = [number(1, dtype), bytes(2, &shape)].concat();
            [bytes(1, name.as_bytes()), bytes(2, &bytes(1, &tensor))].concat()
        }
        fn tensor(name: &str, width: usize, value: f32) -> Vec<u8> {
            let raw: Vec<u8> = std::iter::repeat_n(value.to_le_bytes(), width).flatten().collect();
            [
                number(1, 1),
                number(1, width as u64),
                number(2, 1),
                bytes(8, name.as_bytes()),
                bytes(9, &raw),
            ]
            .concat()
        }
        let graph = [
            bytes(2, b"constant-token-output"),
            bytes(5, &tensor("output_value", 1, value)),
            bytes(5, &tensor("output_policy", 2187, policy)),
            bytes(11, &value_info("tokens", 7, 96)),
            bytes(12, &value_info("output_value", 1, 1)),
            bytes(12, &value_info("output_policy", 1, 2187)),
        ]
        .concat();
        let mut model = [number(1, 8), bytes(7, &graph), bytes(8, &number(2, 18))].concat();
        for (key, value) in [
            ("rshogi.input_format", "stm-tokens-v1"),
            ("rshogi.policy_format", "direction-destination-2187-v1"),
            ("rshogi.value_format", "stm-expected-score-sigmoid-v1"),
        ] {
            model.extend(bytes(
                14,
                &[bytes(1, key.as_bytes()), bytes(2, value.as_bytes())].concat(),
            ));
        }
        model
    }

    #[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
    #[test]
    fn token_output_contract_rejects_wrong_shape_and_nonfinite_data() {
        assert!(validate_token_values(&[1, 1], &[0.5], 1).is_ok());
        for value in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
            assert!(validate_token_values(&[1, 1], &[value], 1).is_err());
        }
        assert!(validate_token_values(&[1], &[0.5], 1).is_err());
        assert!(validate_token_values(&[2, 1], &[0.5], 2).is_err());
        let mut policy = vec![0.0; 2187];
        assert!(validate_token_policy(&[1, 2187], &policy, 1).is_ok());
        assert!(validate_token_policy(&[2187, 1], &policy, 1).is_err());
        policy[0] = f32::NAN;
        assert!(validate_token_policy(&[1, 2187], &policy, 1).is_err());
    }

    #[cfg(feature = "dlshogi-onnx")]
    #[test]
    #[ignore = "requires ORT_DYLIB_PATH pointing to a CPU-capable ONNX Runtime"]
    fn token_cpu_runtime_validates_before_expansion_and_preserves_psv_fields() -> Result<()> {
        use rshogi_core::movegen::{MoveList, generate_legal};
        use rshogi_core::position::Position;
        use tools::packed_sfen::{PackedSfenValue, pack_position};
        for (value, policy, invalid_input, succeeds) in [
            (0.75, 0.0, false, true),
            (f32::NAN, 0.0, false, false),
            (f32::INFINITY, 0.0, false, false),
            (-0.1, 0.0, false, false),
            (1.1, 0.0, false, false),
            (0.75, f32::NAN, false, false),
            (0.75, 0.0, true, false),
        ] {
            let (directory, mut cli, _) = fixture()?;
            fs::write(
                cli.dlshogi_onnx_model.as_ref().unwrap(),
                constant_token_model(value, policy),
            )?;
            let mut position = Position::new();
            position.set_hirate();
            let record = PackedSfenValue {
                sfen: pack_position(&position),
                score: 73,
                move16: 31,
                game_ply: 7,
                game_result: 1,
                padding: 0,
            };
            let input = if invalid_input {
                vec![255; PackedSfenValue::SIZE]
            } else {
                record.to_bytes().to_vec()
            };
            fs::write(&cli.input, &input)?;
            cli.gpu_id = -1;
            cli.batch_size = 1;
            cli.threshold = 0.0;
            let result = run(&cli);
            assert_eq!(result.is_ok(), succeeds, "{result:?}");
            assert_eq!(fs::read(&cli.input)?, input);
            let output = fs::read(&cli.output)?;
            if succeeds {
                let mut legal = MoveList::new();
                generate_legal(&position, &mut legal);
                assert_eq!(output.len(), legal.len() * PackedSfenValue::SIZE);
                for bytes in output.as_chunks::<{ PackedSfenValue::SIZE }>().0 {
                    let child = PackedSfenValue::from_bytes(bytes).unwrap();
                    assert_eq!(
                        (child.score, child.move16, child.game_result, child.padding),
                        (0, 0, 0, 0)
                    );
                    assert_eq!(child.game_ply, 8);
                }
            } else {
                assert!(
                    output.is_empty(),
                    "invalid token model/input wrote child positions in {}",
                    directory.path().display()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn output_creation_rejects_resources_and_their_hardlinks() -> Result<()> {
        let (dir, cli, library) = fixture()?;
        let model = cli.dlshogi_onnx_model.as_deref().unwrap();
        let resources = readonly_resources(&cli, model, Some(&library));
        for protected in [cli.input.as_path(), model, library.as_path()] {
            let before = fs::read(protected)?;
            assert!(create_safe_output_file(protected, &resources).is_err());
            assert_eq!(fs::read(protected)?, before);

            let alias = dir.path().join("alias.psv");
            fs::hard_link(protected, &alias)?;
            assert!(create_safe_output_file(&alias, &resources).is_err());
            assert_eq!(fs::read(protected)?, before);
            assert_eq!(fs::read(&alias)?, before);
            fs::remove_file(alias)?;
        }
        Ok(())
    }

    #[test]
    fn output_creation_writes_new_files_and_truncates_distinct_existing_files() -> Result<()> {
        let (_dir, cli, library) = fixture()?;
        let model = cli.dlshogi_onnx_model.as_deref().unwrap();
        let resources = readonly_resources(&cli, model, Some(&library));
        for bytes in [b"first longer output".as_slice(), b"new".as_slice()] {
            let mut output = create_safe_output_file(&cli.output, &resources)?;
            output.write_all(bytes)?;
            output.flush()?;
            drop(output);
            assert_eq!(fs::read(&cli.output)?, bytes);
            assert_eq!(fs::read(&cli.input)?, [1u8; 40]);
            assert_eq!(fs::read(model)?, b"model fixture");
            assert_eq!(fs::read(&library)?, b"runtime fixture");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn output_creation_rejects_unrelated_and_dangling_symlinks() -> Result<()> {
        let (dir, cli, library) = fixture()?;
        let model = cli.dlshogi_onnx_model.as_deref().unwrap();
        let resources = readonly_resources(&cli, model, Some(&library));
        let existing = dir.path().join("unrelated.bin");
        let missing = dir.path().join("missing.bin");
        fs::write(&existing, b"unrelated fixture")?;
        for target in [&existing, &missing] {
            std::os::unix::fs::symlink(target, &cli.output)?;
            assert!(create_safe_output_file(&cli.output, &resources).is_err());
            assert_eq!(fs::read(&existing)?, b"unrelated fixture");
            assert!(!missing.exists());
            assert!(fs::symlink_metadata(&cli.output)?.file_type().is_symlink());
            fs::remove_file(&cli.output)?;
        }
        Ok(())
    }
}
