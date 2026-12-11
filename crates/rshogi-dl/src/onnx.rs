//! ONNX policy/value 推論と入力形式の検証。

use std::{
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rayon::prelude::*;
use rshogi_core::position::Position;

use ort::memory::{AllocationDevice, Allocator, AllocatorType, MemoryInfo, MemoryType};
use ort::session::{IoBinding, Session};
use ort::value::{
    PrimitiveTensorElementType, Tensor, TensorElementType, TensorRef, TensorValueType,
};

use crate::features::{
    FEATURES1_SIZE, FEATURES2_SIZE, INPUT2_CHANNELS, MAX_MOVE_LABEL_NUM, make_input_features,
};
use crate::input::zeroed;
use crate::{EncodedBatch, EncodedInput, InputFormat};

mod basic_io;
use basic_io::{BasicInputType, BasicIo, BasicPlanes, PACKED1_BYTES, PACKED2_BYTES};

#[cfg(feature = "inference-diagnostics")]
use crate::diagnostics::{ForwardTimer, InferenceStage};

#[cfg(feature = "inference-diagnostics")]
macro_rules! inference_try {
    ($timer:ident, $operation:expr) => {
        match $operation {
            Ok(value) => value,
            Err(error) => {
                $timer.fail();
                return Err(error);
            }
        }
    };
}

#[cfg(not(feature = "inference-diagnostics"))]
macro_rules! inference_try {
    ($timer:ident, $operation:expr) => {
        $operation?
    };
}

#[cfg(feature = "inference-diagnostics")]
macro_rules! inference_ensure {
    ($timer:ident, $condition:expr, $($message:tt)*) => {
        if !($condition) {
            $timer.fail();
            anyhow::bail!($($message)*);
        }
    };
}

#[cfg(not(feature = "inference-diagnostics"))]
macro_rules! inference_ensure {
    ($timer:ident, $condition:expr, $($message:tt)*) => {
        anyhow::ensure!($condition, $($message)*);
    };
}

/// ONNX value evaluator の設定
pub struct OnnxConfig {
    /// ONNX モデルのパス。
    pub model_path: PathBuf,
    /// CUDA device id。負値で CPU 推論。
    pub gpu_id: i32,
    /// TensorRT EP (FP16) を使う。false なら CUDA EP (FP32)。
    pub use_tensorrt: bool,
    /// TensorRT エンジンキャッシュの保存先（`use_tensorrt` 時のみ有効）
    pub tensorrt_cache: Option<PathBuf>,
    /// 1 回の推論あたりの最大局面数
    pub batch_size: usize,
    /// 基本形式の TensorRT プロファイルの追加上限。昇順で、すべて `batch_size` 未満。
    pub tensorrt_batch_profiles: Vec<usize>,
    /// TensorRT EP の追加設定（`use_tensorrt` 時のみ有効）
    pub tensorrt: TensorRtOptions,
    /// ONNX Runtime が 1 つの演算の中で使うスレッド数。CPU で実行する演算に効く。
    pub intra_threads: usize,
    /// `gpu_id` が非負のときに使う実行プロバイダー。
    pub gpu_provider: GpuProvider,
}

/// カンマ区切りの TensorRT バッチ上限を解析する。空文字と `<empty>` は追加上限なし。
/// バッチ全体の上限との比較はモデル設定の検証時に行う。
pub fn parse_tensorrt_batch_profiles(value: &str) -> Result<Vec<usize>> {
    let value = value.trim();
    if value.is_empty() || value == "<empty>" {
        return Ok(Vec::new());
    }
    let bounds = value
        .split(',')
        .map(|bound| {
            bound.trim().parse::<usize>().map_err(|_| {
                anyhow::anyhow!("TensorRTBatchProfiles: invalid batch bound {bound:?}")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    validate_batch_profile_bounds(&bounds, None)?;
    Ok(bounds)
}

fn validate_batch_profile_bounds(bounds: &[usize], capacity: Option<usize>) -> Result<()> {
    anyhow::ensure!(
        bounds.first() != Some(&0) && bounds.windows(2).all(|pair| pair[0] < pair[1]),
        "TensorRTBatchProfiles must contain positive, strictly ascending batch bounds"
    );
    if let (Some(capacity), Some(&last)) = (capacity, bounds.last()) {
        anyhow::ensure!(
            last < capacity,
            "TensorRTBatchProfiles bound {last} must be smaller than batch size {capacity}"
        );
    }
    Ok(())
}

impl OnnxConfig {
    fn main_batch_range(&self) -> RangeInclusive<usize> {
        self.tensorrt_batch_profiles.last().map_or(1, |last| last.saturating_add(1))
            ..=self.batch_size
    }
}

/// GPU 推論の実行プロバイダー。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuProvider {
    /// NVIDIA の CUDA。`use_tensorrt` で TensorRT を前段に置く。
    #[default]
    Cuda,
    /// Windows の DirectML。`gpu_id` は DXGI のアダプター番号。TensorRT とは併用できない。
    DirectMl,
}

/// TensorRT EP の追加設定。既定値は追加設定なしの動作と同じ。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TensorRtOptions {
    /// エンジンキャッシュを、モデルの内容・GPU 名・batch 上限・入力形式・精度・ONNX Runtime の build ごとの
    /// 下位ディレクトリに分ける。false では有効な builder・コンテキスト設定だけで分ける。
    pub cache_per_configuration: bool,
    /// builder が計測した層ごとの実行時間を `tensorrt_cache` の直下に保存し、別のモデルや形状の
    /// エンジン作成で使い回す。`tensorrt_cache` の指定が必要。
    pub timing_cache: bool,
    /// 同じ session の実行コンテキストどうしで作業用の device メモリを共有する。
    pub context_memory_sharing: bool,
    /// FP16 のエンジンで、LayerNorm 内の Pow と Reduce を FP32 で実行する。
    /// エンジンキャッシュは、この設定を名前に含む下位ディレクトリに分かれる。
    pub layer_norm_fp32: bool,
}

/// 方策・価値モデルを ONNX Runtime で評価する。
pub struct OnnxEvaluator {
    sessions: BasicSessions,
    float_padding: [Vec<f32>; 2],
    batch_size: usize,
    f1_buf: Vec<f32>,
    f2_buf: Vec<f32>,
    single_values: Vec<f32>,
    single_policy: Vec<f32>,
    #[cfg(feature = "inference-diagnostics")]
    timings: crate::InferenceTimings,
}

struct BasicSessions {
    main: EvaluatorSession,
    min_batch: usize,
    profiles: Vec<(usize, EvaluatorSession)>,
    #[cfg(feature = "cuda-basic-single-row-session")]
    single_row: Option<Box<EvaluatorSession>>,
}

impl BasicSessions {
    fn for_rows(&mut self, rows: usize) -> &mut EvaluatorSession {
        #[cfg(feature = "cuda-basic-single-row-session")]
        if rows == 1
            && let Some(single_row) = &mut self.single_row
        {
            return single_row;
        }
        let index = self.profiles.partition_point(|(bound, _)| *bound < rows);
        self.profiles.get_mut(index).map_or(&mut self.main, |(_, session)| session)
    }
}

struct EvaluatorSession {
    basic_io: BasicIo,
    cache_dir: Option<PathBuf>,
    inner: Session,
    basic_graph: Option<Box<BasicGraph>>,
    #[cfg(feature = "cuda-pinned-output")]
    pinned_device: Option<i32>,
}

impl EvaluatorSession {
    fn output_memory(&self) -> Result<MemoryInfo> {
        output_memory(
            #[cfg(feature = "cuda-pinned-output")]
            self.pinned_device,
        )
    }
}

fn output_memory(#[cfg(feature = "cuda-pinned-output")] pinned: Option<i32>) -> Result<MemoryInfo> {
    #[cfg(feature = "cuda-pinned-output")]
    if let Some(device) = pinned {
        return MemoryInfo::new(
            AllocationDevice::CUDA_PINNED,
            device,
            AllocatorType::Device,
            MemoryType::CPUOutput,
        )
        .map_err(ort_err);
    }
    MemoryInfo::new(AllocationDevice::CPU, 0, AllocatorType::Device, MemoryType::CPUOutput)
        .map_err(ort_err)
}

fn ort_err(e: ort::Error) -> anyhow::Error {
    anyhow::anyhow!("ONNX Runtime error: {e}")
}

/// `ORT_DYLIB_PATH` が指す共有ライブラリが実在することを確認する。
///
/// load-dynamic feature 下では未設定時に ort がシステムパスを探索してハングするため、
/// 推論に入る前に明示的に弾く。
fn ensure_ort_dylib(gpu_id: i32, provider: GpuProvider, path: Option<&str>) -> Result<()> {
    match path {
        Some(path) if !path.is_empty() => {
            if !Path::new(path).is_file() {
                anyhow::bail!(
                    "ORT_DYLIB_PATH is set to '{path}' but the file does not exist \
                     (or is not a regular file).\n\
                     Download ONNX Runtime from:\n  \
                     https://github.com/microsoft/onnxruntime/releases"
                );
            }
            eprintln!("ORT_DYLIB_PATH: {path}");
            Ok(())
        }
        _ if gpu_id >= 0 && provider == GpuProvider::DirectMl => anyhow::bail!(
            "ORT_DYLIB_PATH environment variable is not set.\n\
             DirectML inference requires a DirectML-enabled onnxruntime.dll.\n\
             Set ORT_DYLIB_PATH to the path of that DLL."
        ),
        _ => {
            let mode_hint = if gpu_id >= 0 {
                "GPU inference requires a GPU-enabled ONNX Runtime (onnxruntime-linux-x64-gpu-*)."
            } else {
                "CPU inference requires an ONNX Runtime library (GPU or CPU build)."
            };
            anyhow::bail!(
                "ORT_DYLIB_PATH environment variable is not set.\n\
                 {mode_hint}\n\
                 Download from: https://github.com/microsoft/onnxruntime/releases\n\
                 Example:\n  \
                 ORT_DYLIB_PATH=/path/to/libonnxruntime.so ..."
            );
        }
    }
}

fn validate_session_settings(cfg: &OnnxConfig) -> Result<bool> {
    if cfg.batch_size == 0 {
        anyhow::bail!("OnnxConfig.batch_size must be > 0");
    }
    anyhow::ensure!(
        (1..=MAX_INTRA_THREADS).contains(&cfg.intra_threads),
        "OnnxConfig.intra_threads must be 1..={MAX_INTRA_THREADS}"
    );
    let directml = cfg.gpu_id >= 0 && cfg.gpu_provider == GpuProvider::DirectMl;
    if directml {
        anyhow::ensure!(!cfg.use_tensorrt, "TensorRT requires the CUDA provider");
        anyhow::ensure!(cfg!(windows), "DirectML requires Windows");
    }
    validate_batch_profile_bounds(&cfg.tensorrt_batch_profiles, Some(cfg.batch_size))?;
    if !cfg.tensorrt_batch_profiles.is_empty() {
        anyhow::ensure!(
            cfg.use_tensorrt && cfg.gpu_id >= 0,
            "TensorRTBatchProfiles requires TensorRT on a CUDA device"
        );
    }

    Ok(directml)
}

fn validate_profile_input_format(cfg: &OnnxConfig, format: InputFormat) -> Result<()> {
    anyhow::ensure!(
        cfg.tensorrt_batch_profiles.is_empty() || format == InputFormat::Basic,
        "TensorRTBatchProfiles requires a basic-format model"
    );
    Ok(())
}

fn create_session(
    cfg: &OnnxConfig,
    options: &ModelOptions,
    expected: (InputFormat, BasicInputType),
    batch_range: RangeInclusive<usize>,
    cuda_graph: bool,
    resolve_cache: impl FnOnce(&OnnxConfig, InputFormat) -> Result<Option<PathBuf>>,
) -> Result<EvaluatorSession> {
    let session = build_session(cfg, options, expected, batch_range, cuda_graph, resolve_cache)?;
    if cfg.use_tensorrt {
        check_session_input(cfg, expected, model_input_signature(&session.inner)?)?;
    }
    Ok(session)
}

fn build_session(
    cfg: &OnnxConfig,
    options: &ModelOptions,
    (input_format, basic_input_type): (InputFormat, BasicInputType),
    batch_range: RangeInclusive<usize>,
    cuda_graph: bool,
    resolve_cache: impl FnOnce(&OnnxConfig, InputFormat) -> Result<Option<PathBuf>>,
) -> Result<EvaluatorSession> {
    use ort::ep::ExecutionProvider;

    let directml = validate_session_settings(cfg)?;
    validate_profile_input_format(cfg, input_format)?;

    ensure_ort_dylib(
        cfg.gpu_id,
        cfg.gpu_provider,
        std::env::var("ORT_DYLIB_PATH").ok().as_deref(),
    )?;

    eprintln!("Loading ONNX model: {}", cfg.model_path.display());

    let mut builder = crate::environment::session_builder()?
        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::All)
        .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?
        .with_intra_threads(cfg.intra_threads)
        .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?;

    if let Some(path) = &options.profiling {
        builder = builder
            .with_profiling(path)
            .map_err(|e| anyhow::anyhow!("ORT profiling configuration: {e}"))?;
    }
    let cuda_provider = || {
        let mut provider =
            ort::execution_providers::CUDAExecutionProvider::default().with_device_id(cfg.gpu_id);
        if let Some(bytes) = options.cuda_arena_bytes {
            provider = provider
                .with_memory_limit(bytes)
                .with_arena_extend_strategy(ort::ep::ArenaExtendStrategy::SameAsRequested);
        }
        if !options.cuda_tf32 {
            provider = provider.with_tf32(false);
        }
        provider
    };
    let mut cache_dir = None;
    let session = if directml {
        eprintln!("Using DirectML adapter {}", cfg.gpu_id);
        let ep = ort::execution_providers::DirectMLExecutionProvider::default()
            .with_device_id(cfg.gpu_id)
            .build()
            .error_on_failure();
        // DirectML EP は、メモリパターンの最適化を無効にした逐次実行の session だけを受け付ける。
        builder
            .with_memory_pattern(false)
            .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?
            .with_parallel_execution(false)
            .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?
            .with_execution_providers([ep])
            .map_err(|e| {
                anyhow::anyhow!(
                    "DirectML EP registration failed (is ORT_DYLIB_PATH a DirectML build of onnxruntime?): {e}"
                )
            })?
            .commit_from_file(&cfg.model_path)
            .map_err(ort_err)?
    } else if cfg.gpu_id >= 0 {
        if cfg.use_tensorrt {
            eprintln!("Using TensorRT (FP16) on GPU {}", cfg.gpu_id);

            let mut trt_ep = ort::execution_providers::TensorRTExecutionProvider::default()
                .with_device_id(cfg.gpu_id)
                .with_fp16(true)
                .with_cuda_graph(cuda_graph)
                .with_engine_cache(cfg.tensorrt_cache.is_some());
            if let Some(bytes) = options.tensorrt_workspace_bytes {
                trt_ep = trt_ep.with_max_workspace_size(bytes);
            }
            if cfg.tensorrt.context_memory_sharing {
                trt_ep = trt_ep.with_context_memory_sharing(true);
            }
            if cfg.tensorrt.layer_norm_fp32 {
                eprintln!("TensorRT LayerNorm Pow and Reduce: FP32");
                trt_ep = trt_ep.with_layer_norm_fp32_fallback(true);
            }
            if let Some(directory) = timing_cache_dir(cfg)? {
                eprintln!("TensorRT timing cache: {}", directory.display());
                trt_ep =
                    trt_ep.with_timing_cache(true).with_timing_cache_path(path_str(directory)?);
            }
            if input_format != InputFormat::Basic {
                trt_ep = trt_ep.with_builder_optimization_level(TENSORRT_OPTIMIZATION_LEVEL_TOKENS);
            }
            // 形状の範囲を固定する。未指定だと TensorRT EP は見たことのない
            // batch 数が来るたびに engine を作り直し、batch 数が毎回変わる呼び出し側で数秒ずつ止まる。
            let shapes = |n: usize| match input_format {
                InputFormat::Basic => basic_input_type.tensorrt_profile_shapes(n),
                InputFormat::StmTokensV1 => format!("tokens:{n}x{}", crate::tokens::TOKEN_COUNT),
                InputFormat::StmTokensV2(features) => format!("tokens:{n}x{}", features.row_len()),
            };
            let trt_ep = trt_ep
                .with_profile_min_shapes(shapes(*batch_range.start()))
                .with_profile_opt_shapes(shapes(*batch_range.end()))
                .with_profile_max_shapes(shapes(*batch_range.end()));
            cache_dir = resolve_cache(cfg, input_format)?;
            let engine_dir = cache_dir.as_ref().map(|path| {
                if cfg.tensorrt_batch_profiles.is_empty() {
                    path.clone()
                } else {
                    path.join(format!("rows{}-{}", batch_range.start(), batch_range.end()))
                }
            });
            if let Some(directory) = engine_dir
                .as_deref()
                .filter(|&directory| Some(directory) != cfg.tensorrt_cache.as_deref())
            {
                // TensorRT EP は保存先の末端だけを作る。下位ディレクトリの親が無いと保存に失敗する。
                std::fs::create_dir_all(directory).map_err(|error| {
                    anyhow::anyhow!("cannot create {}: {error}", directory.display())
                })?;
            }
            let trt_ep = if let Some(cache_path) = engine_dir.as_deref() {
                let cache_str = path_str(cache_path)?;
                eprintln!("TensorRT engine cache: {}", cache_path.display());
                trt_ep.with_engine_cache_path(cache_str)
            } else {
                eprintln!("TensorRT engine cache: disabled");
                trt_ep
            };

            match trt_ep.is_available() {
                Ok(true) => eprintln!("TensorRT execution provider: available"),
                Ok(false) => {
                    anyhow::bail!(
                        "TensorRTExecutionProvider is NOT available.\n\
                             Ensure TensorRT (libnvinfer.so.10) is in LD_LIBRARY_PATH.\n\
                             To use CUDA EP instead, omit TensorRT."
                    );
                }
                Err(e) => {
                    eprintln!("WARNING: Failed to check TensorRT EP availability: {e}");
                }
            }

            // TensorRT EP が局面形状をサポートしない場合に備え CUDA EP を後段に登録する
            let cuda_ep = cuda_provider().build().error_on_failure();
            let trt_ep = trt_ep.build().error_on_failure();

            builder
                .with_execution_providers([trt_ep, cuda_ep])
                .map_err(|e| anyhow::anyhow!("TensorRT/CUDA EP registration failed: {e}"))?
                .commit_from_file(&cfg.model_path)
                .map_err(ort_err)?
        } else {
            eprintln!("Using CUDA GPU {}", cfg.gpu_id);

            let cuda_ep = cuda_provider();
            if !options.cuda_tf32 {
                eprintln!("CUDA TF32: disabled");
            }
            match cuda_ep.is_available() {
                Ok(true) => eprintln!("CUDA execution provider: available"),
                Ok(false) => {
                    anyhow::bail!(
                        "CUDAExecutionProvider is NOT available in the loaded ONNX Runtime library.\n\
                             The library may be a CPU-only build.\n\
                             Check ORT_DYLIB_PATH points to a GPU-enabled onnxruntime."
                    );
                }
                Err(e) => {
                    eprintln!("WARNING: Failed to check CUDA EP availability: {e}");
                }
            }

            let ep = cuda_ep.build().error_on_failure();
            builder
                .with_execution_providers([ep])
                .map_err(|e| {
                    anyhow::anyhow!(
                        "CUDA EP registration failed (is onnxruntime-gpu installed?): {e}"
                    )
                })?
                .commit_from_file(&cfg.model_path)
                .map_err(ort_err)?
        }
    } else {
        eprintln!("Using CPU");
        builder.commit_from_file(&cfg.model_path).map_err(ort_err)?
    };

    Ok(EvaluatorSession {
        basic_io: BasicIo::LegacyFloat,
        cache_dir,
        inner: session,
        basic_graph: None,
        #[cfg(feature = "cuda-pinned-output")]
        pinned_device: (cfg.gpu_id >= 0 && !cfg.use_tensorrt && !directml).then_some(cfg.gpu_id),
    })
}

fn check_session_input(
    cfg: &OnnxConfig,
    expected: (InputFormat, BasicInputType),
    actual: (InputFormat, BasicInputType),
) -> Result<()> {
    validate_profile_input_format(cfg, actual.0)?;
    anyhow::ensure!(actual.0 == expected.0, "model input format changed while loading");
    check_basic_input_type(expected.1, actual.1)
}

const TENSORRT_OPTIMIZATION_LEVEL_TOKENS: u8 = 2;

/// `OnnxConfig.intra_threads` の上限。
pub const MAX_INTRA_THREADS: usize = 256;

fn path_str(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        anyhow::anyhow!("TensorRT cache path contains non-UTF-8 characters: {}", path.display())
    })
}

/// timing cache の保存先。モデルをまたいで使い回すので、条件ごとの下位ディレクトリには分けない。
fn timing_cache_dir(cfg: &OnnxConfig) -> Result<Option<&Path>> {
    if !cfg.tensorrt.timing_cache {
        return Ok(None);
    }
    cfg.tensorrt_cache
        .as_deref()
        .map(Some)
        .ok_or_else(|| anyhow::anyhow!("TensorRT timing cache requires a cache directory"))
}

/// TensorRT エンジンキャッシュの保存先。追加プロファイルがある場合は全範囲の共通親を返す。
/// `cache_per_configuration` を有効にするとモデルなどの条件でも分ける。
///
/// ONNX Runtime を読み込んだ後に呼ぶ。セッションと同じ設定、入力形式、
/// `ModelOptions::tensorrt_workspace_bytes` を渡す。
pub fn tensorrt_engine_cache_dir(
    cfg: &OnnxConfig,
    input_format: InputFormat,
    workspace_bytes: Option<usize>,
) -> Result<Option<PathBuf>> {
    engine_cache_dir(cfg, input_format, workspace_bytes, || {
        Ok((cuda_device_name(cfg.gpu_id)?, ort::info()))
    })
}

fn validate_engine_cache_root(cfg: &OnnxConfig) -> Result<Option<&Path>> {
    anyhow::ensure!(
        cfg.tensorrt_cache.is_some() || !cfg.tensorrt.cache_per_configuration,
        "per-configuration TensorRT cache requires a cache directory"
    );
    Ok(cfg.tensorrt_cache.as_deref())
}

fn engine_cache_dir(
    cfg: &OnnxConfig,
    input_format: InputFormat,
    workspace_bytes: Option<usize>,
    environment: impl FnOnce() -> Result<(String, &'static str)>,
) -> Result<Option<PathBuf>> {
    let Some(root) = validate_engine_cache_root(cfg)? else {
        return Ok(None);
    };
    let mut root = root.to_owned();
    if input_format == InputFormat::Basic && !cfg.tensorrt_batch_profiles.is_empty() {
        root.push(format!("batch{}-profiles", cfg.batch_size));
        // 上限の列をそのまま識別子にし、ファイルシステムの 1 成分の長さを超えないよう分割する。
        for chunk in cfg.tensorrt_batch_profiles.chunks(8) {
            root.push(chunk.iter().map(usize::to_string).collect::<Vec<_>>().join("-"));
        }
    }
    if !cfg.tensorrt.cache_per_configuration {
        let options = engine_option_directory(cfg.tensorrt, workspace_bytes);
        return Ok(Some(if options.is_empty() {
            root
        } else {
            root.join(options)
        }));
    }
    let model_hash = file_hash(&cfg.model_path)?;
    let (gpu_name, runtime_build) = environment()?;
    let name = engine_cache_name(&EngineCacheKey {
        model_stem: cfg.model_path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("model"),
        model_hash,
        gpu_name: &gpu_name,
        batch_size: cfg.batch_size,
        input_format,
        options: cfg.tensorrt,
        workspace_bytes,
        runtime_build,
    });
    Ok(Some(root.join(name)))
}

/// 下位ディレクトリの名前に入れる条件。GPU の番号は機械の構成や再起動で変わり得るので入れない。
struct EngineCacheKey<'a> {
    model_stem: &'a str,
    model_hash: u64,
    gpu_name: &'a str,
    batch_size: usize,
    input_format: InputFormat,
    options: TensorRtOptions,
    workspace_bytes: Option<usize>,
    runtime_build: &'a str,
}

const LAYER_NORM_FP32_LABEL: &str = "layer-norm-fp32";

fn engine_option_directory(options: TensorRtOptions, workspace_bytes: Option<usize>) -> String {
    let mut directory = [
        (options.layer_norm_fp32, LAYER_NORM_FP32_LABEL),
        (options.timing_cache, "timing"),
        (options.context_memory_sharing, "shared-context"),
    ]
    .into_iter()
    .filter_map(|(enabled, label)| enabled.then_some(label))
    .collect::<Vec<_>>()
    .join("-");
    if let Some(bytes) = workspace_bytes {
        if !directory.is_empty() {
            directory.push('-');
        }
        directory.push_str(&format!("workspace-{bytes}"));
    }
    directory
}

fn engine_cache_name(key: &EngineCacheKey<'_>) -> String {
    let sanitize = |text: &str, always_hash: bool| -> String {
        let mut label: String = text
            .chars()
            .take(32)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if always_hash || text.chars().count() > 32 {
            label.push_str(&format!("-{:016x}", fnv1a(FNV_OFFSET, text.as_bytes())));
        }
        label
    };
    let (format, level) = match key.input_format {
        InputFormat::Basic => ("basic", String::new()),
        InputFormat::StmTokensV1 => (
            "stm-tokens-v1",
            format!(".optimization-level{TENSORRT_OPTIMIZATION_LEVEL_TOKENS}"),
        ),
        InputFormat::StmTokensV2(features) => (
            features.name(),
            format!(".optimization-level{TENSORRT_OPTIMIZATION_LEVEL_TOKENS}"),
        ),
    };
    let options = engine_option_directory(key.options, key.workspace_bytes);
    format!(
        "{}-{:016x}.{}.batch{}.{format}.fp16{}{level}.onnxruntime-{:016x}",
        sanitize(key.model_stem, false),
        key.model_hash,
        sanitize(key.gpu_name, true),
        key.batch_size,
        if options.is_empty() {
            String::new()
        } else {
            format!("-{options}")
        },
        fnv1a(FNV_OFFSET, key.runtime_build.as_bytes()),
    )
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv1a(state: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(state, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn file_hash(path: &Path) -> Result<u64> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|error| anyhow::anyhow!("cannot read {}: {error}", path.display()))?;
    let mut buffer = vec![0; 1 << 16];
    let mut hash = FNV_OFFSET;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hash);
        }
        hash = fnv1a(hash, &buffer[..read]);
    }
}

const CUDA_RUNTIME_LIBRARY: &str = if cfg!(windows) {
    "cudart64_12.dll"
} else {
    "libcudart.so.12"
};

type CudaDeviceProperties = unsafe extern "C" fn(*mut std::ffi::c_void, i32) -> i32;

/// CUDA Runtime が報告する device の製品名。CUDA の device 番号から名前を引く安全な API は無い。
fn cuda_device_name(device: i32) -> Result<String> {
    // 一度読み込んだ CUDA Runtime は解放しない。初期化済みの runtime を unload しないためと、
    // session を作り直すたびに読み込み直さないため。
    static LIBRARY: std::sync::OnceLock<std::result::Result<libloading::Library, String>> =
        std::sync::OnceLock::new();
    let library = LIBRARY
        .get_or_init(|| {
            // SAFETY: CUDA Runtime の初期化処理だけが走る共有ライブラリを、固定の名前で読み込む。
            unsafe { libloading::Library::new(CUDA_RUNTIME_LIBRARY) }
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| {
            anyhow::anyhow!(
                "per-configuration TensorRT cache requires {CUDA_RUNTIME_LIBRARY}: {error}"
            )
        })?;
    let mut properties = [0u64; 1024];
    // SAFETY: cudaGetDeviceProperties_v2 は cudaDeviceProp（先頭が char name[256]）を 1 つ書き込む。
    // 構造体の大きさは CUDA の major 版ごとに決まり、CUDA 12 では 1 KiB 強なので、8 byte 境界の
    // 8 KiB の領域に収まる。CUDA_RUNTIME_LIBRARY の major 版を変えるときは領域の大きさを見直す。
    // 関数ポインタは static に保持したライブラリのもので、呼び出しの間は有効。
    let code = unsafe {
        let get: libloading::Symbol<'_, CudaDeviceProperties> =
            library.get(b"cudaGetDeviceProperties_v2\0")?;
        get(properties.as_mut_ptr().cast(), device)
    };
    anyhow::ensure!(code == 0, "cudaGetDeviceProperties error {code}");
    let name: Vec<u8> = properties
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .take(256)
        .take_while(|&byte| byte != 0)
        .collect();
    let name = String::from_utf8_lossy(&name).trim().to_string();
    anyhow::ensure!(!name.is_empty(), "CUDA device {device} has no name");
    Ok(name)
}

impl OnnxEvaluator {
    /// 基本形式のモデルを読み込む。token形式は受理しない。
    pub fn new(cfg: &OnnxConfig) -> Result<Self> {
        let options = ModelOptions::default();
        let probe = probe_model(cfg, InputFormat::Basic)?;
        if let InputProbe::Known(format, _) = &probe {
            validate_profile_input_format(cfg, *format)?;
            anyhow::ensure!(
                *format == InputFormat::Basic,
                "legacy evaluator requires basic inputs"
            );
        }
        load_main_session(
            cfg,
            &options,
            probe,
            |_| Ok(()),
            |session| Self::from_session(session, cfg, &options, 1, false),
        )
    }

    fn from_session(
        mut session: EvaluatorSession,
        cfg: &OnnxConfig,
        options: &ModelOptions,
        min_batch: usize,
        cuda_graph: bool,
    ) -> Result<Self> {
        let batch_size = cfg.batch_size;
        anyhow::ensure!(
            model_format(&session.inner)? == crate::InputFormat::Basic,
            "legacy evaluator requires basic inputs"
        );
        let kind = validate_model(&session.inner, batch_size, crate::InputFormat::Basic)?;
        session.basic_io = BasicIo::new(batch_size, kind)?;
        if cuda_graph {
            session.basic_graph =
                Some(Box::new(BasicGraph::new(cfg, options, kind, session.cache_dir.as_deref())?));
        }
        let float_padding = if min_batch > 1 && kind == BasicInputType::Float {
            [
                zeroed_rows(min_batch, FEATURES1_SIZE)?,
                zeroed_rows(min_batch, FEATURES2_SIZE)?,
            ]
        } else {
            [Vec::new(), Vec::new()]
        };
        let mut profiles = Vec::new();
        profiles.try_reserve_exact(cfg.tensorrt_batch_profiles.len())?;
        let mut first = 1;
        for &bound in &cfg.tensorrt_batch_profiles {
            let mut profile = create_session(
                cfg,
                options,
                (InputFormat::Basic, kind),
                first..=bound,
                false,
                |_, _| Ok(session.cache_dir.clone()),
            )?;
            validate_model(&profile.inner, bound, InputFormat::Basic)?;
            profile.basic_io = BasicIo::new(bound, kind)?;
            profiles.push((bound, profile));
            first = bound + 1;
        }
        #[cfg(feature = "cuda-basic-single-row-session")]
        // 1行と複数行が交互に来ると、CUDA の畳み込み実行計画を再利用できない場合がある。
        let single_row = if cfg.gpu_id >= 0
            && !cfg.use_tensorrt
            && cfg.gpu_provider == GpuProvider::Cuda
            && batch_size > 1
            && min_batch == 1
            && options.profiling.is_none()
        {
            let mut session = create_session(
                cfg,
                options,
                (InputFormat::Basic, kind),
                1..=batch_size,
                false,
                |cfg, format| {
                    tensorrt_engine_cache_dir(cfg, format, options.tensorrt_workspace_bytes)
                },
            )?;
            let actual_kind =
                validate_model(&session.inner, batch_size, crate::InputFormat::Basic)?;
            check_basic_input_type(kind, actual_kind)?;
            session.basic_io = BasicIo::new(1, kind)?;
            eprintln!("CUDA single-row session enabled");
            Some(Box::new(session))
        } else {
            None
        };
        eprintln!("Basic ONNX model loaded. Batch size: {batch_size}");

        Ok(Self {
            sessions: BasicSessions {
                main: session,
                min_batch,
                profiles,
                #[cfg(feature = "cuda-basic-single-row-session")]
                single_row,
            },
            batch_size,
            float_padding,
            f1_buf: zeroed_rows(batch_size, FEATURES1_SIZE)?,
            f2_buf: zeroed_rows(batch_size, FEATURES2_SIZE)?,
            single_values: Vec::with_capacity(1),
            single_policy: Vec::with_capacity(MAX_MOVE_LABEL_NUM),
            #[cfg(feature = "inference-diagnostics")]
            timings: crate::InferenceTimings::default(),
        })
    }

    /// 局面を batch に分け、手番側の勝率を返す。
    pub fn evaluate(&mut self, positions: &[Position]) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(positions.len());
        for chunk in positions.chunks(self.batch_size) {
            self.run_chunk(chunk.par_iter(), &mut out, None)?;
        }
        Ok(out)
    }

    /// 最大 batch 以下の入力を推論し、手番側勝率と policy logits を追記する。
    pub fn evaluate_with_policy<'a>(
        &mut self,
        positions: impl IndexedParallelIterator<Item = &'a Position>,
        values: &mut Vec<f32>,
        policy: &mut Vec<f32>,
    ) -> Result<()> {
        if positions.len() > self.batch_size {
            anyhow::bail!(
                "evaluate_with_policy: {} positions exceed batch_size {}",
                positions.len(),
                self.batch_size
            );
        }
        self.run_chunk(positions, values, Some(policy))
    }

    fn run_chunk<'a>(
        &mut self,
        positions: impl IndexedParallelIterator<Item = &'a Position>,
        out: &mut Vec<f32>,
        policy_out: Option<&mut Vec<f32>>,
    ) -> Result<()> {
        let n = positions.len();
        debug_assert!(n <= self.batch_size);
        if n == 0 {
            return Ok(());
        }

        self.f1_buf[..n * FEATURES1_SIZE].fill(0.0);
        self.f2_buf[..n * FEATURES2_SIZE].fill(0.0);

        self.f1_buf[..n * FEATURES1_SIZE]
            .par_chunks_mut(FEATURES1_SIZE)
            .zip(self.f2_buf[..n * FEATURES2_SIZE].par_chunks_mut(FEATURES2_SIZE))
            .zip(positions)
            .for_each(|((f1, f2), pos)| make_input_features(pos, f1, f2));

        Self::run_inputs(
            (&mut self.sessions, &mut self.float_padding),
            n,
            &self.f1_buf[..n * FEATURES1_SIZE],
            &self.f2_buf[..n * FEATURES2_SIZE],
            out,
            policy_out,
            #[cfg(feature = "inference-diagnostics")]
            &mut self.timings,
        )
    }

    fn run_inputs(
        buffers: (&mut BasicSessions, &mut [Vec<f32>; 2]),
        n: usize,
        first: &[f32],
        second: &[f32],
        out: &mut Vec<f32>,
        policy_out: Option<&mut Vec<f32>>,
        #[cfg(feature = "inference-diagnostics")] timings: &mut crate::InferenceTimings,
    ) -> Result<()> {
        Self::forward_inputs(
            buffers,
            n,
            BasicPlanes {
                first,
                second,
                keys: None,
            },
            policy_out.is_some(),
            |values, policy| {
                out.extend_from_slice(values);
                if let Some(output) = policy_out {
                    output.extend_from_slice(policy.expect("requested policy"));
                }
            },
            #[cfg(feature = "inference-diagnostics")]
            timings,
        )
    }

    fn forward_inputs<R>(
        (sessions, float_padding): (&mut BasicSessions, &mut [Vec<f32>; 2]),
        rows: usize,
        planes: BasicPlanes<'_>,
        need_policy: bool,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
        #[cfg(feature = "inference-diagnostics")] timings: &mut crate::InferenceTimings,
    ) -> Result<R> {
        // ORT resource より先に宣言し、逆順の Drop で解放時間も記録する。
        #[cfg(feature = "inference-diagnostics")]
        let mut timer = ForwardTimer::new(timings, rows);
        let n = rows.max(sessions.min_batch);
        let session = sessions.for_rows(n);
        #[cfg(feature = "cuda-pinned-output")]
        let pinned = session.pinned_device;
        let session_inner = &mut session.inner;
        let graph = session.basic_graph.as_deref_mut();
        match &mut session.basic_io {
            BasicIo::LegacyFloat => {
                let inputs = [planes.first, planes.second];
                let inputs = if n > rows {
                    let [first, second] = float_padding;
                    [
                        pad_basic_plane(first, inputs[0], FEATURES1_SIZE),
                        pad_basic_plane(second, inputs[1], FEATURES2_SIZE),
                    ]
                } else {
                    inputs
                };
                if let Some(BasicGraph::Float(graph)) = graph
                    && n == graph.rows
                {
                    return graph.run(
                        inputs,
                        rows,
                        need_policy,
                        consume,
                        #[cfg(feature = "inference-diagnostics")]
                        &mut timer,
                    );
                }
                Self::forward_basic_legacy(
                    session_inner,
                    (BasicInputType::Float, n, rows),
                    inputs,
                    need_policy,
                    consume,
                    #[cfg(feature = "cuda-pinned-output")]
                    pinned,
                    #[cfg(feature = "inference-diagnostics")]
                    &mut timer,
                )
            }
            BasicIo::LegacyByte([a, b]) => {
                planes
                    .write_bytes(&mut a[..rows * FEATURES1_SIZE], &mut b[..rows * INPUT2_CHANNELS]);
                let inputs = [
                    pad_rows(a, rows, n, FEATURES1_SIZE),
                    pad_rows(b, rows, n, INPUT2_CHANNELS),
                ];
                if let Some(BasicGraph::Byte(graph)) = graph
                    && n == graph.rows
                {
                    return graph.run(
                        inputs,
                        rows,
                        need_policy,
                        consume,
                        #[cfg(feature = "inference-diagnostics")]
                        &mut timer,
                    );
                }
                Self::forward_basic_legacy(
                    session_inner,
                    (BasicInputType::Byte, n, rows),
                    inputs,
                    need_policy,
                    consume,
                    #[cfg(feature = "cuda-pinned-output")]
                    pinned,
                    #[cfg(feature = "inference-diagnostics")]
                    &mut timer,
                )
            }
            BasicIo::Packed([a, b]) => {
                planes.write_packed(&mut a[..rows * PACKED1_BYTES], &mut b[..rows * PACKED2_BYTES]);
                let inputs = [
                    pad_rows(a, rows, n, PACKED1_BYTES),
                    pad_rows(b, rows, n, PACKED2_BYTES),
                ];
                if let Some(BasicGraph::Byte(graph)) = graph
                    && n == graph.rows
                {
                    return graph.run(
                        inputs,
                        rows,
                        need_policy,
                        consume,
                        #[cfg(feature = "inference-diagnostics")]
                        &mut timer,
                    );
                }
                Self::forward_basic_legacy(
                    session_inner,
                    (BasicInputType::Packed, n, rows),
                    inputs,
                    need_policy,
                    consume,
                    #[cfg(feature = "cuda-pinned-output")]
                    pinned,
                    #[cfg(feature = "inference-diagnostics")]
                    &mut timer,
                )
            }
        }
    }

    fn forward_basic_legacy<
        T: PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
        R,
    >(
        session: &mut Session,
        (kind, n, rows): (BasicInputType, usize, usize),
        [first, second]: [&[T]; 2],
        need_policy: bool,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
        #[cfg(feature = "cuda-pinned-output")] pinned: Option<i32>,
        #[cfg(feature = "inference-diagnostics")] timer: &mut ForwardTimer<'_>,
    ) -> Result<R> {
        let [shape1, shape2] = kind.shapes(n);
        let input1 =
            inference_try!(timer, TensorRef::from_array_view((shape1, first)).map_err(ort_err));
        let input2 =
            inference_try!(timer, TensorRef::from_array_view((shape2, second)).map_err(ort_err));

        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::BindingSetup);
        let output_mem = inference_try!(
            timer,
            output_memory(
                #[cfg(feature = "cuda-pinned-output")]
                pinned,
            )
        );
        let mut binding = inference_try!(timer, session.create_binding().map_err(ort_err));
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::InputBind);
        let [name1, name2] = kind.names();
        inference_try!(timer, binding.bind_input(name1, &input1).map_err(ort_err));
        inference_try!(timer, binding.bind_input(name2, &input2).map_err(ort_err));
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::OutputBind);
        // value のみでも全出力をバインドし、未バインド出力の runtime 処理を避ける。
        inference_try!(
            timer,
            binding.bind_output_to_device("output_policy", &output_mem).map_err(ort_err)
        );
        inference_try!(
            timer,
            binding.bind_output_to_device("output_value", &output_mem).map_err(ort_err)
        );
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::RunBinding);
        let outputs = inference_try!(timer, session.run_binding(&binding).map_err(ort_err));
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::OutputValidationCopy);
        let (value_shape, values) = inference_try!(
            timer,
            outputs["output_value"].try_extract_tensor::<f32>().map_err(ort_err)
        );
        inference_ensure!(
            timer,
            value_shape.as_ref() == [n as i64, 1],
            "value output shape mismatch: {value_shape:?}"
        );
        let values = &values[..rows];
        inference_ensure!(
            timer,
            values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "value must be a finite probability"
        );
        let policy = if need_policy {
            let (shape, logits) = inference_try!(
                timer,
                outputs["output_policy"].try_extract_tensor::<f32>().map_err(ort_err)
            );
            inference_ensure!(
                timer,
                shape.as_ref() == [n as i64, MAX_MOVE_LABEL_NUM as i64],
                "policy output shape mismatch: {shape:?}"
            );
            let logits = &logits[..rows * MAX_MOVE_LABEL_NUM];
            inference_ensure!(
                timer,
                policy_logits_are_finite(logits),
                "policy contains non-finite logits"
            );
            Some(logits)
        } else {
            None
        };
        let result = consume(values, policy);
        #[cfg(feature = "inference-diagnostics")]
        timer.finish();
        Ok(result)
    }

    fn run_single(
        &mut self,
        logits: &mut [f32],
        operation: impl FnOnce(&mut Self, &mut Vec<f32>, &mut Vec<f32>) -> Result<()>,
    ) -> Result<f32> {
        anyhow::ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let mut values = std::mem::take(&mut self.single_values);
        let mut policy = std::mem::take(&mut self.single_policy);
        values.clear();
        policy.clear();
        let result = operation(self, &mut values, &mut policy);
        let value = if result.is_ok() {
            logits.copy_from_slice(&policy);
            values[0]
        } else {
            0.0
        };
        self.single_values = values;
        self.single_policy = policy;
        result.map(|()| value)
    }
}

const INPUT_FORMAT_KEY: &str = "rshogi.input_format";
const POLICY_FORMAT: &str = "direction-destination-2187-v1";
const VALUE_FORMAT: &str = "stm-expected-score-sigmoid-v1";

enum InputProbe {
    Known(InputFormat, BasicInputType),
    Failed(anyhow::Error),
}

/// 実行プロバイダを付けない CPU のセッションでメタデータだけを読み、入力形式を判定する。
fn probe_model(cfg: &OnnxConfig, default_format: InputFormat) -> Result<InputProbe> {
    if !cfg.use_tensorrt {
        return Ok(InputProbe::Known(default_format, BasicInputType::Float));
    }
    // ORT を初期化する前に、create_session と同じ設定とライブラリの検査を通す。
    validate_session_settings(cfg)?;
    ensure_ort_dylib(
        cfg.gpu_id,
        cfg.gpu_provider,
        std::env::var("ORT_DYLIB_PATH").ok().as_deref(),
    )?;
    let session = crate::environment::session_builder()?
        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Disable)
        .map_err(|e| anyhow::anyhow!("ORT builder error: {e}"))?
        .commit_from_file(&cfg.model_path);
    match session {
        Ok(session) => {
            let (format, kind) = model_input_signature(&session)?;
            Ok(InputProbe::Known(format, kind))
        }
        // CPU カーネルのない演算も、TensorRT/CUDA では実行できる場合がある。
        Err(error) => {
            eprintln!(
                "ONNX CPU input probe failed ({error}); trying f32, u8 and bit-packed basic TensorRT profiles"
            );
            Ok(InputProbe::Failed(ort_err(error)))
        }
    }
}

fn load_main_session<T>(
    cfg: &OnnxConfig,
    options: &ModelOptions,
    probe: InputProbe,
    before_cache_use: impl FnOnce(&Path) -> Result<()>,
    finish: impl FnOnce(EvaluatorSession) -> Result<T>,
) -> Result<T> {
    // キャッシュ先は入力型によらないので、通知は最初の 1 回だけでよい。
    let mut before_cache_use = Some(before_cache_use);
    // CPU で型を調べられなかったときは、TensorRT の入力名と形が合う方を f32、u8、ビット詰めの順に試す。
    let candidates: &[(InputFormat, BasicInputType)] = match &probe {
        InputProbe::Known(format, kind) => &[(*format, *kind)],
        InputProbe::Failed(_) if cfg.use_tensorrt => &[
            (InputFormat::Basic, BasicInputType::Float),
            (InputFormat::Basic, BasicInputType::Byte),
            (InputFormat::Basic, BasicInputType::Packed),
        ],
        InputProbe::Failed(_) => &[(InputFormat::Basic, BasicInputType::Float)],
    };
    let mut errors = Vec::new();
    let mut observer_error = None;
    for &expected in candidates {
        let loaded =
            build_session(cfg, options, expected, cfg.main_batch_range(), false, |cfg, format| {
                let directory =
                    tensorrt_engine_cache_dir(cfg, format, options.tensorrt_workspace_bytes)?;
                if let Some(path) = &directory
                    && let Some(notify) = before_cache_use.take()
                    && let Err(error) = notify(path)
                {
                    observer_error = Some(error);
                    anyhow::bail!("TensorRT cache observer failed");
                }
                Ok(directory)
            })
            .and_then(|session| {
                if cfg.use_tensorrt {
                    check_session_input(cfg, expected, model_input_signature(&session.inner)?)?;
                }
                Ok(session)
            });
        // 呼び出し側の通知の失敗は、別の入力型を試さずにそのまま返す。
        if let Some(error) = observer_error.take() {
            return Err(error);
        }
        match loaded {
            Ok(session) => return finish(session),
            Err(error) if matches!(probe, InputProbe::Known(..)) => return Err(error),
            Err(error) => errors.push(format!("{expected:?}: {error:#}")),
        }
    }
    let probe_error = match probe {
        InputProbe::Failed(error) => error.to_string(),
        InputProbe::Known(..) => "none".to_owned(),
    };
    Err(anyhow::anyhow!(
        "ONNX CPU input probe failed ({probe_error}); TensorRT load failed: {}",
        errors.join("; ")
    ))
}

fn zeroed_rows<T: Default + Clone>(rows: usize, width: usize) -> Result<Vec<T>> {
    let len = rows.checked_mul(width).ok_or_else(|| anyhow::anyhow!("buffer size overflow"))?;
    zeroed(len)
}

fn model_input_signature(session: &Session) -> Result<(InputFormat, BasicInputType)> {
    let format = model_format(session)?;
    let kind = if format == InputFormat::Basic {
        basic_input_type(session)?
    } else {
        BasicInputType::Float
    };
    Ok((format, kind))
}

fn basic_input_type(session: &Session) -> Result<BasicInputType> {
    let [first, second] = session.inputs() else {
        anyhow::bail!("unexpected model input/output count");
    };
    classify_basic_input_type(
        [first, second].map(|input| (input.name(), input.dtype().tensor_type())),
    )
}

fn classify_basic_input_type(
    inputs: [(&str, Option<TensorElementType>); 2],
) -> Result<BasicInputType> {
    let [(first, first_type), (second, second_type)] = inputs;
    match (first_type, second_type) {
        (Some(TensorElementType::Float32), Some(TensorElementType::Float32)) => {
            Ok(BasicInputType::Float)
        }
        (Some(TensorElementType::Uint8), Some(TensorElementType::Uint8)) => {
            let packed = BasicInputType::Packed.names();
            match (packed.contains(&first), packed.contains(&second)) {
                (true, true) => Ok(BasicInputType::Packed),
                (false, false) => Ok(BasicInputType::Byte),
                _ => anyhow::bail!(
                    "bit-packed basic inputs must be named {} and {}; got {first} and {second}",
                    packed[0],
                    packed[1]
                ),
            }
        }
        _ => {
            let expected = if [first, second].iter().any(|input| {
                BasicInputType::Byte.names().contains(input)
                    || BasicInputType::Packed.names().contains(input)
            }) {
                TensorElementType::Uint8
            } else {
                TensorElementType::Float32
            };
            let dtype = |ty: Option<TensorElementType>| {
                ty.map_or_else(|| "non-tensor".into(), |ty| ty.to_string())
            };
            anyhow::bail!(
                "basic inputs must both be f32 or both be u8: {} expected {expected}, got {}; {} expected {expected}, got {}",
                first,
                dtype(first_type),
                second,
                dtype(second_type)
            );
        }
    }
}

fn check_basic_input_type(expected: BasicInputType, actual: BasicInputType) -> Result<()> {
    anyhow::ensure!(
        actual == expected,
        "model basic input dtype changed while loading: expected {}, got {}",
        expected.label(),
        actual.label()
    );
    Ok(())
}

fn model_format(session: &Session) -> Result<crate::InputFormat> {
    let metadata = session.metadata().map_err(ort_err)?;
    // missing key が空文字として返る runtime でも、空文字の宣言と未宣言を区別する。
    let keys = metadata.custom_keys().map_err(ort_err)?;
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
    let format = match custom(INPUT_FORMAT_KEY)?.as_deref() {
        None => crate::InputFormat::Basic,
        Some("stm-tokens-v1") => crate::InputFormat::StmTokensV1,
        Some(other) => crate::TokenFeatures::from_name(other, Default::default())
            .map(crate::InputFormat::StmTokensV2)
            .ok_or_else(|| anyhow::anyhow!("unsupported input format: {other}"))?,
    };
    for (key, expected) in [
        ("rshogi.policy_format", POLICY_FORMAT),
        ("rshogi.value_format", VALUE_FORMAT),
    ] {
        let value = custom(key)?;
        anyhow::ensure!(
            value.as_deref() == Some(expected)
                || (value.is_none() && format == crate::InputFormat::Basic),
            "missing or conflicting metadata {key}"
        );
    }
    Ok(format)
}

/// metadata から読んだ形式に、局面全体の特徴が依存する対局規則を入れる。
fn with_position_rules(format: InputFormat, rules: crate::PositionRules) -> InputFormat {
    match format {
        InputFormat::StmTokensV2(features) => InputFormat::StmTokensV2(crate::TokenFeatures {
            position: features.position.map(|_| rules),
            ..features
        }),
        other => other,
    }
}

fn policy_logits_are_finite(logits: &[f32]) -> bool {
    #[cfg(feature = "policy-validation-reduction")]
    {
        // 短絡を避け、連続した logit の有限性検査をコンパイラがベクトル化できるようにする。
        logits.iter().fold(true, |valid, value| valid & value.is_finite())
    }
    #[cfg(not(feature = "policy-validation-reduction"))]
    {
        let (blocks, tail) = logits.as_chunks::<64>();
        // ブロック内は短絡せずに検査し、異常を検出したブロックで打ち切る。
        blocks
            .iter()
            .all(|block| block.iter().fold(true, |valid, value| valid & value.is_finite()))
            && tail.iter().all(|value| value.is_finite())
    }
}

fn validate_model(
    session: &Session,
    max_batch: usize,
    format: crate::InputFormat,
) -> Result<BasicInputType> {
    use ort::value::ValueType;
    let kind = if format == InputFormat::Basic {
        basic_input_type(session)?
    } else {
        BasicInputType::Float
    };
    let inputs = match format {
        crate::InputFormat::Basic => {
            kind.names().into_iter().zip(kind.row_shapes().map(<[i64]>::to_vec)).collect()
        }
        crate::InputFormat::StmTokensV1 => {
            vec![("tokens", vec![crate::tokens::TOKEN_COUNT as i64])]
        }
        crate::InputFormat::StmTokensV2(features) => {
            vec![("tokens", vec![features.row_len() as i64])]
        }
    };
    for (outlets, expected, input) in [
        (session.inputs(), inputs, true),
        (
            session.outputs(),
            vec![("output_policy", vec![2187]), ("output_value", vec![1])],
            false,
        ),
    ] {
        anyhow::ensure!(outlets.len() == expected.len(), "unexpected model input/output count");
        for (name, tail) in expected {
            let outlet = outlets
                .iter()
                .find(|v| v.name() == name)
                .ok_or_else(|| anyhow::anyhow!("missing tensor {name}"))?;
            let ValueType::Tensor { ty, shape, .. } = outlet.dtype() else {
                anyhow::bail!("{name} must be a tensor");
            };
            let expected_type = if input && format == crate::InputFormat::StmTokensV1 {
                TensorElementType::Int64
            } else if input && matches!(format, crate::InputFormat::StmTokensV2(_)) {
                TensorElementType::Uint8
            } else if input {
                kind.element_type()
            } else {
                TensorElementType::Float32
            };
            anyhow::ensure!(
                *ty == expected_type,
                "incorrect {name} dtype: expected {expected_type}, got {ty}"
            );
            anyhow::ensure!(
                shape.len() == tail.len() + 1 && shape[1..] == tail,
                "unsupported {name} shape: {shape:?}"
            );
            anyhow::ensure!(
                shape[0] == -1 || (shape[0] == 1 && max_batch == 1),
                "{name} must support dynamic batches or batch 1"
            );
        }
    }
    Ok(kind)
}

impl crate::Evaluator for OnnxEvaluator {
    #[cfg(feature = "inference-diagnostics")]
    fn inference_timings(&self) -> Option<crate::InferenceTimings> {
        Some(self.timings)
    }

    fn input_format(&self) -> Option<crate::InputFormat> {
        Some(crate::InputFormat::Basic)
    }
    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(self.batch_size)
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        let (first, second) = input
            .basic()
            .ok_or_else(|| anyhow::anyhow!("basic evaluator requires basic encoded batch"))?;
        validate_batch_outputs(input.len(), self.batch_size, values, policies)?;
        if input.is_empty() {
            return Ok(());
        }
        Self::forward_inputs(
            (&mut self.sessions, &mut self.float_padding),
            input.len(),
            BasicPlanes {
                first,
                second,
                keys: input.basic_keys(),
            },
            true,
            |result, policy| {
                values.copy_from_slice(result);
                policies.copy_from_slice(policy.expect("requested policy"));
            },
            #[cfg(feature = "inference-diagnostics")]
            &mut self.timings,
        )
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        self.run_single(logits, |evaluator, values, policy| {
            evaluator.evaluate_with_policy(
                std::slice::from_ref(position).par_iter(),
                values,
                policy,
            )
        })
    }

    fn evaluate_encoded(
        &mut self,
        input: EncodedInput<'_>,
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        let (first, second) = input
            .basic()
            .ok_or_else(|| anyhow::anyhow!("basic evaluator requires basic encoded inputs"))?;
        self.run_single(logits, |evaluator, values, policy| {
            Self::run_inputs(
                (&mut evaluator.sessions, &mut evaluator.float_padding),
                1,
                first,
                second,
                values,
                Some(policy),
                #[cfg(feature = "inference-diagnostics")]
                &mut evaluator.timings,
            )
        })
        .map(Some)
    }
}

/// 基本 plane / token 形式の policy/value evaluator。
pub enum ModelEvaluator {
    /// 盤面・利きの62 plane と、持駒・王手の57 plane。
    Basic(OnnxEvaluator),
    /// 手番正規化した駒・持駒 token 入力。
    Tokens(TokenEvaluator),
}

/// 形式自動選択の推論精度と診断出力。
pub struct ModelOptions {
    /// false で CUDA TF32 を無効化する。true は runtime の既定設定を保つ。CPU では使わない。
    pub cuda_tf32: bool,
    /// ORT profile の保存先 prefix。
    pub profiling: Option<PathBuf>,
    /// 最小実行幅。既定の 1 は入力行数のまま実行する。
    pub min_batch: usize,
    /// 端数の batch を固定幅の TensorRT Graph で実行する。
    pub pad_to_graph: bool,
    /// CUDA EP のデバイスメモリアリーナ上限。セッション外の割り当ては含まない。
    pub cuda_arena_bytes: Option<usize>,
    /// TensorRT ビルダーのワークスペース上限。実行時の VRAM 全体は含まない。
    pub tensorrt_workspace_bytes: Option<usize>,
    /// 局面全体の特徴を入力に持つモデルへ渡す対局規則。
    pub position_rules: crate::PositionRules,
}

impl ModelOptions {
    /// モデルを開く前に推論オプションの組み合わせを検証する。
    pub fn validate_execution(&self, cfg: &OnnxConfig, cuda_graph: bool) -> Result<()> {
        self.execution_batch_size(cfg, cuda_graph)?;
        validate_session_settings(cfg)?;
        if cfg.use_tensorrt {
            timing_cache_dir(cfg)?;
            validate_engine_cache_root(cfg)?;
        }
        Ok(())
    }

    fn execution_batch_size(&self, cfg: &OnnxConfig, cuda_graph: bool) -> Result<usize> {
        if !cfg.tensorrt_batch_profiles.is_empty() {
            anyhow::ensure!(
                !cuda_graph,
                "TensorRTBatchProfiles is incompatible with TensorRTGraph"
            );
            anyhow::ensure!(
                self.profiling.is_none(),
                "TensorRTBatchProfiles is incompatible with ORT profiling"
            );
        }
        if cuda_graph {
            anyhow::ensure!(cfg.use_tensorrt, "TensorRTGraph requires TensorRT");
            anyhow::ensure!(
                cfg.batch_size > 1,
                "TensorRTGraph requires DNN_Batch_Size greater than 1"
            );
            anyhow::ensure!(
                self.profiling.is_none(),
                "TensorRTGraph does not support ORT profiling"
            );
            anyhow::ensure!(
                cfg!(any(target_os = "linux", windows)),
                "TensorRTGraph requires Linux or Windows with CUDA 12"
            );
        }
        anyhow::ensure!(!cfg.use_tensorrt || cfg.gpu_id >= 0, "TensorRT requires a CUDA device");
        self.execution_minimum(cfg.batch_size, cuda_graph)
    }

    fn execution_minimum(&self, capacity: usize, graph: bool) -> Result<usize> {
        anyhow::ensure!(
            self.min_batch == 1 || (1..=capacity).contains(&self.min_batch),
            "NNMinBatchSize must be between 1 and DNN_Batch_Size"
        );
        anyhow::ensure!(!self.pad_to_graph || graph, "TensorRTPadToGraph requires TensorRTGraph");
        Ok(if self.pad_to_graph {
            capacity
        } else {
            self.min_batch
        })
    }
}

impl Default for ModelOptions {
    fn default() -> Self {
        Self {
            cuda_tf32: true,
            profiling: None,
            min_batch: 1,
            pad_to_graph: false,
            cuda_arena_bytes: None,
            tensorrt_workspace_bytes: None,
            position_rules: crate::PositionRules::default(),
        }
    }
}

impl ModelEvaluator {
    /// モデルの入力形式を検証して読み込む。
    pub fn new(cfg: &OnnxConfig) -> Result<Self> {
        Self::with_options(cfg, &ModelOptions::default())
    }

    /// 精度設定と任意の ORT profile を指定して、モデルを読み込む。
    pub fn with_options(cfg: &OnnxConfig, options: &ModelOptions) -> Result<Self> {
        Self::with_cache_observer(cfg, options, false, |_| Ok(()))
    }

    /// TensorRT の最大バッチに CUDA Graph を使う。CUDA 12 runtime が必要。
    pub fn with_tensorrt_graph(cfg: &OnnxConfig, options: &ModelOptions) -> Result<Self> {
        Self::with_cache_observer(cfg, options, true, |_| Ok(()))
    }

    /// TensorRT がエンジンを読み書きする前にキャッシュ先を通知する。
    /// 追加プロファイルを指定した場合は各範囲の共通親を通知する。
    pub fn with_cache_observer(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        cuda_graph: bool,
        before_cache_use: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        let min_batch = options.execution_batch_size(cfg, cuda_graph)?;
        let probe = probe_model(cfg, InputFormat::StmTokensV1)?;
        load_main_session(cfg, options, probe, before_cache_use, |session| {
            Self::from_session(session, cfg, options, min_batch, cuda_graph)
        })
    }

    fn from_session(
        session: EvaluatorSession,
        cfg: &OnnxConfig,
        options: &ModelOptions,
        min_batch: usize,
        cuda_graph: bool,
    ) -> Result<Self> {
        match model_format(&session.inner)? {
            InputFormat::Basic => Ok(Self::Basic(OnnxEvaluator::from_session(
                session, cfg, options, min_batch, cuda_graph,
            )?)),
            format => Ok(Self::Tokens(TokenEvaluator::new(
                session,
                cfg,
                options,
                with_position_rules(format, options.position_rules),
                min_batch,
                cuda_graph,
            )?)),
        }
    }

    /// 局面を最大 batch ごとに分け、手番側の期待スコアを返す。policy のコピーは行わない。
    pub fn evaluate_values(&mut self, positions: &[Position]) -> Result<Vec<f32>> {
        match self {
            Self::Basic(evaluator) => evaluator.evaluate(positions),
            Self::Tokens(evaluator) => {
                let mut values = vec![0.0; positions.len()];
                for (chunk, output) in positions
                    .chunks(evaluator.batch_size)
                    .zip(values.chunks_mut(evaluator.batch_size))
                {
                    evaluator.run_iter(chunk.par_iter(), output, None)?;
                }
                Ok(values)
            }
        }
    }

    /// 最大 batch 以下の局面を推論し、value と局面順の policy logits を追記する。
    pub fn evaluate_with_policy(
        &mut self,
        positions: &[Position],
        values: &mut Vec<f32>,
        policy: &mut Vec<f32>,
    ) -> Result<()> {
        match self {
            Self::Basic(evaluator) => {
                evaluator.evaluate_with_policy(positions.par_iter(), values, policy)
            }
            Self::Tokens(evaluator) => {
                anyhow::ensure!(
                    positions.len() <= evaluator.batch_size,
                    "positions exceed batch_size"
                );
                append_token_outputs(positions.len(), values, policy, |values, policy| {
                    evaluator.run(positions, values, policy)
                })
            }
        }
    }

    /// 順序付き並列 iterator を直接 encode し、value と policy を入力順に追記する。
    /// 入力数は最大 batch 以下とし、局面や参照の中間配列は作らない。
    pub fn evaluate_with_policy_iter<'a>(
        &mut self,
        positions: impl IndexedParallelIterator<Item = &'a Position>,
        values: &mut Vec<f32>,
        policy: &mut Vec<f32>,
    ) -> Result<()> {
        match self {
            Self::Basic(evaluator) => evaluator.evaluate_with_policy(positions, values, policy),
            Self::Tokens(evaluator) => {
                let n = positions.len();
                anyhow::ensure!(n <= evaluator.batch_size, "positions exceed batch_size");
                append_token_outputs(n, values, policy, |values, policy| {
                    evaluator.run_iter(positions, values, Some(policy))
                })
            }
        }
    }

    /// profile を閉じ、ORT が保存したファイル名を返す。
    pub fn end_profiling(&mut self) -> Result<String> {
        let session = match self {
            Self::Basic(e) => &mut e.sessions.main,
            Self::Tokens(e) => &mut e.session,
        };
        session.inner.end_profiling().map_err(ort_err)
    }
}

fn append_token_outputs(
    n: usize,
    values: &mut Vec<f32>,
    policy: &mut Vec<f32>,
    run: impl FnOnce(&mut [f32], &mut [f32]) -> Result<()>,
) -> Result<()> {
    let value_start = values.len();
    let policy_start = policy.len();
    let value_end = value_start
        .checked_add(n)
        .ok_or_else(|| anyhow::anyhow!("value output size overflow"))?;
    let policy_end = n
        .checked_mul(MAX_MOVE_LABEL_NUM)
        .and_then(|len| policy_start.checked_add(len))
        .ok_or_else(|| anyhow::anyhow!("policy output size overflow"))?;
    values.try_reserve(n)?;
    policy.try_reserve(policy_end - policy_start)?;
    values.resize(value_end, 0.0);
    policy.resize(policy_end, 0.0);
    let result = run(&mut values[value_start..], &mut policy[policy_start..]);
    if result.is_err() {
        values.truncate(value_start);
        policy.truncate(policy_start);
    }
    result
}

/// token 行の ORT 入力の要素。stm-tokens-v1 は int64、stm-tokens-v2 は u8 の行をそのまま渡す。
trait TokenElement:
    PrimitiveTensorElementType + std::fmt::Debug + Copy + Default + Send + 'static
{
    fn from_byte(byte: u8) -> Self;
    fn encode(position: &Position, format: InputFormat, row: &mut [Self]) -> Result<()>;
}

impl TokenElement for i64 {
    fn from_byte(byte: u8) -> Self {
        Self::from(byte)
    }
    fn encode(position: &Position, format: InputFormat, row: &mut [Self]) -> Result<()> {
        anyhow::ensure!(format == InputFormat::StmTokensV1, "int64 token rows are stm-tokens-v1");
        for (slot, token) in row.iter_mut().zip(crate::tokens::encode(position)?) {
            *slot = Self::from(token);
        }
        Ok(())
    }
}

impl TokenElement for u8 {
    fn from_byte(byte: u8) -> Self {
        byte
    }
    fn encode(position: &Position, format: InputFormat, row: &mut [Self]) -> Result<()> {
        let InputFormat::StmTokensV2(features) = format else {
            anyhow::bail!("u8 token rows are stm-tokens-v2");
        };
        crate::token_features::encode_row(position, features, row)
    }
}

fn encode_token_inputs<'a, T: TokenElement>(
    positions: impl IndexedParallelIterator<Item = &'a Position>,
    format: InputFormat,
    output: &mut [T],
) -> Result<()> {
    let width = format.token_row_len().ok_or_else(|| anyhow::anyhow!("token format required"))?;
    let len = positions
        .len()
        .checked_mul(width)
        .ok_or_else(|| anyhow::anyhow!("token input size overflow"))?;
    anyhow::ensure!(len <= output.len(), "incorrect token buffer length");
    positions
        .zip(output[..len].par_chunks_mut(width))
        .try_for_each(|(position, row)| T::encode(position, format, row))
}

fn validate_batch_outputs(
    n: usize,
    capacity: usize,
    values: &[f32],
    policies: &[f32],
) -> Result<()> {
    anyhow::ensure!(n <= capacity, "batch capacity exceeded");
    anyhow::ensure!(
        values.len() == n && n.checked_mul(MAX_MOVE_LABEL_NUM) == Some(policies.len()),
        "incorrect output buffers"
    );
    Ok(())
}

/// token 形式の再利用可能な入力 buffer と ORT session。
pub struct TokenEvaluator {
    session: EvaluatorSession,
    io: TokenIo,
    format: InputFormat,
    width: usize,
    batch_size: usize,
    min_batch: usize,
    #[cfg(feature = "inference-diagnostics")]
    timings: crate::InferenceTimings,
}

struct TokenBuffers<T: TokenElement> {
    rows: Vec<T>,
    graph: Option<Box<FixedGraph<T, 1>>>,
}

enum TokenIo {
    Wide(TokenBuffers<i64>),
    Narrow(TokenBuffers<u8>),
}

macro_rules! with_token_io {
    ($io:expr, $buffers:ident => $body:expr) => {
        match $io {
            TokenIo::Wide($buffers) => $body,
            TokenIo::Narrow($buffers) => $body,
        }
    };
}

enum BasicGraph {
    Float(FixedGraph<f32, 2>),
    /// u8 の plane とビット詰めの入力。形と名前は `BasicInputType` から決まる。
    Byte(FixedGraph<u8, 2>),
}

impl BasicGraph {
    fn new(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        kind: BasicInputType,
        cache_dir: Option<&Path>,
    ) -> Result<Self> {
        let signature = (InputFormat::Basic, kind);
        let names = kind.names();
        let shapes = kind.shapes(cfg.batch_size);
        Ok(match kind {
            BasicInputType::Float => {
                Self::Float(FixedGraph::new(cfg, options, signature, cache_dir, names, shapes)?)
            }
            BasicInputType::Byte | BasicInputType::Packed => {
                Self::Byte(FixedGraph::new(cfg, options, signature, cache_dir, names, shapes)?)
            }
        })
    }
}

struct GraphInput<T: PrimitiveTensorElementType + std::fmt::Debug> {
    device: Tensor<T>,
    staged: Tensor<T>,
}

struct FixedGraph<T: PrimitiveTensorElementType + std::fmt::Debug, const N: usize> {
    binding: IoBinding,
    inputs: [GraphInput<T>; N],
    policy: Tensor<f32>,
    value: Tensor<f32>,
    // GPU テンソルと binding を先に解放し、確保元の allocator と session を最後まで保持する。
    _gpu_allocator: Allocator,
    _pinned_allocator: Allocator,
    session: Session,
    copies: CudaCopies,
    gpu_id: i32,
    rows: usize,
}

type SetCudaDevice = unsafe extern "C" fn(i32) -> i32;
type CudaMemcpy =
    unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_void, usize, i32) -> i32;

const CUDA_HOST_TO_DEVICE: i32 = 1;
const CUDA_DEVICE_TO_HOST: i32 = 2;

struct CudaCopies {
    set_device: SetCudaDevice,
    memcpy: CudaMemcpy,
    _library: libloading::Library,
}

impl CudaCopies {
    fn new() -> Result<Self> {
        // SAFETY: 固定名の CUDA 12 Runtime から ABI が既知の関数を取得し、呼び出し中ライブラリを保持する。
        let (library, set_device, memcpy) = unsafe {
            let library = libloading::Library::new(CUDA_RUNTIME_LIBRARY).map_err(|error| {
                anyhow::anyhow!("TensorRTGraph requires {CUDA_RUNTIME_LIBRARY}: {error}")
            })?;
            let set_device = *library.get(b"cudaSetDevice\0")?;
            let memcpy = *library.get(b"cudaMemcpy\0")?;
            (library, set_device, memcpy)
        };
        Ok(Self {
            set_device,
            memcpy,
            _library: library,
        })
    }

    fn activate(&self, device: i32) -> Result<()> {
        // SAFETY: 整数のデバイス番号のみを渡し、CUDA Runtime のエラーを確認する。
        let code = unsafe { (self.set_device)(device) };
        anyhow::ensure!(code == 0, "cudaSetDevice error {code}");
        Ok(())
    }

    fn upload<T: PrimitiveTensorElementType + std::fmt::Debug>(
        &self,
        source: &Tensor<T>,
        target: &mut Tensor<T>,
    ) -> Result<()> {
        anyhow::ensure!(
            source.shape() == target.shape()
                && source.memory_info().allocation_device() == AllocationDevice::CUDA_PINNED
                && target.memory_info().allocation_device() == AllocationDevice::CUDA,
            "unexpected CUDA upload buffers"
        );
        // SAFETY: 同じ形状の独立したテンソル間で、pinned hostからdeviceへの同期コピーを行う。
        let code = unsafe {
            (self.memcpy)(
                target.data_ptr_mut(),
                source.data_ptr(),
                source.shape().num_elements() * size_of::<T>(),
                CUDA_HOST_TO_DEVICE,
            )
        };
        anyhow::ensure!(code == 0, "cudaMemcpy upload error {code}");
        Ok(())
    }

    fn download(&self, source: &Tensor<f32>, target: &mut Tensor<f32>) -> Result<()> {
        anyhow::ensure!(
            source.shape() == target.shape()
                && source.memory_info().allocation_device() == AllocationDevice::CUDA
                && target.memory_info().allocation_device() == AllocationDevice::CPU,
            "unexpected CUDA download buffers"
        );
        // SAFETY: 同じ形状の独立したテンソル間で、完了済みdevice出力をhostへ同期コピーする。
        let code = unsafe {
            (self.memcpy)(
                target.data_ptr_mut(),
                source.data_ptr(),
                source.shape().num_elements() * size_of::<f32>(),
                CUDA_DEVICE_TO_HOST,
            )
        };
        anyhow::ensure!(code == 0, "cudaMemcpy download error {code}");
        Ok(())
    }
}

impl<T: PrimitiveTensorElementType + std::fmt::Debug + Copy + 'static, const N: usize>
    FixedGraph<T, N>
{
    fn new(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        signature: (InputFormat, BasicInputType),
        cache_dir: Option<&Path>,
        names: [&str; N],
        shapes: [impl Into<ort::value::Shape>; N],
    ) -> Result<Self> {
        let copies = CudaCopies::new()?;
        let session = create_session(cfg, options, signature, 1..=cfg.batch_size, true, |_, _| {
            Ok(cache_dir.map(Path::to_owned))
        })?
        .inner;
        let memory = MemoryInfo::new(
            AllocationDevice::CUDA,
            cfg.gpu_id,
            AllocatorType::Device,
            MemoryType::Default,
        )
        .map_err(ort_err)?;
        let gpu = Allocator::new(&session, memory).map_err(ort_err)?;
        let pinned = Allocator::new(
            &session,
            MemoryInfo::new(
                AllocationDevice::CUDA_PINNED,
                cfg.gpu_id,
                AllocatorType::Device,
                MemoryType::CPUInput,
            )
            .map_err(ort_err)?,
        )
        .map_err(ort_err)?;
        let cpu = Allocator::default();
        let rows = cfg.batch_size;
        let mut binding = session.create_binding().map_err(ort_err)?;
        let mut inputs = [const { None }; N];
        for ((slot, name), shape) in inputs.iter_mut().zip(names).zip(shapes) {
            let shape = shape.into();
            let device = Tensor::new(&gpu, shape.clone()).map_err(ort_err)?;
            let staged = Tensor::new(&pinned, shape).map_err(ort_err)?;
            binding.bind_input(name, &device).map_err(ort_err)?;
            *slot = Some(GraphInput { device, staged });
        }
        binding
            .bind_output(
                "output_policy",
                Tensor::<f32>::new(&gpu, [rows, MAX_MOVE_LABEL_NUM]).map_err(ort_err)?,
            )
            .map_err(ort_err)?;
        binding
            .bind_output("output_value", Tensor::<f32>::new(&gpu, [rows, 1]).map_err(ort_err)?)
            .map_err(ort_err)?;
        Ok(Self {
            binding,
            inputs: inputs.map(|input| input.expect("all graph inputs initialized")),
            policy: Tensor::new(&cpu, [rows, MAX_MOVE_LABEL_NUM]).map_err(ort_err)?,
            value: Tensor::new(&cpu, [rows, 1]).map_err(ort_err)?,
            _gpu_allocator: gpu,
            _pinned_allocator: pinned,
            session,
            copies,
            gpu_id: cfg.gpu_id,
            rows,
        })
    }

    fn run<R>(
        &mut self,
        inputs: [&[T]; N],
        rows: usize,
        need_policy: bool,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
        #[cfg(feature = "inference-diagnostics")] timer: &mut ForwardTimer<'_>,
    ) -> Result<R> {
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::InputBind);
        inference_try!(timer, self.copies.activate(self.gpu_id));
        for (input, buffer) in inputs.into_iter().zip(&mut self.inputs) {
            let (_, staged) =
                inference_try!(timer, buffer.staged.try_extract_tensor_mut().map_err(ort_err));
            staged.copy_from_slice(input);
            inference_try!(timer, self.copies.upload(&buffer.staged, &mut buffer.device));
        }
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::RunBinding);
        let outputs =
            inference_try!(timer, self.session.run_binding(&self.binding).map_err(ort_err));
        inference_try!(timer, self.binding.synchronize_outputs().map_err(ort_err));
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::OutputValidationCopy);
        let value = inference_try!(
            timer,
            outputs["output_value"].downcast_ref::<TensorValueType<f32>>().map_err(ort_err)
        );
        inference_try!(timer, self.copies.download(&value, &mut self.value));
        let (_, values) =
            inference_try!(timer, self.value.try_extract_tensor::<f32>().map_err(ort_err));
        let values = &values[..rows];
        inference_ensure!(
            timer,
            values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "invalid expected score"
        );
        let policy = if need_policy {
            let policy = inference_try!(
                timer,
                outputs["output_policy"].downcast_ref::<TensorValueType<f32>>().map_err(ort_err)
            );
            inference_try!(timer, self.copies.download(&policy, &mut self.policy));
            let (_, policy) =
                inference_try!(timer, self.policy.try_extract_tensor::<f32>().map_err(ort_err));
            let policy = &policy[..rows * MAX_MOVE_LABEL_NUM];
            inference_ensure!(timer, policy_logits_are_finite(policy), "non-finite policy logits");
            Some(policy)
        } else {
            None
        };
        let result = consume(values, policy);
        #[cfg(feature = "inference-diagnostics")]
        timer.finish();
        Ok(result)
    }
}

fn pad_basic_plane<'a>(output: &'a mut [f32], real: &[f32], width: usize) -> &'a [f32] {
    output[..real.len()].copy_from_slice(real);
    pad_rows(output, real.len() / width, output.len() / width, width)
}

fn padded_tokens<T: Copy>(tokens: &mut [T], rows: usize, minimum: usize, width: usize) -> &[T] {
    pad_rows(tokens, rows, rows.max(minimum), width)
}

fn pad_rows<T: Copy>(storage: &mut [T], rows: usize, execution_rows: usize, width: usize) -> &[T] {
    let execution = &mut storage[..execution_rows * width];
    let (real, extra) = execution.split_at_mut(rows * width);
    for row in extra.chunks_exact_mut(width) {
        row.copy_from_slice(&real[..width]);
    }
    execution
}

impl TokenEvaluator {
    fn new(
        session: EvaluatorSession,
        cfg: &OnnxConfig,
        options: &ModelOptions,
        format: InputFormat,
        min_batch: usize,
        cuda_graph: bool,
    ) -> Result<Self> {
        validate_model(&session.inner, cfg.batch_size, format)?;
        let width =
            format.token_row_len().ok_or_else(|| anyhow::anyhow!("token format required"))?;
        fn buffers<T: TokenElement>(
            cfg: &OnnxConfig,
            options: &ModelOptions,
            format: InputFormat,
            width: usize,
            cache_dir: Option<&Path>,
            cuda_graph: bool,
        ) -> Result<TokenBuffers<T>> {
            let graph = if cuda_graph {
                Some(Box::new(FixedGraph::new(
                    cfg,
                    options,
                    (format, BasicInputType::Float),
                    cache_dir,
                    ["tokens"],
                    [[cfg.batch_size, width]],
                )?))
            } else {
                None
            };
            Ok(TokenBuffers {
                rows: zeroed_rows(cfg.batch_size, width)?,
                graph,
            })
        }
        let cache_dir = session.cache_dir.clone();
        let io = match format {
            InputFormat::StmTokensV1 => TokenIo::Wide(buffers(
                cfg,
                options,
                format,
                width,
                cache_dir.as_deref(),
                cuda_graph,
            )?),
            _ => TokenIo::Narrow(buffers(
                cfg,
                options,
                format,
                width,
                cache_dir.as_deref(),
                cuda_graph,
            )?),
        };
        Ok(Self {
            session,
            io,
            format,
            width,
            batch_size: cfg.batch_size,
            min_batch,
            #[cfg(feature = "inference-diagnostics")]
            timings: crate::InferenceTimings::default(),
        })
    }

    fn run(
        &mut self,
        positions: &[Position],
        values_out: &mut [f32],
        policy_out: &mut [f32],
    ) -> Result<()> {
        let n = positions.len();
        anyhow::ensure!(n <= self.batch_size, "positions exceed batch_size");
        anyhow::ensure!(
            values_out.len() == n && policy_out.len() == n * MAX_MOVE_LABEL_NUM,
            "incorrect output buffers"
        );
        if n == 0 {
            return Ok(());
        }
        let (format, width) = (self.format, self.width);
        with_token_io!(&mut self.io, buffers => {
            for (position, output) in positions.iter().zip(buffers.rows.chunks_exact_mut(width)) {
                TokenElement::encode(position, format, output)?;
            }
        });
        self.run_inputs(n, values_out, Some(policy_out))
    }

    fn run_iter<'a>(
        &mut self,
        positions: impl IndexedParallelIterator<Item = &'a Position>,
        values_out: &mut [f32],
        policy_out: Option<&mut [f32]>,
    ) -> Result<()> {
        let n = positions.len();
        anyhow::ensure!(n <= self.batch_size, "positions exceed batch_size");
        anyhow::ensure!(
            values_out.len() == n
                && policy_out.as_ref().is_none_or(|policy| policy.len() == n * MAX_MOVE_LABEL_NUM),
            "incorrect output buffers"
        );
        if n == 0 {
            return Ok(());
        }
        let format = self.format;
        with_token_io!(&mut self.io, buffers => {
            encode_token_inputs(positions, format, &mut buffers.rows)?
        });
        self.run_inputs(n, values_out, policy_out)
    }

    fn copy_rows(&mut self, format: InputFormat, rows: &[u8]) -> Result<()> {
        anyhow::ensure!(format == self.format, "token evaluator input format mismatch");
        with_token_io!(&mut self.io, buffers => {
            for (slot, &byte) in buffers.rows.iter_mut().zip(rows) {
                *slot = TokenElement::from_byte(byte);
            }
        });
        Ok(())
    }

    fn run_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        let rows = input
            .token_rows()
            .ok_or_else(|| anyhow::anyhow!("token evaluator requires token encoded batch"))?;
        validate_batch_outputs(input.len(), self.batch_size, values, policies)?;
        if input.is_empty() {
            return Ok(());
        }
        self.copy_rows(input.format(), rows)?;
        self.run_inputs(input.len(), values, Some(policies))
    }

    fn run_encoded(&mut self, input: EncodedInput<'_>, logits: &mut [f32]) -> Result<f32> {
        anyhow::ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let row = input
            .token_row()
            .ok_or_else(|| anyhow::anyhow!("token evaluator requires token encoded inputs"))?;
        self.copy_rows(input.format(), row)?;
        let mut values = [0.0];
        self.run_inputs(1, &mut values, Some(logits))?;
        Ok(values[0])
    }

    fn run_inputs(
        &mut self,
        rows: usize,
        values_out: &mut [f32],
        policy_out: Option<&mut [f32]>,
    ) -> Result<()> {
        let (width, min_batch) = (self.width, self.min_batch);
        let session = &mut self.session;
        #[cfg(feature = "inference-diagnostics")]
        let timings = &mut self.timings;
        with_token_io!(&mut self.io, buffers => run_token_rows(
            session,
            buffers,
            (rows, width, min_batch),
            values_out,
            policy_out,
            #[cfg(feature = "inference-diagnostics")]
            timings,
        ))
    }
}

fn run_token_rows<T: TokenElement>(
    session: &mut EvaluatorSession,
    buffers: &mut TokenBuffers<T>,
    (rows, width, min_batch): (usize, usize, usize),
    values_out: &mut [f32],
    policy_out: Option<&mut [f32]>,
    #[cfg(feature = "inference-diagnostics")] timings: &mut crate::InferenceTimings,
) -> Result<()> {
    let tokens = padded_tokens(&mut buffers.rows, rows, min_batch, width);
    let n = tokens.len() / width;
    // ORT resource より先に宣言し、逆順の Drop で解放時間も記録する。
    #[cfg(feature = "inference-diagnostics")]
    let mut timer = ForwardTimer::new(timings, rows);
    if let Some(graph) = &mut buffers.graph
        && n == graph.rows
    {
        return graph.run(
            [tokens],
            rows,
            policy_out.is_some(),
            |values, policy| {
                if let Some(output) = policy_out {
                    output.copy_from_slice(policy.expect("requested policy"));
                }
                values_out.copy_from_slice(values);
            },
            #[cfg(feature = "inference-diagnostics")]
            &mut timer,
        );
    }
    let tokens = inference_try!(
        timer,
        TensorRef::<T>::from_array_view(([n, width], tokens)).map_err(ort_err)
    );
    #[cfg(feature = "inference-diagnostics")]
    timer.advance(InferenceStage::BindingSetup);
    let memory = inference_try!(timer, session.output_memory());
    let mut binding = inference_try!(timer, session.inner.create_binding().map_err(ort_err));
    #[cfg(feature = "inference-diagnostics")]
    timer.advance(InferenceStage::InputBind);
    inference_try!(timer, binding.bind_input("tokens", &tokens).map_err(ort_err));
    #[cfg(feature = "inference-diagnostics")]
    timer.advance(InferenceStage::OutputBind);
    inference_try!(timer, binding.bind_output_to_device("output_policy", &memory).map_err(ort_err));
    inference_try!(timer, binding.bind_output_to_device("output_value", &memory).map_err(ort_err));
    #[cfg(feature = "inference-diagnostics")]
    timer.advance(InferenceStage::RunBinding);
    let outputs = inference_try!(timer, session.inner.run_binding(&binding).map_err(ort_err));
    #[cfg(feature = "inference-diagnostics")]
    timer.advance(InferenceStage::OutputValidationCopy);
    let policy = if policy_out.is_some() {
        let (shape, policy) = inference_try!(
            timer,
            outputs["output_policy"].try_extract_tensor::<f32>().map_err(ort_err)
        );
        inference_ensure!(
            timer,
            shape.as_ref() == [n as i64, MAX_MOVE_LABEL_NUM as i64],
            "incorrect policy output shape"
        );
        let policy = &policy[..rows * MAX_MOVE_LABEL_NUM];
        inference_ensure!(timer, policy_logits_are_finite(policy), "non-finite policy logits");
        Some(policy)
    } else {
        None
    };
    let (shape, values) =
        inference_try!(timer, outputs["output_value"].try_extract_tensor::<f32>().map_err(ort_err));
    inference_ensure!(timer, shape.as_ref() == [n as i64, 1], "incorrect value output shape");
    let values = &values[..rows];
    inference_ensure!(
        timer,
        values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
        "invalid expected score"
    );
    inference_ensure!(
        timer,
        policy_out.is_some() == policy.is_some(),
        "policy output request mismatch"
    );
    if let (Some(output), Some(policy)) = (policy_out, policy) {
        output.copy_from_slice(policy);
    }
    values_out.copy_from_slice(values);
    #[cfg(feature = "inference-diagnostics")]
    timer.finish();
    Ok(())
}

impl crate::Evaluator for ModelEvaluator {
    #[cfg(feature = "inference-diagnostics")]
    fn inference_timings(&self) -> Option<crate::InferenceTimings> {
        Some(match self {
            Self::Basic(evaluator) => evaluator.timings,
            Self::Tokens(evaluator) => evaluator.timings,
        })
    }

    fn input_format(&self) -> Option<crate::InputFormat> {
        Some(match self {
            Self::Basic(_) => crate::InputFormat::Basic,
            Self::Tokens(evaluator) => evaluator.format,
        })
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(match self {
            Self::Basic(e) => e.batch_size,
            Self::Tokens(e) => e.batch_size,
        })
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        match self {
            Self::Basic(e) => crate::Evaluator::evaluate_encoded_batch(e, input, values, policies),
            Self::Tokens(e) => e.run_encoded_batch(input, values, policies),
        }
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        match self {
            Self::Basic(evaluator) => crate::Evaluator::evaluate(evaluator, position, logits),
            Self::Tokens(evaluator) => {
                let mut values = [0.0];
                evaluator.run(std::slice::from_ref(position), &mut values, logits)?;
                Ok(values[0])
            }
        }
    }

    fn evaluate_encoded(
        &mut self,
        input: EncodedInput<'_>,
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        match self {
            Self::Basic(evaluator) => crate::Evaluator::evaluate_encoded(evaluator, input, logits),
            Self::Tokens(evaluator) => evaluator.run_encoded(input, logits).map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_padding_preserves_rows_and_distinguishes_graph_width() -> Result<()> {
        let mut options = ModelOptions::default();
        for (minimum, pad_to_graph, graph, expected) in [
            (1, false, false, 1),
            (1, false, true, 1),
            (4, false, true, 4),
            (4, true, true, 8),
        ] {
            options.min_batch = minimum;
            options.pad_to_graph = pad_to_graph;
            let minimum = options.execution_minimum(8, graph)?;
            assert_eq!(minimum, expected);
            for rows in [1usize, 2, 3, 4, 7, 8] {
                let width = crate::tokens::TOKEN_COUNT;
                let original: Vec<_> = (0..8 * width).map(|i| i as i64).collect();
                let mut storage = original.clone();
                let tokens = padded_tokens(&mut storage, rows, minimum, width);
                assert_eq!(tokens.len(), rows.max(expected) * width);
                assert_eq!(tokens[..rows * width], original[..rows * width]);
                for extra in tokens[rows * width..].chunks_exact(width) {
                    assert_eq!(extra, &original[..width]);
                }
                assert_eq!(
                    storage[rows.max(expected) * width..],
                    original[rows.max(expected) * width..]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn basic_padding_uses_the_execution_width_for_both_input_planes() -> Result<()> {
        for (minimum, pad_to_graph, graph, expected) in
            [(1, false, true, 1), (4, false, true, 4), (4, true, true, 8)]
        {
            let options = ModelOptions {
                min_batch: minimum,
                pad_to_graph,
                ..ModelOptions::default()
            };
            let minimum = options.execution_minimum(8, graph)?;
            assert_eq!(minimum, expected);
            for rows in [1, 2, 4, 7, 8] {
                let n = rows.max(minimum);
                for width in [FEATURES1_SIZE, FEATURES2_SIZE] {
                    let real = [vec![1.0; width], vec![2.0; (rows - 1) * width]].concat();
                    let mut scratch = vec![0.0; n * width];
                    let padded = pad_basic_plane(&mut scratch, &real, width);
                    assert_eq!(&padded[..real.len()], real);
                    assert_eq!(padded.len(), n * width);
                    assert!(padded[real.len()..].iter().all(|&x| x == 1.0));
                }
                for width in [FEATURES1_SIZE, INPUT2_CHANNELS] {
                    let mut bytes = vec![2_u8; 8 * width];
                    bytes[..width].fill(1);
                    let padded = pad_rows(&mut bytes, rows, n, width);
                    assert!(padded[width..rows * width].iter().all(|&x| x == 2));
                    assert!(padded[rows * width..].iter().all(|&x| x == 1));
                    assert_eq!(padded.len(), n * width);
                    assert!(bytes[n * width..].iter().all(|&x| x == 2));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn graph_options_validate_padding_and_exclude_batch_profiles() {
        let mut cfg = OnnxConfig {
            model_path: PathBuf::from("unused.onnx"),
            batch_size: 8,
            gpu_id: 0,
            use_tensorrt: true,
            tensorrt_cache: None,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::default(),
        };
        let mut options = ModelOptions {
            min_batch: 4,
            pad_to_graph: true,
            ..ModelOptions::default()
        };
        assert_eq!(
            options.validate_execution(&cfg, false).unwrap_err().to_string(),
            "TensorRTPadToGraph requires TensorRTGraph"
        );
        if cfg!(any(target_os = "linux", windows)) {
            assert!(options.validate_execution(&cfg, true).is_ok());
        }
        cfg.tensorrt_batch_profiles = vec![4];
        assert_eq!(
            options.validate_execution(&cfg, true).unwrap_err().to_string(),
            "TensorRTBatchProfiles is incompatible with TensorRTGraph"
        );
        options.pad_to_graph = false;
        assert!(options.validate_execution(&cfg, false).is_ok());
    }

    #[test]
    #[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
    fn cpu_token_padding_returns_only_real_policy_and_value_rows() -> Result<()> {
        let config = OnnxConfig {
            model_path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/token-column.onnx"),
            batch_size: 8,
            gpu_id: -1,
            use_tensorrt: false,
            tensorrt_cache: None,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::default(),
        };
        let mut positions = Vec::new();
        let mut expected = Vec::new();
        for piece in ["p", "l", "n", "s", "g", "b", "r", "k"] {
            let mut pos = Position::new();
            let board = if piece == "k" {
                "8k".to_owned()
            } else {
                format!("4k3{piece}")
            };
            pos.set_sfen(&format!("{board}/9/9/9/9/9/9/9/4K4 b - 1"))?;
            expected.push(f32::from(crate::tokens::encode(&pos)?[0]));
            positions.push(pos);
        }
        assert_ne!(expected[0], expected[1]);
        for min_batch in [1, 4, 8] {
            let mut evaluator = ModelEvaluator::with_options(
                &config,
                &ModelOptions {
                    min_batch,
                    ..ModelOptions::default()
                },
            )?;
            for rows in [0, 1, 2, 3, 7, 8] {
                #[cfg(feature = "inference-diagnostics")]
                let before = crate::Evaluator::inference_timings(&evaluator).unwrap();
                let mut values = Vec::new();
                let mut policies = Vec::new();
                evaluator.evaluate_with_policy(&positions[..rows], &mut values, &mut policies)?;
                let scores: Vec<_> = expected[..rows].iter().map(|token| token / 32.0).collect();
                assert_eq!(values, scores);
                assert_eq!(evaluator.evaluate_values(&positions[..rows])?, scores);
                assert_eq!(policies.len(), rows * MAX_MOVE_LABEL_NUM);
                for (row, score) in
                    policies.as_chunks::<MAX_MOVE_LABEL_NUM>().0.iter().zip(&expected)
                {
                    assert!(row.iter().all(|x| x == score));
                }
                let mut batch = crate::InputBatchBuffer::new(InputFormat::StmTokensV1, 8)?;
                for position in &positions[..rows] {
                    batch.push(position)?;
                }
                let mut encoded_values = vec![f32::NAN; rows];
                let mut encoded_policy = vec![f32::NAN; policies.len()];
                crate::Evaluator::evaluate_encoded_batch(
                    &mut evaluator,
                    batch.view(),
                    &mut encoded_values,
                    &mut encoded_policy,
                )?;
                assert_eq!(encoded_values, values);
                assert_eq!(encoded_policy, policies);
                #[cfg(feature = "inference-diagnostics")]
                assert_eq!(
                    crate::Evaluator::inference_timings(&evaluator).unwrap().positions
                        - before.positions,
                    3 * rows as u64
                );
            }
        }
        Ok(())
    }

    #[test]
    fn policy_finite_scan_accepts_ieee_finite_values_at_vector_boundaries() {
        assert!(policy_logits_are_finite(&[]));
        let finite = [
            0.0,
            -0.0,
            f32::MAX,
            f32::MIN,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::from_bits(0x8000_0001),
            1.0,
            -1.0,
        ];
        for length in [
            1,
            7,
            8,
            9,
            31,
            32,
            33,
            MAX_MOVE_LABEL_NUM,
            MAX_MOVE_LABEL_NUM * 128,
        ] {
            for shift in 0..finite.len() {
                let values: Vec<_> =
                    (0..length).map(|index| finite[(index + shift) % finite.len()]).collect();
                assert!(policy_logits_are_finite(&values));
            }
        }
    }

    #[test]
    fn policy_finite_scan_rejects_infinities_and_nan_payloads_in_every_lane() {
        for invalid in [
            0x7f80_0000,
            0xff80_0000,
            0x7f80_0001,
            0xff80_0001,
            0x7fc0_0000,
            0xffc0_0000,
            0x7fff_ffff,
            0xffff_ffff,
        ] {
            for length in [
                1,
                7,
                8,
                9,
                31,
                32,
                33,
                MAX_MOVE_LABEL_NUM,
                MAX_MOVE_LABEL_NUM * 128,
            ] {
                let mut values = vec![1.0; length];
                for index in (0..length.min(64)).chain([length / 2, length - 1]) {
                    values[index] = f32::from_bits(invalid);
                    assert!(!policy_logits_are_finite(&values));
                    values[index] = 1.0;
                }
            }
        }
    }

    #[test]
    fn policy_finite_scan_matches_exponent_bits_on_long_random_inputs() {
        let mut state = 0x5a17_c9e3u32;
        for _ in 0..4 {
            let mut values: Vec<_> = (0..MAX_MOVE_LABEL_NUM * 128)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f32::from_bits(state)
                })
                .collect();
            let expected = values
                .iter()
                .fold(true, |valid, value| valid & (value.to_bits() & 0x7f80_0000 != 0x7f80_0000));
            assert_eq!(policy_logits_are_finite(&values), expected);
            for value in &mut values {
                *value = f32::from_bits(value.to_bits() & 0xfeff_ffff);
            }
            assert!(policy_logits_are_finite(&values));
        }
    }

    #[test]
    fn parallel_token_inputs_preserve_noncontiguous_order_and_unused_capacity() -> Result<()> {
        let positions: Vec<_> = [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "4k4/9/9/9/9/9/9/9/4K4 w 2r2b4g4s4n4l18p 1",
            "4k4/9/9/9/9/9/9/9/4K4 b 8P 37",
        ]
        .iter()
        .map(|sfen| {
            let mut pos = Position::new();
            pos.set_sfen(sfen)?;
            Ok(pos)
        })
        .collect::<Result<_>>()?;
        let order = [2, 0, 1, 2];
        let mut packed = vec![-1; 5 * crate::tokens::TOKEN_COUNT];
        let capacity = packed.capacity();
        encode_token_inputs(
            order.par_iter().map(|&index| &positions[index]),
            InputFormat::StmTokensV1,
            &mut packed,
        )?;
        for (row, &index) in order.iter().enumerate() {
            let expected = crate::tokens::encode(&positions[index])?.map(i64::from);
            assert_eq!(
                &packed[row * crate::tokens::TOKEN_COUNT..(row + 1) * crate::tokens::TOKEN_COUNT],
                &expected
            );
        }
        assert!(packed[4 * crate::tokens::TOKEN_COUNT..].iter().all(|&v| v == -1));
        let untouched = packed[crate::tokens::TOKEN_COUNT..].to_vec();
        encode_token_inputs(positions[..1].par_iter(), InputFormat::StmTokensV1, &mut packed)?;
        assert_eq!(&packed[crate::tokens::TOKEN_COUNT..], untouched);
        encode_token_inputs(positions[..0].par_iter(), InputFormat::StmTokensV1, &mut packed)?;
        assert_eq!(packed.capacity(), capacity);
        let mut short = [-1i64; crate::tokens::TOKEN_COUNT];
        assert!(
            encode_token_inputs(positions.par_iter(), InputFormat::StmTokensV1, &mut short)
                .is_err()
        );
        assert!(short.iter().all(|&v| v == -1));
        Ok(())
    }

    #[test]
    fn token_policy_append_preserves_prefix_order_capacity_and_rolls_back_failures() -> Result<()> {
        let mut values = Vec::with_capacity(8);
        let mut policy = Vec::with_capacity(8 * MAX_MOVE_LABEL_NUM);
        values.push(17.0);
        policy.push(19.0);
        let capacities = (values.capacity(), policy.capacity());
        append_token_outputs(2, &mut values, &mut policy, |values, policy| {
            values.copy_from_slice(&[0.25, 0.75]);
            policy[..MAX_MOVE_LABEL_NUM].fill(2.0);
            policy[MAX_MOVE_LABEL_NUM..].fill(3.0);
            Ok(())
        })?;
        assert_eq!(values, [17.0, 0.25, 0.75]);
        assert_eq!(policy[0], 19.0);
        assert!(policy[1..1 + MAX_MOVE_LABEL_NUM].iter().all(|&value| value == 2.0));
        assert!(policy[1 + MAX_MOVE_LABEL_NUM..].iter().all(|&value| value == 3.0));
        let previous_values = values.clone();
        let previous_policy = policy.clone();
        assert!(
            append_token_outputs(2, &mut values, &mut policy, |values, policy| {
                values.fill(5.0);
                policy.fill(7.0);
                anyhow::bail!("inference failed")
            })
            .is_err()
        );
        assert_eq!(values, previous_values);
        assert_eq!(policy, previous_policy);
        assert_eq!((values.capacity(), policy.capacity()), capacities);
        append_token_outputs(0, &mut values, &mut policy, |values, policy| {
            assert!(values.is_empty() && policy.is_empty());
            Ok(())
        })?;
        assert!(
            append_token_outputs(usize::MAX, &mut values, &mut policy, |_, _| unreachable!())
                .is_err()
        );
        assert_eq!(values, previous_values);
        assert_eq!(policy, previous_policy);
        Ok(())
    }

    #[cfg(feature = "inference-diagnostics")]
    fn recorded_result(
        totals: &mut crate::InferenceTimings,
        ensure_valid: bool,
        operation_valid: bool,
    ) -> anyhow::Result<()> {
        let mut timer = crate::diagnostics::ForwardTimer::new(totals, 2);
        timer.advance(crate::InferenceStage::BindingSetup);
        inference_ensure!(timer, ensure_valid, "expected validation error");
        let operation: anyhow::Result<()> = if operation_valid {
            Ok(())
        } else {
            Err(anyhow::anyhow!("expected operation error"))
        };
        inference_try!(timer, operation);
        timer.finish();
        Ok(())
    }

    #[cfg(feature = "inference-diagnostics")]
    #[test]
    fn result_errors_and_ensure_errors_finish_their_phase_and_cleanup() {
        for (ensure_valid, operation_valid, failures) in
            [(false, true, 1), (true, false, 1), (true, true, 0)]
        {
            let mut totals = crate::InferenceTimings::default();
            assert_eq!(
                recorded_result(&mut totals, ensure_valid, operation_valid).is_err(),
                failures == 1
            );
            assert_eq!(totals.forward_calls, 1);
            assert_eq!(totals.forward_failures, failures);
            assert_eq!(totals.positions, 2);
            assert_eq!(
                totals.stages[crate::InferenceStage::BindingSetup as usize].errors,
                failures
            );
            assert_eq!(totals.stages[crate::InferenceStage::Cleanup as usize].calls, 1);
        }
    }

    #[test]
    fn missing_runtime_message_matches_provider() {
        let message = |provider| ensure_ort_dylib(0, provider, None).unwrap_err().to_string();
        assert_eq!(
            message(GpuProvider::DirectMl),
            "ORT_DYLIB_PATH environment variable is not set.\nDirectML inference requires a DirectML-enabled onnxruntime.dll.\nSet ORT_DYLIB_PATH to the path of that DLL."
        );
        assert_eq!(
            message(GpuProvider::Cuda),
            "ORT_DYLIB_PATH environment variable is not set.\nGPU inference requires a GPU-enabled ONNX Runtime (onnxruntime-linux-x64-gpu-*).\nDownload from: https://github.com/microsoft/onnxruntime/releases\nExample:\n  ORT_DYLIB_PATH=/path/to/libonnxruntime.so ..."
        );
    }

    fn cache_key<'a>() -> EngineCacheKey<'a> {
        EngineCacheKey {
            model_stem: "net v1",
            model_hash: 0x1234,
            gpu_name: "NVIDIA GeForce RTX 3080 Ti",
            batch_size: 16,
            input_format: InputFormat::StmTokensV1,
            options: TensorRtOptions::default(),
            workspace_bytes: None,
            runtime_build: "ORT Build Info: git-branch=rel-1.24.2",
        }
    }

    #[test]
    fn engine_cache_name_separates_every_build_condition() {
        let base = engine_cache_name(&cache_key());
        assert_eq!(
            base,
            format!(
                "net_v1-0000000000001234.NVIDIA_GeForce_RTX_3080_Ti-{:016x}.batch16.stm-tokens-v1.fp16.optimization-level2.onnxruntime-{:016x}",
                fnv1a(FNV_OFFSET, cache_key().gpu_name.as_bytes()),
                fnv1a(FNV_OFFSET, b"ORT Build Info: git-branch=rel-1.24.2")
            )
        );
        assert_eq!(base, engine_cache_name(&cache_key()));
        let variants = [
            EngineCacheKey {
                model_hash: 0x1235,
                ..cache_key()
            },
            EngineCacheKey {
                gpu_name: "NVIDIA GeForce RTX 2070 SUPER",
                ..cache_key()
            },
            EngineCacheKey {
                batch_size: 8,
                ..cache_key()
            },
            EngineCacheKey {
                input_format: InputFormat::Basic,
                ..cache_key()
            },
            EngineCacheKey {
                runtime_build: "ORT Build Info: git-branch=rel-1.24.1",
                ..cache_key()
            },
            EngineCacheKey {
                options: TensorRtOptions {
                    layer_norm_fp32: true,
                    ..Default::default()
                },
                ..cache_key()
            },
            EngineCacheKey {
                workspace_bytes: Some(512 << 20),
                ..cache_key()
            },
        ];
        assert!(
            engine_cache_name(&variants[5]).contains(".fp16-layer-norm-fp32.optimization-level2.")
        );
        let mut names: Vec<_> = variants.iter().map(engine_cache_name).collect();
        names.push(base);
        for name in &names {
            assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 8);
    }

    #[test]
    fn long_cache_labels_fit_one_component_and_hash_the_full_input() {
        let stem = "x".repeat(200);
        let gpu = "n".repeat(255);
        let name = |model_stem| {
            engine_cache_name(&EngineCacheKey {
                model_stem,
                gpu_name: &gpu,
                batch_size: usize::MAX,
                options: TensorRtOptions {
                    layer_norm_fp32: true,
                    timing_cache: true,
                    context_memory_sharing: true,
                    cache_per_configuration: true,
                },
                ..cache_key()
            })
        };
        let other = format!("{stem}y");
        assert!(name(&stem).len() <= 255);
        assert_ne!(name(&stem), name(&other));
    }

    #[test]
    fn engine_cache_directory_follows_model_content_and_stays_flat_by_default() -> Result<()> {
        let directory = std::env::temp_dir()
            .join(format!("rshogi-dl-engine-cache-name-{}", std::process::id()));
        std::fs::create_dir_all(&directory)?;
        let model = directory.join("model.onnx");
        let mut hashes = Vec::new();
        for content in [&b"first"[..], b"second", b"first"] {
            std::fs::write(&model, content)?;
            hashes.push(file_hash(&model)?);
        }
        assert_eq!(hashes[0], fnv1a(FNV_OFFSET, b"first"));
        assert_eq!(hashes[0], hashes[2]);
        assert_ne!(hashes[0], hashes[1]);

        let mut config = OnnxConfig {
            model_path: model,
            gpu_id: 0,
            use_tensorrt: true,
            tensorrt_cache: None,
            batch_size: 4,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::default(),
        };
        assert!(!config.tensorrt.cache_per_configuration);
        let format = InputFormat::StmTokensV1;
        let unused = || -> Result<(String, &'static str)> { anyhow::bail!("must not be queried") };
        assert_eq!(engine_cache_dir(&config, format, None, unused)?, None);
        config.tensorrt_cache = Some("engines".into());
        assert_eq!(engine_cache_dir(&config, format, None, unused)?, Some("engines".into()));
        assert_eq!(tensorrt_engine_cache_dir(&config, format, None)?, Some("engines".into()));
        assert_eq!(
            tensorrt_engine_cache_dir(&config, format, Some(1 << 20))?,
            Some(Path::new("engines").join("workspace-1048576"))
        );
        config.tensorrt.layer_norm_fp32 = true;
        assert_eq!(
            engine_cache_dir(&config, format, None, unused)?,
            Some(Path::new("engines").join("layer-norm-fp32"))
        );
        config.tensorrt.layer_norm_fp32 = false;

        config.tensorrt.cache_per_configuration = true;
        let environment = || Ok(("Test GPU".to_string(), "build"));
        let expected = engine_cache_name(&EngineCacheKey {
            model_stem: "model",
            model_hash: hashes[0],
            gpu_name: "Test GPU",
            batch_size: 4,
            input_format: format,
            options: TensorRtOptions::default(),
            workspace_bytes: None,
            runtime_build: "build",
        });
        for per_configuration in [false, true] {
            let mut paths = std::collections::HashSet::new();
            for timing_cache in [false, true] {
                for context_memory_sharing in [false, true] {
                    for layer_norm_fp32 in [false, true] {
                        config.tensorrt = TensorRtOptions {
                            cache_per_configuration: per_configuration,
                            timing_cache,
                            context_memory_sharing,
                            layer_norm_fp32,
                        };
                        for workspace_bytes in [None, Some(512 << 20), Some(1024 << 20)] {
                            let path =
                                engine_cache_dir(&config, format, workspace_bytes, environment)?
                                    .unwrap();
                            assert!(paths.insert(path.join("model.engine")));
                        }
                        assert_eq!(
                            timing_cache_dir(&config)?,
                            timing_cache.then_some(Path::new("engines"))
                        );
                    }
                }
            }
        }
        config.tensorrt = TensorRtOptions {
            cache_per_configuration: true,
            ..Default::default()
        };
        for per_configuration in [false, true] {
            config.tensorrt.cache_per_configuration = per_configuration;
            let mut paths = std::collections::HashSet::new();
            for bounds in [vec![], vec![1, 2], vec![1, 3], vec![2]] {
                config.tensorrt_batch_profiles = bounds;
                assert!(paths.insert(engine_cache_dir(
                    &config,
                    InputFormat::Basic,
                    None,
                    environment
                )?));
            }
            let path = engine_cache_dir(&config, InputFormat::Basic, None, environment)?;
            config.batch_size += 1;
            assert_ne!(path, engine_cache_dir(&config, InputFormat::Basic, None, environment)?);
            config.batch_size -= 1;
        }
        config.tensorrt_batch_profiles.clear();
        let first = engine_cache_dir(&config, format, None, environment);
        std::fs::write(&config.model_path, b"second")?;
        let second = engine_cache_dir(&config, format, None, environment);
        std::fs::remove_dir_all(&directory)?;
        assert_eq!(first?, Some(Path::new("engines").join(&expected)));
        assert_ne!(second?, Some(Path::new("engines").join(&expected)));
        assert!(engine_cache_dir(&config, format, None, environment).is_err());
        assert!(engine_cache_dir(&config, format, None, unused).is_err());
        config.tensorrt_cache = None;
        assert_eq!(
            engine_cache_dir(&config, format, None, environment).unwrap_err().to_string(),
            "per-configuration TensorRT cache requires a cache directory"
        );
        Ok(())
    }

    #[test]
    fn sanitized_gpu_labels_keep_distinct_cache_names() {
        let name = |gpu_name| {
            engine_cache_name(&EngineCacheKey {
                gpu_name,
                ..cache_key()
            })
        };
        assert_ne!(name("GPU A/B"), name("GPU A_B"));
    }

    #[test]
    fn timing_cache_is_off_by_default_and_needs_the_shared_cache_root() -> Result<()> {
        let mut config = OnnxConfig {
            model_path: "model.onnx".into(),
            gpu_id: 0,
            use_tensorrt: true,
            tensorrt_cache: Some("engines".into()),
            batch_size: 4,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::default(),
        };
        assert!(!config.tensorrt.timing_cache && !config.tensorrt.context_memory_sharing);
        assert_eq!(timing_cache_dir(&config)?, None);
        config.tensorrt.timing_cache = true;
        config.tensorrt.cache_per_configuration = true;
        assert_eq!(timing_cache_dir(&config)?, Some(Path::new("engines")));
        config.tensorrt_cache = None;
        assert_eq!(
            timing_cache_dir(&config).unwrap_err().to_string(),
            "TensorRT timing cache requires a cache directory"
        );
        Ok(())
    }

    #[test]
    fn intra_thread_count_is_validated_before_the_runtime_is_loaded() {
        for (threads, valid) in [
            (0, false),
            (1, true),
            (MAX_INTRA_THREADS, true),
            (257, false),
        ] {
            let config = OnnxConfig {
                model_path: "missing.onnx".into(),
                gpu_id: -1,
                use_tensorrt: false,
                tensorrt_cache: None,
                batch_size: 1,
                tensorrt_batch_profiles: Vec::new(),
                tensorrt: TensorRtOptions::default(),
                intra_threads: threads,
                gpu_provider: GpuProvider::default(),
            };
            let error = match create_session(
                &config,
                &ModelOptions::default(),
                (InputFormat::Basic, BasicInputType::Float),
                1..=config.batch_size,
                false,
                |cfg, format| tensorrt_engine_cache_dir(cfg, format, None),
            ) {
                Ok(_) => panic!("a missing model must not load"),
                Err(error) => error.to_string(),
            };
            assert_eq!(!error.contains("intra_threads"), valid, "{error}");
        }
    }

    #[test]
    fn directml_is_opt_in_and_rejects_tensorrt_before_the_runtime_is_loaded() {
        assert_eq!(GpuProvider::default(), GpuProvider::Cuda);
        let mut config = OnnxConfig {
            model_path: "missing.onnx".into(),
            gpu_id: 0,
            use_tensorrt: true,
            tensorrt_cache: None,
            batch_size: 1,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: TensorRtOptions::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::DirectMl,
        };
        let message = |config: &OnnxConfig| match create_session(
            config,
            &ModelOptions::default(),
            (InputFormat::StmTokensV1, BasicInputType::Float),
            1..=config.batch_size,
            false,
            |cfg, format| tensorrt_engine_cache_dir(cfg, format, None),
        ) {
            Ok(_) => panic!("a missing model must not load"),
            Err(error) => error.to_string(),
        };
        assert_eq!(message(&config), "TensorRT requires the CUDA provider");
        config.use_tensorrt = false;
        assert_eq!(message(&config) == "DirectML requires Windows", !cfg!(windows));
        config.gpu_id = -1;
        config.use_tensorrt = true;
        assert!(!message(&config).contains("CUDA provider"), "CPU ignores the GPU provider");
    }

    #[test]
    fn model_options_preserve_runtime_precision_by_default() {
        let options = ModelOptions::default();
        assert!(options.cuda_tf32);
        assert!(options.profiling.is_none());
    }

    #[test]
    fn mixed_basic_input_types_report_both_inputs() {
        use ort::value::TensorElementType::{Float32, Uint8};

        let error =
            classify_basic_input_type([("input1_u8", Some(Uint8)), ("input2_u8", Some(Float32))])
                .unwrap_err()
                .to_string();
        assert!(error.contains("input1_u8 expected u8, got u8"), "{error}");
        assert!(error.contains("input2_u8 expected u8, got f32"), "{error}");
    }

    #[test]
    fn u8_basic_inputs_select_the_packed_path_by_name() -> Result<()> {
        use ort::value::TensorElementType::{Float32, Uint8};

        let classify = |names: [&'static str; 2]| {
            classify_basic_input_type(names.map(|name| (name, Some(Uint8))))
        };
        assert_eq!(classify(["input1_u8", "input2_u8"])?, BasicInputType::Byte);
        assert_eq!(classify(["input1_packed", "input2_packed"])?, BasicInputType::Packed);
        let error = classify_basic_input_type([
            ("input1_packed", Some(Uint8)),
            ("input2_packed", Some(Float32)),
        ])
        .unwrap_err()
        .to_string();
        assert!(error.contains("input2_packed expected u8, got f32"), "{error}");
        let error = classify(["input1_packed", "input2_u8"]).unwrap_err().to_string();
        assert_eq!(
            error,
            "bit-packed basic inputs must be named input1_packed and input2_packed; got input1_packed and input2_u8"
        );
        let error = check_basic_input_type(BasicInputType::Byte, BasicInputType::Packed)
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "model basic input dtype changed while loading: expected u8, got bit-packed u8"
        );
        Ok(())
    }

    #[test]
    fn a_change_in_basic_input_dtype_reports_expected_and_actual_types() {
        let error = check_basic_input_type(BasicInputType::Float, BasicInputType::Byte)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "model basic input dtype changed while loading: expected f32, got u8");
    }

    #[test]
    fn tensorrt_batch_profiles_parse_and_validate_bounds() -> Result<()> {
        for empty in ["", "   ", "<empty>"] {
            assert!(parse_tensorrt_batch_profiles(empty)?.is_empty());
        }
        assert_eq!(parse_tensorrt_batch_profiles(" 1, 16,32 ")?, [1, 16, 32]);
        for invalid in ["0", "32,16", "16,16", "16,", ",16", "16,,32", "-1", "nan"] {
            assert!(parse_tensorrt_batch_profiles(invalid).is_err(), "{invalid:?}");
        }
        assert!(validate_batch_profile_bounds(&[1, 95], Some(96)).is_ok());
        assert!(validate_batch_profile_bounds(&[1, 96], Some(96)).is_err());
        assert!(validate_batch_profile_bounds(&[97], Some(96)).is_err());
        assert!(validate_batch_profile_bounds(&[1], Some(1)).is_err());
        Ok(())
    }
}
