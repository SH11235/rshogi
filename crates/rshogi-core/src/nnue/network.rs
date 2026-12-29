//! NNUEネットワーク全体の構造と評価関数
//!
//! 以下のアーキテクチャをサポート:
//! - **HalfKP**: classic NNUE
//! - **HalfKaSplit**: Non-mirror
//! - **HalfKaHmMerged^**: Half-Mirror + Factorization
//!
//! # 階層構造（4バリアント）
//!
//! ```text
//! NNUENetwork
//! ├── HalfKaSplit(HalfKaSplitNetwork)   // L256/L512/L1024 を内包
//! ├── HalfKaHmMerged(HalfKaHmMergedNetwork)   // L256/L512/L1024 を内包
//! ├── HalfKP(HalfKPNetwork)   // L256/L512 を内包
//! └── LayerStacks(Box<NetworkLayerStacks>)
//! ```
//!
//! **「Accumulator は L1 だけで決まる」** を活用し、L2/L3/活性化の追加時に
//! このファイルの変更は最小限で済む。

#[cfg(feature = "halfkx-arch")]
use super::accumulator::AccumulatorCacheGeneric;
use super::accumulator_layer_stacks::LayerStacksAccCache;
#[cfg(feature = "layerstack-arch")]
use super::accumulator_layer_stacks::LayerStacksAccStack;
use super::accumulator_stack_variant::AccumulatorStackVariant;
use super::activation::detect_activation_from_arch;
use super::bona_piece::BonaPiece;
use super::bona_piece_halfka_hm_merged::FE_OLD_END;
use super::constants::{
    MAX_ARCH_LEN, MAX_LAYER_STACK_BUCKETS, NNUE_VERSION, NNUE_VERSION_HALFKA,
    NNUE_VERSION_LAYERSTACK_NUM_BUCKETS,
};
#[cfg(feature = "nnue-runtime-dimensions")]
use super::dynamic_halfkx::DynamicHalfKxNetwork;
#[cfg(feature = "nnue-runtime-dimensions")]
use super::dynamic_layer_stacks::DynamicLayerStacksNetwork;
use super::halfka_hm_merged::{HalfKaHmMergedNetwork, HalfKaHmMergedStack};
use super::halfka_hm_split::{HalfKaHmSplitNetwork, HalfKaHmSplitStack};
use super::halfka_merged::{HalfKaMergedNetwork, HalfKaMergedStack};
use super::halfka_split::{HalfKaSplitNetwork, HalfKaSplitStack};
use super::halfkp::{HalfKPNetwork, HalfKPStack};
use super::net_delta::{
    NetCoefficientId, NetDelta, NetDeltaError, NetDeltaReport, NetTensorKind, NetTensorShape,
};
#[cfg(feature = "layerstack-arch")]
use super::network_layer_stacks::{LayerStacksNetwork, peek_layer_stacks_header};
use super::piece_list::PieceNumber;
use super::spec::{Activation, FeatureSet};
#[cfg(feature = "halfkx-arch")]
use super::stats::{count_already_computed, count_refresh, count_update};
use crate::eval::material;
use crate::position::Position;
use crate::types::{Color, PieceType, Square, Value};
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, RwLock};

/// グローバルなNNUEネットワーク（HalfKP/HalfKaSplit/HalfKaHmMerged^）
static NETWORK: LazyLock<RwLock<Option<Arc<NNUENetwork>>>> = LazyLock::new(|| RwLock::new(None));

/// `is_nnue_initialized()` の高速パス用 AtomicBool キャッシュ
///
/// NNUE ロード時に true、クリア時に false に設定する。
/// `should_update_board_effects()` 等のホットパスから RwLock::read を回避するため。
static NNUE_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// FV_SCALE のグローバルオーバーライド設定
///
/// 0 = 自動判定（Network 構造体の fv_scale を使用）
/// 1以上 = 指定値でオーバーライド
///
/// エンジンオプションで設定可能。
/// 評価関数によって異なる値が必要な場合に使用。
static FV_SCALE_OVERRIDE: AtomicI32 = AtomicI32::new(0);

/// NNUE アーキテクチャの明示指定
///
/// `auto` (デフォルト) では既存の自動検出を使用。
/// 外部モデルで arch_str が不正確な場合に明示指定で上書きする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NNUEArchitectureOverride {
    /// 自動検出（デフォルト）
    Auto = 0,
    /// HalfKP
    HalfKP = 1,
    /// HalfKaHmMerged
    HalfKaHmMerged = 2,
    /// HalfKaSplit
    HalfKaSplit = 3,
    /// LayerStacks (PSQT なし)
    LayerStacks = 4,
    /// LayerStacks + PSQT
    LayerStacksPSQT = 5,
}

static NNUE_ARCHITECTURE_OVERRIDE: AtomicI32 =
    AtomicI32::new(NNUEArchitectureOverride::Auto as i32);

/// NNUE アーキテクチャの明示指定を取得
pub(crate) fn get_nnue_architecture_override() -> NNUEArchitectureOverride {
    match NNUE_ARCHITECTURE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => NNUEArchitectureOverride::HalfKP,
        2 => NNUEArchitectureOverride::HalfKaHmMerged,
        3 => NNUEArchitectureOverride::HalfKaSplit,
        4 => NNUEArchitectureOverride::LayerStacks,
        5 => NNUEArchitectureOverride::LayerStacksPSQT,
        _ => NNUEArchitectureOverride::Auto,
    }
}

/// NNUE アーキテクチャの明示指定を設定
pub fn set_nnue_architecture_override(mode: NNUEArchitectureOverride) {
    crate::eval::changed();
    NNUE_ARCHITECTURE_OVERRIDE.store(mode as i32, std::sync::atomic::Ordering::Relaxed);
}

/// USI オプション文字列から NNUEArchitectureOverride をパース
pub fn parse_nnue_architecture(value: &str) -> Option<NNUEArchitectureOverride> {
    match value.to_ascii_lowercase().as_str() {
        "auto" => Some(NNUEArchitectureOverride::Auto),
        "halfkp" => Some(NNUEArchitectureOverride::HalfKP),
        "halfka_hm" | "halfka_hm_merged" => Some(NNUEArchitectureOverride::HalfKaHmMerged),
        "halfka" | "halfka_split" => Some(NNUEArchitectureOverride::HalfKaSplit),
        "layerstacks" => Some(NNUEArchitectureOverride::LayerStacks),
        "layerstacks-psqt" | "layerstacks_psqt" => Some(NNUEArchitectureOverride::LayerStacksPSQT),
        _ => None,
    }
}

/// LayerStacks の bucket 選択モード
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayerStackBucketMode {
    /// 両玉の相対段で 9 バケットを選択する方式
    KingRank9 = 0,
    /// tatara モデル用の浮動小数点進行度方式 (KP-absolute)。bucket 数は推論設定で明示する。
    ProgressKPAbs = 4,
    /// YaneuraOu SFNN モデル用の Q16 整数進行度方式。
    /// 256 段階に量子化する BulletOu 形式とは、バケット数が 256 の約数の場合に振り分けが一致する。
    ProgressKPAbsQ16 = 5,
}

impl LayerStackBucketMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KingRank9 => "kingrank9",
            Self::ProgressKPAbs => "progresskpabs",
            Self::ProgressKPAbsQ16 => "progresskpabsq16",
        }
    }
}

/// progresskpabs で使用する重み数（81 king squares x FE_OLD_END BonaPiece）
pub const SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS: usize = 81 * FE_OLD_END;

/// progresskpabs 用の進行度係数ファイルを読み込む。
///
/// ファイルは `f64` little-endian の生配列として読み、評価器で使う `f32` 重みへ変換する。
/// サイズは [`SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS`] 個ぶんの `f64` と厳密一致する必要がある。
pub fn load_progress_coeff_kpabs(path: impl AsRef<Path>) -> Result<Box<[f32]>, String> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed to read progress coeff '{}': {e}", path.display()))?;
    load_progress_coeff_kpabs_from_bytes(&bytes)
}

/// [`load_progress_coeff_kpabs`] のバイト列版。
///
/// 呼び出し側でファイル内容のハッシュ検証などを行う場合に、検証したバイト列と
/// 同一の内容から重みを構築できる。
pub fn load_progress_coeff_kpabs_from_bytes(bytes: &[u8]) -> Result<Box<[f32]>, String> {
    let expected = SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS * size_of::<f64>();
    if bytes.len() != expected {
        return Err(format!(
            "progress coeff size mismatch: got {} bytes, expected {}",
            bytes.len(),
            expected
        ));
    }

    let weights: Vec<f32> = bytes
        .as_chunks::<{ size_of::<f64>() }>()
        .0
        .iter()
        .map(|chunk| f64::from_le_bytes(*chunk) as f32)
        .collect();
    Ok(weights.into_boxed_slice())
}

// ターゲットの f32::ln の丸めを保つため、routing 設定時に閾値を計算する。
static PROGRESS_BUCKET_THRESHOLDS: [OnceLock<Box<[f32]>>; MAX_LAYER_STACK_BUCKETS + 1] =
    [const { OnceLock::new() }; MAX_LAYER_STACK_BUCKETS + 1];

fn progress_thresholds(num_buckets: usize) -> impl Iterator<Item = f32> {
    let n = num_buckets as f32;
    (1..num_buckets).map(move |k| ((k as f32) / (n - k as f32)).ln())
}

#[cold]
fn unconfigured_progress_sum_to_bucket(sum: f32, num_buckets: usize) -> usize {
    progress_thresholds(num_buckets)
        .take_while(|&threshold| sum >= threshold)
        .count()
}

/// LayerStacks bucket mode のグローバル設定
static LAYER_STACK_BUCKET_MODE: AtomicI32 =
    AtomicI32::new(LayerStackBucketMode::ProgressKPAbs as i32);

/// progresskpabs の推論 bucket 数。0 は未設定。
static LAYER_STACK_PROGRESS_BUCKETS: AtomicUsize = AtomicUsize::new(0);

/// progresskpabs 重みのデフォルト（未設定時は全ゼロ）
static LAYER_STACK_PROGRESS_KP_ABS_ZERO_WEIGHTS: [f32; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS] =
    [0.0; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS];

static LAYER_STACK_PROGRESS_KP_ABS_WEIGHTS: RwLock<ProgressKpAbsWeights> =
    RwLock::new(ProgressKpAbsWeights::ZERO);

/// progresskpabs 係数の不変スナップショット。再設定・reset 後も取得時の係数を保持する。
#[derive(Clone)]
pub struct ProgressKpAbsWeights {
    weights: Option<Arc<[f32]>>,
    /// 加算順の違う 2 つの和 [`compute_progresskpabs_sum`] と `reordered_sum` の差の上限。
    margin: f32,
}

impl std::ops::Deref for ProgressKpAbsWeights {
    type Target = [f32];

    fn deref(&self) -> &Self::Target {
        self.weights.as_deref().unwrap_or(&LAYER_STACK_PROGRESS_KP_ABS_ZERO_WEIGHTS)
    }
}

impl ProgressKpAbsWeights {
    const ZERO: Self = Self {
        weights: None,
        margin: 0.0,
    };

    fn new(weights: Arc<[f32]>) -> Self {
        Self {
            margin: Self::margin(&weights),
            weights: Some(weights),
        }
    }

    /// n 個の f32 を足した和の誤差は、どの順に足しても `(n - 1)u・Σ|w|` (u = 2^-24) にほぼ収まる。
    /// 2 つの和の誤差と、閾値と比べる前の丸めを合わせて `2n・u・n・max|w|` で抑える。
    fn margin(weights: &[f32]) -> f32 {
        // `reordered_sum` は無い駒 (番号 0) の係数も足すので、0 でない係数では使えない。
        let missing_piece_is_zero = weights.iter().step_by(FE_OLD_END).all(|&w| w == 0.0);
        if !missing_piece_is_zero || weights.iter().any(|w| !w.is_finite()) {
            return f32::INFINITY;
        }
        let terms = (2 * PieceNumber::KING as usize) as f32;
        let max = weights.iter().fold(0.0, |max: f32, w| max.max(w.abs()));
        terms * terms * f32::EPSILON * max
    }

    /// [`compute_layer_stack_progresskpabs_bucket_index`] と同じ bucket を返す。
    ///
    /// 和の丸めで bucket が変わりうるほど閾値に近いときだけ、決まった順で足し直す。
    #[inline]
    pub(crate) fn bucket_index(&self, pos: &Position, num_buckets: usize) -> usize {
        let sum = self.reordered_sum(pos);
        let bucket = progress_sum_to_bucket(sum - self.margin, num_buckets);
        // 係数が非有限だと和が NaN になり、両端の bucket がそろって 0 になりうる。
        if self.margin.is_finite()
            && bucket == progress_sum_to_bucket(sum + self.margin, num_buckets)
        {
            bucket
        } else {
            self.bucket_index_near_threshold(pos, num_buckets)
        }
    }

    #[cold]
    #[inline(never)]
    fn bucket_index_near_threshold(&self, pos: &Position, num_buckets: usize) -> usize {
        progress_sum_to_bucket(compute_progresskpabs_sum(pos, self), num_buckets)
    }

    /// 玉以外の 38 枚の係数を、駒番号の順に 4 列に分けて足す。
    #[inline]
    fn reordered_sum(&self, pos: &Position) -> f32 {
        let row = |king: Square| {
            let start = king.index() * FE_OLD_END;
            &self[start..start + FE_OLD_END]
        };
        let black = row(pos.king_square(Color::Black));
        let white = row(pos.king_square(Color::White).inverse());
        let weight = |row: &[f32], piece: BonaPiece| {
            let index = piece.value() as usize;
            debug_assert!(index < row.len());
            // SAFETY: row の長さは FE_OLD_END。PieceList の玉以外の駒番号に入る BonaPiece は、
            // 盤上の駒も持ち駒も無い駒 (0) も FE_OLD_END 未満。
            unsafe { *row.get_unchecked(index) }
        };
        let pieces = pos.piece_list();
        let fb = pieces.piece_list_fb()[..PieceNumber::KING as usize].as_chunks::<2>().0;
        let fw = pieces.piece_list_fw()[..PieceNumber::KING as usize].as_chunks::<2>().0;
        let mut sums = [0.0f32; 4];
        for (fb, fw) in fb.iter().zip(fw) {
            sums[0] += weight(black, fb[0]);
            sums[1] += weight(white, fw[0]);
            sums[2] += weight(black, fb[1]);
            sums[3] += weight(white, fw[1]);
        }
        (sums[0] + sums[1]) + (sums[2] + sums[3])
    }
}

/// FV_SCALE オーバーライドを取得
///
/// 戻り値:
/// - `Some(value)`: オーバーライド値が設定されている
/// - `None`: 自動判定を使用（Network の fv_scale を使用）
pub fn get_fv_scale_override() -> Option<i32> {
    let value = FV_SCALE_OVERRIDE.load(Ordering::Relaxed);
    if value > 0 { Some(value) } else { None }
}

/// 評価値の除数。`fixed` でなければ `FV_SCALE` の上書きを優先する。
#[inline(always)]
pub(crate) fn effective_fv_scale(own: i32, fixed: bool) -> i32 {
    if fixed {
        own
    } else {
        get_fv_scale_override().unwrap_or(own)
    }
}

/// FV_SCALE オーバーライドを設定
///
/// 引数:
/// - `value`: 設定値（0 = 自動判定、1以上 = オーバーライド）
pub fn set_fv_scale_override(value: i32) {
    crate::eval::changed();
    FV_SCALE_OVERRIDE.store(value.max(0), Ordering::Relaxed);
}

/// LayerStacks bucket mode を取得
pub fn get_layer_stack_bucket_mode() -> LayerStackBucketMode {
    match LAYER_STACK_BUCKET_MODE.load(Ordering::Relaxed) {
        0 => LayerStackBucketMode::KingRank9,
        5 => LayerStackBucketMode::ProgressKPAbsQ16,
        _ => LayerStackBucketMode::ProgressKPAbs,
    }
}

/// LayerStacks bucket mode を設定
pub(crate) fn set_layer_stack_bucket_mode(mode: LayerStackBucketMode) {
    crate::eval::changed();
    LAYER_STACK_BUCKET_MODE.store(mode as i32, Ordering::Relaxed);
}

/// LayerStacks progresskpabs の推論 bucket 数を取得する。
pub fn get_layer_stack_progress_buckets() -> Option<usize> {
    let configured = LAYER_STACK_PROGRESS_BUCKETS.load(Ordering::Acquire);
    (configured != 0).then_some(configured)
}

/// LayerStacks の routing mode と格納 bucket 数の整合性を検証し、設定を反映する。
///
/// `progresskpabs` は学習時の routing bucket 数を必須とし、格納数以下でなければならない。
/// `kingrank9` は格納数が 9 の場合だけ受理する。
pub fn configure_layer_stack_routing(
    mode: LayerStackBucketMode,
    stored_bucket_count: usize,
    progress_bucket_count: Option<usize>,
) -> Result<(), String> {
    validate_layer_stack_routing_configuration(mode, stored_bucket_count, progress_bucket_count)?;
    let configured_progress_buckets = progress_bucket_count.unwrap_or(0);
    if mode == LayerStackBucketMode::ProgressKPAbs {
        PROGRESS_BUCKET_THRESHOLDS[configured_progress_buckets]
            .get_or_init(|| progress_thresholds(configured_progress_buckets).collect());
    }
    LAYER_STACK_PROGRESS_BUCKETS.store(configured_progress_buckets, Ordering::Release);
    set_layer_stack_bucket_mode(mode);
    Ok(())
}

/// LayerStacks の routing 設定と格納 bucket 数の構造的整合性を検証する。
pub fn validate_layer_stack_routing_configuration(
    mode: LayerStackBucketMode,
    stored_bucket_count: usize,
    progress_bucket_count: Option<usize>,
) -> Result<(), String> {
    match mode {
        LayerStackBucketMode::ProgressKPAbs | LayerStackBucketMode::ProgressKPAbsQ16 => {
            let routing_bucket_count = progress_bucket_count.ok_or_else(|| {
                "progresskpabs requires an explicit progress bucket count".to_string()
            })?;
            // 1 は常に bucket 0 を選ぶ no-op routing として許可する。loader は
            // 格納 1 bucket の net を受理するため、拒否すると routing を設定できる
            // mode が存在しなくなる (kingrank9 は格納 9 固定)。
            if routing_bucket_count == 0 {
                return Err(format!(
                    "progress bucket count {routing_bucket_count} is invalid; at least 1 bucket is required"
                ));
            }
            if routing_bucket_count > MAX_LAYER_STACK_BUCKETS {
                return Err(format!(
                    "progress bucket count {routing_bucket_count} exceeds the supported maximum {MAX_LAYER_STACK_BUCKETS}"
                ));
            }
            if routing_bucket_count > stored_bucket_count {
                return Err(format!(
                    "progress bucket count {routing_bucket_count} exceeds stored bucket count {stored_bucket_count}"
                ));
            }
            Ok(())
        }
        LayerStackBucketMode::KingRank9 => {
            if stored_bucket_count != 9 {
                return Err(format!(
                    "kingrank9 requires exactly 9 stored buckets, but the model stores {stored_bucket_count}"
                ));
            }
            if let Some(routing_bucket_count) = progress_bucket_count {
                return Err(format!(
                    "kingrank9 conflicts with progress bucket count {routing_bucket_count}"
                ));
            }
            Ok(())
        }
    }
}

/// LayerStacks routing の構造・係数検証エラー。
#[derive(Debug, PartialEq, Eq)]
pub enum LayerStackRoutingError {
    /// 格納数・routing 数・mode の組合せが不正。
    Configuration(String),
    /// 係数を参照する routing に係数がない。
    MissingCoefficients,
    /// 係数を使わない mode に係数が指定された。
    UnusedCoefficients,
}

/// routing の構造と係数の有無を、副作用なしで検証する。
pub fn validate_layer_stack_routing_with_coefficients(
    mode: LayerStackBucketMode,
    stored_bucket_count: usize,
    progress_bucket_count: Option<usize>,
    coefficients_present: bool,
) -> Result<(), LayerStackRoutingError> {
    validate_layer_stack_routing_configuration(mode, stored_bucket_count, progress_bucket_count)
        .map_err(LayerStackRoutingError::Configuration)?;
    match mode {
        LayerStackBucketMode::KingRank9 if coefficients_present => {
            Err(LayerStackRoutingError::UnusedCoefficients)
        }
        LayerStackBucketMode::ProgressKPAbs | LayerStackBucketMode::ProgressKPAbsQ16
            if !coefficients_present
                && layer_stack_progress_coeff_required(progress_bucket_count) =>
        {
            Err(LayerStackRoutingError::MissingCoefficients)
        }
        _ => Ok(()),
    }
}

/// progresskpabs routing が progress 係数を実際に参照するか。
///
/// routing bucket 数 1 は常に bucket 0 を選ぶ no-op routing のため係数を参照しない。
/// 係数必須チェックはこの述語で判定を統一する。
pub fn layer_stack_progress_coeff_required(progress_bucket_count: Option<usize>) -> bool {
    progress_bucket_count != Some(1)
}

/// LayerStacks の progress routing bucket 数を未設定へ戻す。
pub fn reset_layer_stack_progress_buckets() {
    crate::eval::changed();
    LAYER_STACK_PROGRESS_BUCKETS.store(0, Ordering::Relaxed);
}

/// routing の global 状態を触るテストを直列化する guard。並列テストで一方の reset が
/// 他方の評価中に入ると "routing is not configured" panic になるため。
#[cfg(all(
    test,
    any(feature = "layerstack-arch", feature = "nnue-runtime-dimensions")
))]
pub(crate) fn layer_stack_routing_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// LayerStacks progresskpabs 係数の所有権付きスナップショットを取得する。
/// 未設定時は全ゼロを参照し、set/reset 後も取得済みの値は変わらない。
pub fn get_layer_stack_progress_kpabs_weights() -> ProgressKpAbsWeights {
    LAYER_STACK_PROGRESS_KP_ABS_WEIGHTS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// LayerStacks progresskpabs 係数を設定する。既存の探索stackへの反映にはresetが必要。
pub fn set_layer_stack_progress_kpabs_weights(weights: Box<[f32]>) -> Result<(), String> {
    if weights.len() != SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS {
        return Err(format!(
            "progresskpabs weights length mismatch: got {}, expected {}",
            weights.len(),
            SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS
        ));
    }

    let snapshot = ProgressKpAbsWeights::new(Arc::from(weights));
    *LAYER_STACK_PROGRESS_KP_ABS_WEIGHTS
        .write()
        .map_err(|_| "progresskpabs weights lock poisoned")? = snapshot;
    crate::eval::changed();
    Ok(())
}

/// LayerStacks progresskpabs 係数を全ゼロへ戻す。取得済みのsnapshotは元の係数を保持する。
pub fn reset_layer_stack_progress_kpabs_weights() {
    crate::eval::changed();
    *LAYER_STACK_PROGRESS_KP_ABS_WEIGHTS.write().unwrap_or_else(|e| e.into_inner()) =
        ProgressKpAbsWeights::ZERO;
}

// =============================================================================
// NNUENetwork - アーキテクチャを抽象化するenum
// =============================================================================

/// NNUEネットワークの runtime dispatch。
///
/// 固定 edition は既存の const-generic variant、universal edition は header 駆動の
/// `DynamicHalfKx` / `DynamicLayerStacks` を使う。
#[non_exhaustive]
pub enum NNUENetwork {
    /// Runtime-dimension HalfKX（universal edition 専用）
    #[cfg(feature = "nnue-runtime-dimensions")]
    DynamicHalfKx(Arc<DynamicHalfKxNetwork>),
    /// Runtime-dimension LayerStacks（universal edition 専用）
    #[cfg(feature = "nnue-runtime-dimensions")]
    DynamicLayerStacks(Arc<DynamicLayerStacksNetwork>),
    /// HalfKaSplit 特徴量セット（L256/L512/L1024）
    HalfKaSplit(Arc<HalfKaSplitNetwork>),
    /// HalfKaHmMerged 特徴量セット（L256/L512/L1024）
    HalfKaHmMerged(Arc<HalfKaHmMergedNetwork>),
    /// HalfKaMerged 特徴量セット（L256/L512/L1024）
    HalfKaMerged(Arc<HalfKaMergedNetwork>),
    /// HalfKaHmSplit 特徴量セット（L256/L512/L1024）
    HalfKaHmSplit(Arc<HalfKaHmSplitNetwork>),
    /// HalfKP 特徴量セット（L256/L512）
    HalfKP(Arc<HalfKPNetwork>),
    /// LayerStacks（L1=1536/768、格納 bucket 数はファイル由来）
    #[cfg(feature = "layerstack-arch")]
    LayerStacks(Arc<LayerStacksNetwork>),
}

#[cfg(all(feature = "nnue-runtime-dimensions", feature = "layerstack-arch"))]
fn layer_stacks_uses_static_slot<R: Read + Seek>(
    reader: &mut R,
    arch_override: NNUEArchitectureOverride,
    packed: bool,
) -> io::Result<bool> {
    // effect は静的側の評価が汎用側と異なり得る。
    // override と packed は専用の読み込み経路で解釈する。
    if cfg!(feature = "nnue-effect-bucket")
        || !matches!(arch_override, NNUEArchitectureOverride::Auto)
        || packed
    {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(0))?;
    let result = (|| {
        let mut buf = [0; 4];
        reader.read_exact(&mut buf)?;
        let version = u32::from_le_bytes(buf);
        reader.read_exact(&mut buf)?;
        reader.read_exact(&mut buf)?;
        let len = u32::from_le_bytes(buf) as usize;
        if len == 0 || len > MAX_ARCH_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid architecture string length",
            ));
        }
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes)?;
        let arch = std::str::from_utf8(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let buckets = if version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS {
            reader.read_exact(&mut buf)?;
            u32::from_le_bytes(buf) as usize
        } else {
            super::constants::DEFAULT_NUM_BUCKETS
        };
        let routing = super::bucket_spec::BucketRouting::from_arch(arch, buckets)?;
        let invalid = |e| io::Error::new(io::ErrorKind::InvalidData, e);
        let threat = super::spec::validate_layer_stacks_architecture_header(arch)
            .map_err(invalid)?
            .unwrap_or(0);
        let feature = super::spec::detect_layer_stacks_feature(arch).map_err(invalid)?;
        let dims = super::spec::parse_arch_dimensions(arch);
        // 汎用 reader が寸法省略を受理しない場合は静的側にも振り分けない。
        if super::spec::validate_layer_stacks_dimensions(dims.0, dims.1, dims.2).is_err() {
            return Ok(false);
        }
        // PSQT・Threat と header の routing は静的側で同じ評価を保証できない。
        Ok(!arch.contains("PSQT=")
            && !arch.contains("ThreatProfile=")
            && threat == 0
            && routing.spec().is_none()
            && super::dynamic_layer_stacks::static_compatible_input_dimensions(arch, feature)
            && super::network_layer_stacks::static_slot_available(feature, dims))
    })();
    reader.seek(SeekFrom::Start(0))?;
    result
}

pub(super) fn validate_read_head(arch: &str, layerstack_arch: bool) -> io::Result<bool> {
    let dense_concat = super::spec::parse_layer_stacks_head(arch)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?
        == super::spec::LayerStacksHead::DenseConcat;
    if dense_concat && !layerstack_arch {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Head=DenseConcat requires a static DenseConcat edition",
        ));
    }
    Ok(dense_concat)
}

impl NNUENetwork {
    /// 重みを含めて丸ごと複製する。重みの確保に失敗したら abort せずに `OutOfMemory` を返す。
    ///
    /// 複製先は呼び出したスレッドが確保して書き込むので、Linux の first-touch により
    /// そのスレッドが動いている NUMA node のメモリに載る。共有メモリや file mapping の
    /// backing を持つ重みも私有ヒープへ写す。
    pub fn try_deep_clone(&self) -> io::Result<Self> {
        super::accumulator::try_clone_weights(|| match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicHalfKx(net) => Self::DynamicHalfKx(Arc::new((**net).clone())),
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(net) => Self::DynamicLayerStacks(Arc::new((**net).clone())),
            Self::HalfKaSplit(net) => Self::HalfKaSplit(Arc::new((**net).clone())),
            Self::HalfKaHmMerged(net) => Self::HalfKaHmMerged(Arc::new((**net).clone())),
            Self::HalfKaMerged(net) => Self::HalfKaMerged(Arc::new((**net).clone())),
            Self::HalfKaHmSplit(net) => Self::HalfKaHmSplit(Arc::new((**net).clone())),
            Self::HalfKP(net) => Self::HalfKP(Arc::new((**net).clone())),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(net) => Self::LayerStacks(Arc::new((**net).clone())),
        })
    }

    /// 読み込まれた net から対象テンソルの実行時形状を返す。
    #[cfg(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    ))]
    pub fn net_tensor_shape(&self, kind: NetTensorKind) -> Result<NetTensorShape, NetDeltaError> {
        #[cfg(feature = "nnue-runtime-dimensions")]
        if let Self::DynamicLayerStacks(net) = self {
            return Ok(net.net_tensor_shape(kind));
        }
        #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
        if let Self::LayerStacks(net) = self {
            return Ok(net.net_tensor_shape(kind));
        }
        Err(NetDeltaError::UnsupportedArchitecture {
            architecture: self.architecture_name(),
        })
    }

    /// 読み込まれた net から対象テンソルの実行時形状を返す。
    #[cfg(not(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    )))]
    pub fn net_tensor_shape(&self, kind: NetTensorKind) -> Result<NetTensorShape, NetDeltaError> {
        match kind {
            NetTensorKind::OutputWeight
            | NetTensorKind::OutputBias
            | NetTensorKind::FtBias
            | NetTensorKind::L2Weight => Err(NetDeltaError::UnsupportedArchitecture {
                architecture: self.architecture_name(),
            }),
        }
    }

    /// ファイル格納順 ID で指定した係数の現在値を返す。
    #[cfg(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    ))]
    pub fn net_coefficient(&self, id: &NetCoefficientId) -> Result<i32, NetDeltaError> {
        self.net_tensor_shape(id.kind)?.validate(id)?;
        #[cfg(feature = "nnue-runtime-dimensions")]
        if let Self::DynamicLayerStacks(net) = self {
            return Ok(net.net_coefficient(id));
        }
        #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
        if let Self::LayerStacks(net) = self {
            return Ok(net.net_coefficient(id));
        }
        unreachable!("net_tensor_shape rejected non-LayerStacks architecture")
    }

    /// ファイル格納順 ID で指定した係数の現在値を返す。
    #[cfg(not(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    )))]
    pub fn net_coefficient(&self, id: &NetCoefficientId) -> Result<i32, NetDeltaError> {
        match id.kind {
            NetTensorKind::OutputWeight
            | NetTensorKind::OutputBias
            | NetTensorKind::FtBias
            | NetTensorKind::L2Weight => Err(NetDeltaError::UnsupportedArchitecture {
                architecture: self.architecture_name(),
            }),
        }
    }

    /// LayerStacks net の係数へ整数 delta を 1 回適用する。
    ///
    /// すべての ID を先に検証するため、エラー時は net を変更しない。
    /// 探索などが重みを共有中の場合は `NetDeltaError::SharedNetwork` を返す。
    #[cfg(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    ))]
    pub fn apply_net_deltas(
        &mut self,
        deltas: &[NetDelta],
    ) -> Result<NetDeltaReport, NetDeltaError> {
        if deltas.is_empty() {
            return Ok(NetDeltaReport::default());
        }
        for delta in deltas {
            self.net_coefficient(&delta.id)?;
        }

        let mut report = NetDeltaReport {
            applied: deltas.len(),
            clamped: 0,
        };
        for delta in deltas {
            let clamped = match self {
                #[cfg(feature = "nnue-runtime-dimensions")]
                Self::DynamicLayerStacks(net) => Arc::get_mut(net)
                    .ok_or(NetDeltaError::SharedNetwork)?
                    .apply_net_delta(&delta.id, delta.delta),
                #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
                Self::LayerStacks(net) => Arc::get_mut(net)
                    .ok_or(NetDeltaError::SharedNetwork)?
                    .apply_net_delta(&delta.id, delta.delta),
                _ => unreachable!("all deltas were validated against a LayerStacks network"),
            };
            report.clamped += usize::from(clamped);
        }
        Ok(report)
    }

    /// LayerStacks net の係数へ整数 delta を 1 回適用する。
    #[cfg(not(any(
        feature = "nnue-runtime-dimensions",
        all(feature = "layerstack-arch", not(ls_dense_concat))
    )))]
    pub fn apply_net_deltas(
        &mut self,
        deltas: &[NetDelta],
    ) -> Result<NetDeltaReport, NetDeltaError> {
        if deltas.is_empty() {
            Ok(NetDeltaReport::default())
        } else {
            Err(NetDeltaError::UnsupportedArchitecture {
                architecture: self.architecture_name(),
            })
        }
    }

    /// HalfKP でサポートされているアーキテクチャ一覧
    pub fn supported_halfkp_specs() -> Vec<super::spec::ArchitectureSpec> {
        HalfKPNetwork::supported_specs()
    }

    /// HalfKaHmMerged でサポートされているアーキテクチャ一覧
    pub fn supported_halfka_hm_specs() -> Vec<super::spec::ArchitectureSpec> {
        HalfKaHmMergedNetwork::supported_specs()
    }

    /// HalfKaSplit でサポートされているアーキテクチャ一覧
    pub fn supported_halfka_specs() -> Vec<super::spec::ArchitectureSpec> {
        HalfKaSplitNetwork::supported_specs()
    }

    /// ファイルから読み込み（バージョン自動判別）
    pub fn load<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::load_with_architecture_override(path.as_ref(), get_nnue_architecture_override())
    }

    /// 通常の探索とは別に使う評価関数を読む。
    ///
    /// 構造はファイルから判別し、`NNUE_ARCHITECTURE` と `FV_SCALE` の設定は使わない。
    /// `fv_scale` が `None` なら、評価値の除数はファイルから決める。
    pub fn load_independent<P: AsRef<Path>>(path: P, fv_scale: Option<i32>) -> io::Result<Self> {
        if fv_scale.is_some_and(|scale| scale <= 0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "FV scale must be positive"));
        }
        let mut network =
            Self::load_with_architecture_override(path.as_ref(), NNUEArchitectureOverride::Auto)?;
        network.fix_fv_scale(fv_scale)?;
        Ok(network)
    }

    fn fix_fv_scale(&mut self, scale: Option<i32>) -> io::Result<()> {
        fn exclusive<T>(net: &mut Arc<T>) -> io::Result<&mut T> {
            Arc::get_mut(net).ok_or_else(|| io::Error::other("NNUE network is already shared"))
        }
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicHalfKx(net) => exclusive(net)?.fix_fv_scale(scale),
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(net) => exclusive(net)?.fix_fv_scale(scale),
            Self::HalfKaSplit(net) => exclusive(net)?.fix_fv_scale(scale),
            Self::HalfKaHmMerged(net) => exclusive(net)?.fix_fv_scale(scale),
            Self::HalfKaMerged(net) => exclusive(net)?.fix_fv_scale(scale),
            Self::HalfKaHmSplit(net) => exclusive(net)?.fix_fv_scale(scale),
            Self::HalfKP(net) => exclusive(net)?.fix_fv_scale(scale),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(net) => exclusive(net)?.fix_fv_scale(scale),
        }
        Ok(())
    }

    fn load_with_architecture_override(
        path: &Path,
        arch_override: NNUEArchitectureOverride,
    ) -> io::Result<Self> {
        let file = File::open(path)?;
        let mut reader = BufReader::new(file);
        #[cfg(feature = "prepacked-nnue")]
        if super::prepacked::PackedModel::is_packed(&mut reader)? {
            let packed = super::prepacked::PackedModel::open(path)?;
            let net =
                Self::read_with_source(&mut packed.metadata()?, arch_override, Some(&packed))?;
            packed.finish()?;
            return Ok(net);
        }
        Self::read_with_architecture_override(&mut reader, arch_override)
    }

    /// 静的 (const-generic) LayerStacks network を直接読み込む。
    ///
    /// 汎用実装を含む build でも静的 `LayerStacksNetwork` を直接必要とする
    /// 診断・解析系の呼び出し元はこの API を使う。
    ///
    /// 非 LayerStacks net を渡した場合は `InvalidData` エラーを返す。
    #[cfg(feature = "layerstack-arch")]
    pub fn load_static_layer_stacks<P: AsRef<Path>>(path: P) -> io::Result<LayerStacksNetwork> {
        let arch_override = get_nnue_architecture_override();
        let file = File::open(path.as_ref())?;
        let mut reader = BufReader::new(file);
        #[cfg(feature = "prepacked-nnue")]
        if super::prepacked::PackedModel::is_packed(&mut reader)? {
            let packed = super::prepacked::PackedModel::open(path.as_ref())?;
            let net = Self::read_static_layer_stacks_with_source(
                &mut packed.metadata()?,
                arch_override,
                Some(&packed),
            )?;
            packed.finish()?;
            return Ok(net);
        }
        Self::read_static_layer_stacks_with_source(
            &mut reader,
            arch_override,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }

    /// `load_static_layer_stacks` の reader 版。
    ///
    /// header の読み方と FeatureSet 判定は `read_with_source` と同じ規則にそろえ、
    /// LayerStacks 以外の net は静的 reader に渡す前に明示エラーへ落とす。
    #[cfg(feature = "layerstack-arch")]
    fn read_static_layer_stacks_with_source<R: Read + Seek>(
        reader: &mut R,
        arch_override: NNUEArchitectureOverride,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<LayerStacksNetwork> {
        reader.seek(SeekFrom::Start(0))?;
        let (version, arch_str) = peek_layer_stacks_header(reader)?;
        super::spec::parse_layer_stacks_head(&arch_str)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;

        if !matches!(
            version,
            NNUE_VERSION | NNUE_VERSION_HALFKA | NNUE_VERSION_LAYERSTACK_NUM_BUCKETS
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Unknown NNUE version: {version:#x}. Expected {NNUE_VERSION:#x} (HalfKP), \
                     {NNUE_VERSION_HALFKA:#x} (HalfKaHmMerged^ / legacy LayerStack), or \
                     {NNUE_VERSION_LAYERSTACK_NUM_BUCKETS:#x} (LayerStack with num_buckets header)"
                ),
            ));
        }
        if !matches!(
            arch_override,
            NNUEArchitectureOverride::Auto
                | NNUEArchitectureOverride::LayerStacks
                | NNUEArchitectureOverride::LayerStacksPSQT
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "NNUE_ARCHITECTURE override が LayerStacks 系以外に設定されている。\
                 静的 LayerStacks network を要求する呼び出し元では \
                 `Auto` / `LayerStacks` / `LayerStacksPSQT` のいずれかにすること。",
            ));
        }

        // LayerStack 専用 layout の version、override による LayerStacks 強制、または
        // arch 文字列が LayerStacks 系 FeatureSet を示す場合のみ受け付ける
        // (`read_with_source` の effective_feature_set 判定と同じ規則)。
        let is_layer_stacks = version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS
            || matches!(
                arch_override,
                NNUEArchitectureOverride::LayerStacks | NNUEArchitectureOverride::LayerStacksPSQT
            )
            || matches!(
                super::spec::parse_feature_set_from_arch(&arch_str),
                Ok(FeatureSet::LayerStacks | FeatureSet::HalfKaHmMergedEffectBucket)
            );
        if !is_layer_stacks {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "LayerStacks NNUE ではない (version {version:#x}, arch: {arch_str})。\
                     静的 LayerStacks network を要求する呼び出し元では読み込めない。"
                ),
            ));
        }
        // PSQT オーバーライド: `read_with_source` の LayerStacks 分岐と同じ規則。
        let psqt_override = match arch_override {
            NNUEArchitectureOverride::LayerStacks => Some(false),
            NNUEArchitectureOverride::LayerStacksPSQT => Some(true),
            _ => None,
        };
        LayerStacksNetwork::read_auto_dims_with_source(
            reader,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )
    }

    /// リーダーから読み込み、形式とビルドに合う評価経路を選ぶ。
    ///
    /// HalfKX は既知のファイルサイズを優先し、universal edition では未一致時に
    /// ヘッダーの寸法を使う。HalfKX の特徴集合・活性化と、LayerStacks の寸法・FT・拡張は
    /// ヘッダーから読む。
    pub fn read<R: Read + Seek>(reader: &mut R) -> io::Result<Self> {
        Self::read_with_architecture_override(reader, get_nnue_architecture_override())
    }

    fn read_with_architecture_override<R: Read + Seek>(
        reader: &mut R,
        arch_override: NNUEArchitectureOverride,
    ) -> io::Result<Self> {
        Self::read_with_source(
            reader,
            arch_override,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    fn read_with_source<R: Read + Seek>(
        reader: &mut R,
        arch_override: NNUEArchitectureOverride,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        let network = Self::read_search_network(
            reader,
            arch_override,
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )?;
        super::search_evaluator::SearchNetwork::try_from(&network)?;
        Ok(network)
    }

    fn read_search_network<R: Read + Seek>(
        reader: &mut R,
        arch_override: NNUEArchitectureOverride,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        // 1. ファイルサイズを取得
        let file_size = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;

        // 2. VERSION を読む
        let mut buf4 = [0u8; 4];
        reader.read_exact(&mut buf4)?;
        let version = u32::from_le_bytes(buf4);

        match version {
            NNUE_VERSION | NNUE_VERSION_HALFKA | NNUE_VERSION_LAYERSTACK_NUM_BUCKETS => {
                // 3. hash と arch_len を読む
                reader.read_exact(&mut buf4)?; // ネットワークハッシュ
                reader.read_exact(&mut buf4)?; // arch_len
                let arch_len = u32::from_le_bytes(buf4) as usize;
                if arch_len == 0 || arch_len > MAX_ARCH_LEN {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid arch string length: {arch_len}"),
                    ));
                }

                // アーキテクチャ文字列を読む（活性化関数・FeatureSet 検出用）
                let mut arch = vec![0u8; arch_len];
                reader.read_exact(&mut arch)?;
                let arch_str = String::from_utf8_lossy(&arch);
                let dense_concat =
                    validate_read_head(&arch_str, cfg!(feature = "layerstack-arch"))?;

                // 活性化関数を検出
                let activation_str = detect_activation_from_arch(&arch_str);
                let activation = match activation_str {
                    "SCReLU" => Activation::SCReLU,
                    "PairwiseCReLU" => Activation::PairwiseCReLU,
                    _ => Activation::CReLU,
                };

                // FeatureSet を決定: USI オプションが明示指定されていればそちらを優先。
                // `NNUE_VERSION_LAYERSTACK_NUM_BUCKETS` は LayerStack 専用の
                // self-describing layout。arch_str 直後に `num_buckets: u32` field を
                // 持つため、非-LayerStack reader に渡すと file_size 検出が失敗 (ft_hash
                // 等が 4 byte ずれる) するか、悪ければ別 arch として誤読する。誤読を
                // 確実に防ぐため、当該 version + 非-LayerStack override の組合せをここで明示
                // reject する。
                if (version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS || dense_concat)
                    && !matches!(
                        arch_override,
                        NNUEArchitectureOverride::Auto
                            | NNUEArchitectureOverride::LayerStacks
                            | NNUEArchitectureOverride::LayerStacksPSQT,
                    )
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "NNUE (version {version:#x}) は LayerStack 専用 layout。\
                             NNUE_ARCHITECTURE override の値 (LayerStack 以外) では読めない。\
                             override を `Auto` / `LayerStacks` / `LayerStacksPSQT` のいずれかに \
                             変更するか、対応する legacy net を使用すること。"
                        ),
                    ));
                }
                let effective_feature_set = if version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS
                    && matches!(arch_override, NNUEArchitectureOverride::Auto)
                {
                    FeatureSet::LayerStacks
                } else {
                    match arch_override {
                        NNUEArchitectureOverride::Auto => {
                            // 自動検出: ヘッダーから FeatureSet を取得
                            let parsed = super::spec::parse_architecture(&arch_str)
                                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
                            parsed.feature_set
                        }
                        NNUEArchitectureOverride::HalfKP => FeatureSet::HalfKP,
                        NNUEArchitectureOverride::HalfKaHmMerged => FeatureSet::HalfKaHmMerged,
                        NNUEArchitectureOverride::HalfKaSplit => FeatureSet::HalfKaSplit,
                        NNUEArchitectureOverride::LayerStacks
                        | NNUEArchitectureOverride::LayerStacksPSQT => FeatureSet::LayerStacks,
                    }
                };

                // LayerStacks は特殊処理（FT が LEB128 圧縮のためファイルサイズ検出の対象外）
                if matches!(
                    effective_feature_set,
                    FeatureSet::LayerStacks | FeatureSet::HalfKaHmMergedEffectBucket
                ) {
                    #[cfg(all(feature = "nnue-runtime-dimensions", feature = "layerstack-arch"))]
                    {
                        reader.seek(SeekFrom::Start(0))?;
                        #[cfg(feature = "prepacked-nnue")]
                        let has_packed = packed.is_some();
                        #[cfg(not(feature = "prepacked-nnue"))]
                        let has_packed = false;
                        if layer_stacks_uses_static_slot(reader, arch_override, has_packed)? {
                            let network = LayerStacksNetwork::read_auto_dims_with_source(
                                reader,
                                None,
                                #[cfg(feature = "prepacked-nnue")]
                                packed,
                            )?;
                            return Ok(Self::LayerStacks(Arc::new(network)));
                        }
                    }
                    if cfg!(feature = "nnue-runtime-dimensions") {
                        #[cfg(feature = "nnue-runtime-dimensions")]
                        {
                            let psqt_override = match arch_override {
                                NNUEArchitectureOverride::LayerStacks => Some(false),
                                NNUEArchitectureOverride::LayerStacksPSQT => Some(true),
                                _ => None,
                            };
                            reader.seek(SeekFrom::Start(0))?;
                            return Ok(Self::DynamicLayerStacks(Arc::new(
                                DynamicLayerStacksNetwork::read_with_source(
                                    reader,
                                    psqt_override,
                                    #[cfg(feature = "prepacked-nnue")]
                                    packed,
                                )?,
                            )));
                        }
                    }
                    #[cfg(feature = "layerstack-arch")]
                    {
                        // PSQT オーバーライド:
                        // LayerStacks → Some(false) (PSQT 強制 OFF)
                        // LayerStacksPSQT → Some(true) (PSQT 強制 ON)
                        // Auto → None (arch_str から自動検出)
                        let psqt_override = match arch_override {
                            NNUEArchitectureOverride::LayerStacks => Some(false),
                            NNUEArchitectureOverride::LayerStacksPSQT => Some(true),
                            _ => None,
                        };
                        let network = LayerStacksNetwork::read_auto_dims_with_source(
                            reader,
                            psqt_override,
                            #[cfg(feature = "prepacked-nnue")]
                            packed,
                        )?;
                        return Ok(Self::LayerStacks(Arc::new(network)));
                    }
                    #[cfg(not(feature = "layerstack-arch"))]
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!(
                                "LayerStacks NNUE model ({effective_feature_set}) requires the \
                                 `layerstack-arch` feature; rebuild rshogi-core with an Edition \
                                 that enables it."
                            ),
                        ));
                    }
                }

                // universal edition は HalfKX の次元をヘッダーから動的に構成する。
                // 固定/family edition は従来どおり既知サイズの const-generic 経路を使う。
                if cfg!(feature = "nnue-runtime-dimensions") {
                    #[cfg(feature = "nnue-runtime-dimensions")]
                    {
                        reader.seek(SeekFrom::Start(0))?;
                        return Ok(Self::DynamicHalfKx(Arc::new(DynamicHalfKxNetwork::read(
                            reader,
                            (!matches!(arch_override, NNUEArchitectureOverride::Auto))
                                .then_some(effective_feature_set),
                        )?)));
                    }
                }

                // 以降は固定次元の HalfKX 経路。halfkx-arch 無効ビルドには HalfKX の評価経路
                // (`evaluate_dispatch` 等) が存在しないため、読み込みを成功させると評価時に
                // 初めて panic する。override で FeatureSet を強制した場合や prepacked 経由でも
                // 必ずここを通るので、FeatureSet 確定直後のこの位置で拒否する。
                if !cfg!(feature = "halfkx-arch") {
                    return Err(halfkx_arch_disabled_error(
                        effective_feature_set,
                        &arch_str,
                        file_size,
                        arch_len,
                    ));
                }

                // 4. ファイルサイズからアーキテクチャを検出
                let detection = super::spec::detect_architecture_from_size(
                    file_size,
                    arch_len,
                    Some(effective_feature_set),
                )
                .ok_or_else(|| {
                    // 検出失敗時は候補を表示
                    let candidates = super::spec::list_candidate_architectures(file_size, arch_len);
                    let candidates_str: Vec<String> = candidates
                        .iter()
                        .take(5)
                        .map(|(spec, diff)| format!("{} (diff: {:+})", spec.name(), diff))
                        .collect();

                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Unknown architecture: file_size={}, arch_len={}, feature_set={}. \
                             Closest candidates: [{}]",
                            file_size,
                            arch_len,
                            effective_feature_set,
                            candidates_str.join(", ")
                        ),
                    )
                })?;

                // 位置を戻して読み込み
                reader.seek(SeekFrom::Start(0))?;

                // 5. 検出したアーキテクチャで読み込み
                let l1 = detection.spec.l1;
                let l2 = detection.spec.l2;
                let l3 = detection.spec.l3;

                match detection.spec.feature_set {
                    FeatureSet::HalfKaHmMerged => {
                        let network = HalfKaHmMergedNetwork::read(reader, l1, l2, l3, activation)?;
                        Ok(Self::HalfKaHmMerged(Arc::new(network)))
                    }
                    FeatureSet::HalfKaSplit => {
                        let network = HalfKaSplitNetwork::read(reader, l1, l2, l3, activation)?;
                        Ok(Self::HalfKaSplit(Arc::new(network)))
                    }
                    FeatureSet::HalfKaMerged => {
                        let network = HalfKaMergedNetwork::read(reader, l1, l2, l3, activation)?;
                        Ok(Self::HalfKaMerged(Arc::new(network)))
                    }
                    FeatureSet::HalfKaHmSplit => {
                        let network = HalfKaHmSplitNetwork::read(reader, l1, l2, l3, activation)?;
                        Ok(Self::HalfKaHmSplit(Arc::new(network)))
                    }
                    FeatureSet::HalfKP => {
                        let network = HalfKPNetwork::read(reader, l1, l2, l3, activation)?;
                        Ok(Self::HalfKP(Arc::new(network)))
                    }
                    FeatureSet::LayerStacks => {
                        // 上で処理済みなのでここには来ない
                        unreachable!()
                    }
                    FeatureSet::HalfKaHmMergedEffectBucket => {
                        // effect bucket は LayerStacks reader で処理される。
                        unreachable!()
                    }
                }
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Unknown NNUE version: {version:#x}. Expected {NNUE_VERSION:#x} (HalfKP), \
                     {NNUE_VERSION_HALFKA:#x} (HalfKaHmMerged^ / legacy LayerStack), or \
                     {NNUE_VERSION_LAYERSTACK_NUM_BUCKETS:#x} (LayerStack with num_buckets header)"
                ),
            )),
        }
    }

    /// バイト列から読み込み（バージョン自動判別）
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut cursor = Cursor::new(bytes);
        Self::read(&mut cursor)
    }

    /// LayerStacks アーキテクチャかどうか
    pub fn is_layer_stacks(&self) -> bool {
        #[cfg(feature = "nnue-runtime-dimensions")]
        if matches!(self, Self::DynamicLayerStacks(_)) {
            return true;
        }
        #[cfg(feature = "layerstack-arch")]
        {
            matches!(self, Self::LayerStacks(_))
        }
        #[cfg(not(feature = "layerstack-arch"))]
        {
            false
        }
    }

    /// LayerStacks ネットの bucket 数を返す。
    ///
    /// LayerStacks 以外、または LayerStacks feature 無効ビルドでは `None` を返す。
    pub fn layer_stack_num_buckets(&self) -> Option<usize> {
        #[cfg(feature = "nnue-runtime-dimensions")]
        if let Self::DynamicLayerStacks(network) = self {
            return Some(network.num_buckets());
        }
        #[cfg(feature = "layerstack-arch")]
        {
            match self {
                Self::LayerStacks(network) => Some(network.num_buckets()),
                _ => None,
            }
        }
        #[cfg(not(feature = "layerstack-arch"))]
        {
            None
        }
    }

    /// LayerStacks ネットの駒 FT の格納形式を返す。
    pub fn layer_stack_piece_ft_storage(&self) -> Option<&'static str> {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(network) => Some(network.piece_ft_storage()),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(network) => Some(network.piece_ft_storage()),
            _ => None,
        }
    }

    /// LayerStacks なら `"static"` または `"dynamic"`、それ以外なら `None` を返す。
    pub fn layer_stack_implementation(&self) -> Option<&'static str> {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(_) => Some("dynamic"),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(_) => Some("static"),
            _ => None,
        }
    }

    /// LayerStacks ネットに記録された bucket spec を返す。
    pub fn layer_stack_bucket_spec(&self) -> Option<super::LayerStackBucketSpec> {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(network) => network.bucket_spec(),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(network) => network.bucket_spec(),
            _ => None,
        }
    }

    /// HalfKaSplit アーキテクチャかどうか
    pub fn is_halfka(&self) -> bool {
        #[cfg(feature = "nnue-runtime-dimensions")]
        let dynamic = matches!(self, Self::DynamicHalfKx(net) if net.spec().feature_set == FeatureSet::HalfKaSplit);
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        let dynamic = false;
        matches!(self, Self::HalfKaSplit(_)) || dynamic
    }

    /// HalfKaHmMerged アーキテクチャかどうか
    pub fn is_halfka_hm(&self) -> bool {
        #[cfg(feature = "nnue-runtime-dimensions")]
        let dynamic = matches!(self, Self::DynamicHalfKx(net) if net.spec().feature_set == FeatureSet::HalfKaHmMerged);
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        let dynamic = false;
        matches!(self, Self::HalfKaHmMerged(_)) || dynamic
    }

    /// HalfKP アーキテクチャかどうか
    pub fn is_halfkp(&self) -> bool {
        #[cfg(feature = "nnue-runtime-dimensions")]
        let dynamic = matches!(self, Self::DynamicHalfKx(net) if net.is_halfkp());
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        let dynamic = false;
        matches!(self, Self::HalfKP(_)) || dynamic
    }

    /// L1 サイズを取得
    pub fn l1_size(&self) -> usize {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicHalfKx(net) => net.l1_size(),
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(net) => net.spec().l1,
            Self::HalfKaSplit(net) => net.l1_size(),
            Self::HalfKaHmMerged(net) => net.l1_size(),
            Self::HalfKaMerged(net) => net.l1_size(),
            Self::HalfKaHmSplit(net) => net.l1_size(),
            Self::HalfKP(net) => net.l1_size(),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(net) => net.l1_size(),
        }
    }

    /// アーキテクチャ名を取得
    pub fn architecture_name(&self) -> String {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicHalfKx(net) => net.spec().name(),
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(net) => net.spec().name(),
            Self::HalfKaSplit(net) => net.architecture_name(),
            Self::HalfKaHmMerged(net) => net.architecture_name(),
            Self::HalfKaMerged(net) => net.architecture_name(),
            Self::HalfKaHmSplit(net) => net.architecture_name(),
            Self::HalfKP(net) => net.architecture_name(),
            #[cfg(all(
                feature = "layerstack-arch",
                any(feature = "nnue-runtime-dimensions", ls_dense_concat)
            ))]
            Self::LayerStacks(net) => {
                let spec = net.architecture_spec();
                if cfg!(ls_dense_concat) {
                    format!("LayerStacks-DenseConcat {}-{}-{}", spec.l1, spec.l2, spec.l3)
                } else {
                    spec.name()
                }
            }
            #[cfg(all(
                feature = "layerstack-arch",
                not(any(feature = "nnue-runtime-dimensions", ls_dense_concat))
            ))]
            Self::LayerStacks(_) => "LayerStacks".to_string(),
        }
    }

    /// アーキテクチャ仕様を取得
    pub fn architecture_spec(&self) -> super::spec::ArchitectureSpec {
        match self {
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicHalfKx(net) => net.spec(),
            #[cfg(feature = "nnue-runtime-dimensions")]
            Self::DynamicLayerStacks(net) => net.spec(),
            Self::HalfKaSplit(net) => net.architecture_spec(),
            Self::HalfKaHmMerged(net) => net.architecture_spec(),
            Self::HalfKaMerged(net) => net.architecture_spec(),
            Self::HalfKaHmSplit(net) => net.architecture_spec(),
            Self::HalfKP(net) => net.architecture_spec(),
            #[cfg(feature = "layerstack-arch")]
            Self::LayerStacks(net) => net.architecture_spec(),
        }
    }

    /// LayerStacksNetwork への参照を取得
    ///
    /// LayerStacks アーキテクチャでない場合は panic。
    #[cfg(feature = "layerstack-arch")]
    pub fn as_layer_stacks(&self) -> &LayerStacksNetwork {
        match self {
            Self::LayerStacks(net) => net,
            _ => panic!("This method is only for LayerStacks architecture."),
        }
    }

    /// HalfKaHmMerged アキュムレータをフル再計算
    pub fn refresh_accumulator_halfka_hm(&self, pos: &Position, stack: &mut HalfKaHmMergedStack) {
        match self {
            Self::HalfKaHmMerged(net) => net.refresh_accumulator(pos, stack),
            _ => panic!("This method is only for HalfKaHmMerged architecture."),
        }
    }

    /// HalfKaSplit アキュムレータをフル再計算
    pub fn refresh_accumulator_halfka(&self, pos: &Position, stack: &mut HalfKaSplitStack) {
        match self {
            Self::HalfKaSplit(net) => net.refresh_accumulator(pos, stack),
            _ => panic!("This method is only for HalfKaSplit architecture."),
        }
    }

    /// HalfKaHmMerged 差分更新
    pub fn update_accumulator_halfka_hm(
        &self,
        pos: &Position,
        dirty: &super::accumulator::DirtyPiece,
        stack: &mut HalfKaHmMergedStack,
        source_idx: usize,
    ) {
        match self {
            Self::HalfKaHmMerged(net) => net.update_accumulator(pos, dirty, stack, source_idx),
            _ => panic!("This method is only for HalfKaHmMerged architecture."),
        }
    }

    /// HalfKaSplit 差分更新
    pub fn update_accumulator_halfka(
        &self,
        pos: &Position,
        dirty: &super::accumulator::DirtyPiece,
        stack: &mut HalfKaSplitStack,
        source_idx: usize,
    ) {
        match self {
            Self::HalfKaSplit(net) => net.update_accumulator(pos, dirty, stack, source_idx),
            _ => panic!("This method is only for HalfKaSplit architecture."),
        }
    }

    /// HalfKaHmMerged 前方差分更新
    pub fn forward_update_incremental_halfka_hm(
        &self,
        pos: &Position,
        stack: &mut HalfKaHmMergedStack,
        source_idx: usize,
    ) -> bool {
        match self {
            Self::HalfKaHmMerged(net) => net.forward_update_incremental(pos, stack, source_idx),
            _ => panic!("This method is only for HalfKaHmMerged architecture."),
        }
    }

    /// HalfKaSplit 前方差分更新
    pub fn forward_update_incremental_halfka(
        &self,
        pos: &Position,
        stack: &mut HalfKaSplitStack,
        source_idx: usize,
    ) -> bool {
        match self {
            Self::HalfKaSplit(net) => net.forward_update_incremental(pos, stack, source_idx),
            _ => panic!("This method is only for HalfKaSplit architecture."),
        }
    }

    /// HalfKaHmMerged 評価
    pub fn evaluate_halfka_hm(&self, pos: &Position, stack: &HalfKaHmMergedStack) -> Value {
        match self {
            Self::HalfKaHmMerged(net) => net.evaluate(pos, stack),
            _ => panic!("This method is only for HalfKaHmMerged architecture."),
        }
    }

    /// HalfKaSplit 評価
    pub fn evaluate_halfka(&self, pos: &Position, stack: &HalfKaSplitStack) -> Value {
        match self {
            Self::HalfKaSplit(net) => net.evaluate(pos, stack),
            _ => panic!("This method is only for HalfKaSplit architecture."),
        }
    }

    /// HalfKaMerged アキュムレータをフル再計算
    pub fn refresh_accumulator_halfka_merged(&self, pos: &Position, stack: &mut HalfKaMergedStack) {
        match self {
            Self::HalfKaMerged(net) => net.refresh_accumulator(pos, stack),
            _ => panic!("This method is only for HalfKaMerged architecture."),
        }
    }

    /// HalfKaMerged 差分更新
    pub fn update_accumulator_halfka_merged(
        &self,
        pos: &Position,
        dirty: &super::accumulator::DirtyPiece,
        stack: &mut HalfKaMergedStack,
        source_idx: usize,
    ) {
        match self {
            Self::HalfKaMerged(net) => net.update_accumulator(pos, dirty, stack, source_idx),
            _ => panic!("This method is only for HalfKaMerged architecture."),
        }
    }

    /// HalfKaMerged 前方差分更新
    pub fn forward_update_incremental_halfka_merged(
        &self,
        pos: &Position,
        stack: &mut HalfKaMergedStack,
        source_idx: usize,
    ) -> bool {
        match self {
            Self::HalfKaMerged(net) => net.forward_update_incremental(pos, stack, source_idx),
            _ => panic!("This method is only for HalfKaMerged architecture."),
        }
    }

    /// HalfKaMerged 評価
    pub fn evaluate_halfka_merged(&self, pos: &Position, stack: &HalfKaMergedStack) -> Value {
        match self {
            Self::HalfKaMerged(net) => net.evaluate(pos, stack),
            _ => panic!("This method is only for HalfKaMerged architecture."),
        }
    }

    /// HalfKaHmSplit アキュムレータをフル再計算
    pub fn refresh_accumulator_halfka_hm_split(
        &self,
        pos: &Position,
        stack: &mut HalfKaHmSplitStack,
    ) {
        match self {
            Self::HalfKaHmSplit(net) => net.refresh_accumulator(pos, stack),
            _ => panic!("This method is only for HalfKaHmSplit architecture."),
        }
    }

    /// HalfKaHmSplit 差分更新
    pub fn update_accumulator_halfka_hm_split(
        &self,
        pos: &Position,
        dirty: &super::accumulator::DirtyPiece,
        stack: &mut HalfKaHmSplitStack,
        source_idx: usize,
    ) {
        match self {
            Self::HalfKaHmSplit(net) => net.update_accumulator(pos, dirty, stack, source_idx),
            _ => panic!("This method is only for HalfKaHmSplit architecture."),
        }
    }

    /// HalfKaHmSplit 前方差分更新
    pub fn forward_update_incremental_halfka_hm_split(
        &self,
        pos: &Position,
        stack: &mut HalfKaHmSplitStack,
        source_idx: usize,
    ) -> bool {
        match self {
            Self::HalfKaHmSplit(net) => net.forward_update_incremental(pos, stack, source_idx),
            _ => panic!("This method is only for HalfKaHmSplit architecture."),
        }
    }

    /// HalfKaHmSplit 評価
    pub fn evaluate_halfka_hm_split(&self, pos: &Position, stack: &HalfKaHmSplitStack) -> Value {
        match self {
            Self::HalfKaHmSplit(net) => net.evaluate(pos, stack),
            _ => panic!("This method is only for HalfKaHmSplit architecture."),
        }
    }

    /// HalfKP アキュムレータをフル再計算
    pub fn refresh_accumulator_halfkp(&self, pos: &Position, stack: &mut HalfKPStack) {
        match self {
            Self::HalfKP(net) => net.refresh_accumulator(pos, stack),
            _ => panic!("This method is only for HalfKP architecture."),
        }
    }

    /// HalfKP 差分更新
    pub fn update_accumulator_halfkp(
        &self,
        pos: &Position,
        dirty: &super::accumulator::DirtyPiece,
        stack: &mut HalfKPStack,
        source_idx: usize,
    ) {
        match self {
            Self::HalfKP(net) => net.update_accumulator(pos, dirty, stack, source_idx),
            _ => panic!("This method is only for HalfKP architecture."),
        }
    }

    /// HalfKP 前方差分更新
    pub fn forward_update_incremental_halfkp(
        &self,
        pos: &Position,
        stack: &mut HalfKPStack,
        source_idx: usize,
    ) -> bool {
        match self {
            Self::HalfKP(net) => net.forward_update_incremental(pos, stack, source_idx),
            _ => panic!("This method is only for HalfKP architecture."),
        }
    }

    /// HalfKP 評価
    pub fn evaluate_halfkp(&self, pos: &Position, stack: &HalfKPStack) -> Value {
        match self {
            Self::HalfKP(net) => net.evaluate(pos, stack),
            _ => panic!("This method is only for HalfKP architecture."),
        }
    }
}

// =============================================================================
// arch_str メタデータパース
// =============================================================================

/// arch_str から fv_scale を抽出
///
/// bullet-shogi で学習したモデルは arch_str に "fv_scale=N" を含む。
/// 例: "Features=HalfKaHmMerged^[73305->256x2]-SCReLU,fv_scale=13,qa=127,qb=64,scale=600"
///
/// 戻り値:
/// - `Some(N)`: fv_scale=N が見つかり、妥当な範囲（1〜128）内の場合
/// - `None`: fv_scale が見つからない、またはパース失敗、または範囲外
///
/// 範囲外の値（0, 負数, 128超）は None を返し、フォールバック値が使用される。
/// これによりゼロ除算や不正な評価値スケーリングを防止する。
pub fn parse_fv_scale_from_arch(arch_str: &str) -> Option<i32> {
    /// fv_scale の許容最小値（ゼロ除算防止）
    const FV_SCALE_MIN: i32 = 1;
    /// fv_scale の許容最大値（実用的な上限）
    const FV_SCALE_MAX: i32 = 128;

    for part in arch_str.split(',') {
        if let Some(value) = part.strip_prefix("fv_scale=") {
            if let Ok(scale) = value.parse::<i32>() {
                // 妥当な範囲内のみ受け入れる
                if (FV_SCALE_MIN..=FV_SCALE_MAX).contains(&scale) {
                    return Some(scale);
                }
            }
            // fv_scale= が見つかったがパース失敗または範囲外の場合は None
            return None;
        }
    }
    None
}

/// LayerStacks bucket mode をパース
pub fn parse_layer_stack_bucket_mode(value: &str) -> Option<LayerStackBucketMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "kingrank9" => Some(LayerStackBucketMode::KingRank9),
        "progresskpabs" => Some(LayerStackBucketMode::ProgressKPAbs),
        "progresskpabsq16" => Some(LayerStackBucketMode::ProgressKPAbsQ16),
        _ => None,
    }
}

/// progresskpabs 重みに基づいて LayerStacks bucket index `[0, num_buckets)` を計算
///
/// `num_buckets` は学習時と一致する、明示設定済みの routing bucket 数を渡す。
pub fn compute_layer_stack_progresskpabs_bucket_index(
    pos: &Position,
    _side_to_move: Color,
    weights: &[f32],
    num_buckets: usize,
) -> usize {
    let sum = compute_progresskpabs_sum(pos, weights);
    progress_sum_to_bucket(sum, num_buckets)
}

/// progresskpabs の重み付き和を全駒スキャンで計算（refresh 用）
///
/// # Panics
/// 係数の長さが `SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS` と一致しない場合はpanicする。
pub fn compute_progresskpabs_sum(pos: &Position, weights: &[f32]) -> f32 {
    assert_eq!(
        weights.len(),
        SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS,
        "progresskpabs weights length mismatch"
    );

    let sq_bk = pos.king_square(Color::Black).index();
    let sq_wk = pos.king_square(Color::White).inverse().index();
    let weights_b = &weights[sq_bk * FE_OLD_END..(sq_bk + 1) * FE_OLD_END];
    let weights_w = &weights[sq_wk * FE_OLD_END..(sq_wk + 1) * FE_OLD_END];

    let mut sum = 0.0f32;

    for sq in pos.occupied().iter() {
        let pc = pos.piece_on(sq);
        if pc.is_none() || pc.piece_type() == PieceType::King {
            continue;
        }

        let bp_b = BonaPiece::from_piece_square(pc, sq, Color::Black);
        if bp_b != BonaPiece::ZERO {
            sum += weights_b[bp_b.value() as usize];
        }

        let bp_w = BonaPiece::from_piece_square(pc, sq, Color::White);
        if bp_w != BonaPiece::ZERO {
            sum += weights_w[bp_w.value() as usize];
        }
    }

    for owner in [Color::Black, Color::White] {
        let hand = pos.hand(owner);
        for &pt in &PieceType::HAND_PIECES {
            let count = hand.count(pt);
            for c in 1..=count {
                let c_u8 = u8::try_from(c).expect("hand count fits in u8");

                let bp_b = BonaPiece::from_hand_piece(Color::Black, owner, pt, c_u8);
                if bp_b != BonaPiece::ZERO {
                    sum += weights_b[bp_b.value() as usize];
                }

                let bp_w = BonaPiece::from_hand_piece(Color::White, owner, pt, c_u8);
                if bp_w != BonaPiece::ZERO {
                    sum += weights_w[bp_w.value() as usize];
                }
            }
        }
    }

    sum
}

/// progress_sum から bucket index を計算（閾値比較のみ）
///
/// 戻り値は `[0, num_buckets)`。
/// `floor(sigmoid(sum) × num_buckets).clamp(0, num_buckets - 1)` と等価。
/// `sum` 以下の閾値 `ln(k / (N - k))` を数える。routing 設定時に閾値を用意する。
#[inline]
pub fn progress_sum_to_bucket(sum: f32, num_buckets: usize) -> usize {
    debug_assert!((1..=MAX_LAYER_STACK_BUCKETS).contains(&num_buckets));
    match PROGRESS_BUCKET_THRESHOLDS[num_buckets].get() {
        Some(thresholds) => thresholds.partition_point(|&threshold| sum >= threshold),
        None => unconfigured_progress_sum_to_bucket(sum, num_buckets),
    }
}

/// NNUEを初期化（バージョン自動判別）
pub fn init_nnue<P: AsRef<Path>>(path: P) -> io::Result<()> {
    init_nnue_with_deltas(path, &[]).map(|_| ())
}

/// NNUE をロードし、`Arc` で公開する前に整数 delta を適用する。
pub fn init_nnue_with_deltas<P: AsRef<Path>>(
    path: P,
    deltas: &[NetDelta],
) -> io::Result<NetDeltaReport> {
    let mut network = NNUENetwork::load(path)?;
    let report = network.apply_net_deltas(deltas).map_err(net_delta_io_error)?;
    let network = Arc::new(network);
    *NETWORK.write().expect("NNUE lock poisoned") = Some(network);
    NNUE_INITIALIZED.store(true, Ordering::Release);
    crate::eval::changed();
    Ok(report)
}

/// バイト列からNNUEを初期化（バージョン自動判別）
pub fn init_nnue_from_bytes(bytes: &[u8]) -> io::Result<()> {
    init_nnue_from_bytes_with_deltas(bytes, &[]).map(|_| ())
}

/// バイト列から NNUE をロードし、`Arc` で公開する前に整数 delta を適用する。
pub fn init_nnue_from_bytes_with_deltas(
    bytes: &[u8],
    deltas: &[NetDelta],
) -> io::Result<NetDeltaReport> {
    let mut network = NNUENetwork::from_bytes(bytes)?;
    let report = network.apply_net_deltas(deltas).map_err(net_delta_io_error)?;
    let network = Arc::new(network);
    *NETWORK.write().expect("NNUE lock poisoned") = Some(network);
    NNUE_INITIALIZED.store(true, Ordering::Release);
    crate::eval::changed();
    Ok(report)
}

fn net_delta_io_error(error: NetDeltaError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

/// halfkx-arch 無効ビルドで HalfKX 系モデルを読もうとしたときのエラーを作る。
///
/// 次元はファイルサイズから一意に決まればその値を、決まらなければ arch 文字列の
/// 解析結果を使う。どちらからも得られない次元はメッセージに含めない。
fn halfkx_arch_disabled_error(
    feature_set: FeatureSet,
    arch_str: &str,
    file_size: u64,
    arch_len: usize,
) -> io::Error {
    let (l1, l2, l3) =
        super::spec::detect_architecture_from_size(file_size, arch_len, Some(feature_set))
            .map(|detection| (detection.spec.l1, detection.spec.l2, detection.spec.l3))
            .or_else(|| {
                super::spec::parse_architecture(arch_str)
                    .ok()
                    .map(|parsed| (parsed.l1, parsed.l2, parsed.l3))
            })
            .unwrap_or((0, 0, 0));
    let dims = if l1 == 0 {
        String::new()
    } else if l2 == 0 || l3 == 0 {
        format!(", L1={l1}")
    } else {
        format!(", {l1}x{l2}x{l3}")
    };
    let activation = detect_activation_from_arch(arch_str);
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "HalfKX NNUE model ({feature_set}{dims}, {activation}) requires the `halfkx-arch` \
             feature; rebuild rshogi-core with an Edition that enables it \
             (e.g. edition-universal / edition-halfkx)."
        ),
    )
}

/// グローバル NNUE をクリアする
pub fn clear_nnue() {
    crate::eval::changed();
    // Safety: false を先に書いてから NETWORK をクリアすること。
    // 逆順にすると is_nnue_initialized() == true の直後に get_network() が None を返す
    // 短い窓が生じる。false-negative（ロード済みなのに false に見える瞬間）は安全。
    NNUE_INITIALIZED.store(false, Ordering::Release);
    *NETWORK.write().expect("NNUE lock poisoned") = None;
}

/// NNUEが初期化済みかどうか
///
/// AtomicBool キャッシュにより RwLock::read を回避する。
/// `init_nnue()` / `clear_nnue()` で更新される。
#[inline]
pub fn is_nnue_initialized() -> bool {
    NNUE_INITIALIZED.load(Ordering::Acquire)
}

// =============================================================================
// フォーマット検出
// =============================================================================

/// NNUE フォーマット情報
#[derive(Debug, Clone)]
pub struct NnueFormatInfo {
    /// アーキテクチャ名（例: "HalfKaSplit1024", "HalfKaHmMerged1024", "LayerStacks", "HalfKP256"）
    pub architecture: String,

    /// L1 次元（例: 256, 512, 1024, 1536）
    pub l1_dimension: u32,

    /// L2 次元（例: 8, 32）
    pub l2_dimension: u32,

    /// L3 次元（例: 32, 96）
    pub l3_dimension: u32,

    /// 活性化関数（"CReLU" or "SCReLU"）
    pub activation: String,

    /// バージョンヘッダ（生の u32 値）
    pub version: u32,

    /// アーキテクチャ文字列（生の文字列）
    pub arch_string: String,
}

/// NNUE ファイルのフォーマット情報を検出（ファイルサイズベースの自動判定）
///
/// nnue-pytorch が生成するファイルはヘッダーに不正確なアーキテクチャ情報を
/// 含むことがあるため、ファイルサイズから正確なアーキテクチャを検出する。
///
/// # 検出ロジック
/// 1. ヘッダーから FeatureSet と活性化関数を取得（ヒントとして使用）
/// 2. ファイルサイズから L1/L2/L3 を一意に検出（優先）
/// 3. 検出失敗時はヘッダーのパース結果にフォールバック（精度低下の可能性あり）
///
/// # Arguments
/// * `bytes` - NNUE ファイルの先頭バイト列（ヘッダー + アーキテクチャ文字列を含む）
/// * `file_size` - ファイル全体のサイズ（バイト単位）
///
/// # Returns
/// * `Ok(NnueFormatInfo)` - 検出されたフォーマット情報
/// * `Err(io::Error)` - ヘッダー解析失敗または不正なフォーマット
///
/// # Errors
/// - `InvalidData`: ファイルサイズ不足、不正なヘッダー、またはアーキテクチャ文字列長
///
/// # Examples
/// ```ignore
/// let bytes = std::fs::read("model.bin")?;
/// let file_size = bytes.len() as u64;
/// let info = detect_format(&bytes, file_size)?;
/// println!("Detected: {} (L1={}, L2={}, L3={})",
///          info.architecture, info.l1_dimension, info.l2_dimension, info.l3_dimension);
/// ```
pub fn detect_format(bytes: &[u8], file_size: u64) -> io::Result<NnueFormatInfo> {
    // 最小ヘッダーサイズ: version(4) + hash(4) + arch_len(4)
    const MIN_HEADER_SIZE: usize = 12;

    if bytes.len() < MIN_HEADER_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "NNUE file too small: {} bytes (need at least {} for header)",
                bytes.len(),
                MIN_HEADER_SIZE
            ),
        ));
    }

    // バージョンを読み取り
    let version = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);

    match version {
        NNUE_VERSION | NNUE_VERSION_HALFKA | NNUE_VERSION_LAYERSTACK_NUM_BUCKETS => {
            // アーキテクチャ文字列長を読み取り
            let arch_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;

            // arch_len の妥当性をチェック（バッファオーバーリード防止）
            if arch_len == 0 || arch_len > MAX_ARCH_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid arch string length: {} (max: {})", arch_len, MAX_ARCH_LEN),
                ));
            }

            // 必要なバイト数をチェック
            let required_size = MIN_HEADER_SIZE + arch_len;
            if bytes.len() < required_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "NNUE file too small: {} bytes (need {} for arch string)",
                        bytes.len(),
                        required_size
                    ),
                ));
            }

            // アーキテクチャ文字列を読み取り
            let arch_str = String::from_utf8_lossy(&bytes[12..12 + arch_len]).to_string();

            // 活性化関数を検出（ヘッダーから）
            let activation = detect_activation_from_arch(&arch_str).to_string();

            // ヘッダーから FeatureSet を取得（検出のヒントに使用）
            let parsed = super::spec::parse_architecture(&arch_str)
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;

            if super::spec::parse_layer_stacks_head(&arch_str)
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?
                == super::spec::LayerStacksHead::DenseConcat
            {
                return Ok(NnueFormatInfo {
                    architecture: "LayerStacks-DenseConcat".to_owned(),
                    l1_dimension: parsed.l1 as u32,
                    l2_dimension: parsed.l2 as u32,
                    l3_dimension: parsed.l3 as u32,
                    activation,
                    version,
                    arch_string: arch_str,
                });
            }

            // ファイルサイズからアーキテクチャを検出（L1/L2/L3 の正確な値を取得）
            let (l1, l2, l3, feature_set, used_file_size_detection) = if let Some(detection) =
                super::spec::detect_architecture_from_size(
                    file_size,
                    arch_len,
                    Some(parsed.feature_set),
                ) {
                // ファイルサイズベースの検出成功
                (
                    detection.spec.l1,
                    detection.spec.l2,
                    detection.spec.l3,
                    detection.spec.feature_set,
                    true,
                )
            } else {
                // フォールバック: ヘッダーのパース結果を使用
                // 注意: ヘッダーが不正確な場合、誤った結果になる可能性がある
                (parsed.l1, parsed.l2, parsed.l3, parsed.feature_set, false)
            };

            // フォールバック時は警告情報をログ出力（デバッグビルド時のみ）
            #[cfg(debug_assertions)]
            if !used_file_size_detection {
                eprintln!(
                    "Warning: File size detection failed for size={}. \
                     Falling back to header parsing (may be inaccurate).",
                    file_size
                );
            }
            // used_file_size_detection を使用済みとしてマーク（リリースビルドでの警告抑制）
            let _ = used_file_size_detection;

            // アーキテクチャ名を決定
            let architecture = match feature_set {
                FeatureSet::LayerStacks => "LayerStacks".to_string(),
                FeatureSet::HalfKaHmMerged => format!("HalfKaHmMerged{}", l1),
                FeatureSet::HalfKaSplit => format!("HalfKaSplit{}", l1),
                FeatureSet::HalfKaMerged => format!("HalfKaMerged{}", l1),
                FeatureSet::HalfKaHmSplit => format!("HalfKaHmSplit{}", l1),
                FeatureSet::HalfKaHmMergedEffectBucket => {
                    format!("HalfKaHmMergedEffectBucket{}", l1)
                }
                FeatureSet::HalfKP => format!("HalfKP{}", l1),
            };

            Ok(NnueFormatInfo {
                architecture,
                l1_dimension: l1 as u32,
                l2_dimension: l2 as u32,
                l3_dimension: l3 as u32,
                activation,
                version,
                arch_string: arch_str,
            })
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unknown NNUE version: 0x{version:08X}"),
        )),
    }
}

/// NNUEネットワークへの参照を取得（初期化されていない場合はNone）
///
/// AccumulatorStackVariant の初期化・更新に使用。
pub fn get_network() -> Option<Arc<NNUENetwork>> {
    NETWORK.read().expect("NNUE lock poisoned").clone()
}

// =============================================================================
// 内部ヘルパー関数（ロジック集約用）
// =============================================================================

/// LayerStacks アキュムレータを更新して評価（キャッシュ対応版）
///
/// `LayerStacksNetwork::prepare_accumulator_for_eval()` と `evaluate_with_bucket()` に委譲する。
/// AccumulatorCaches（Finny Tables）を使用して refresh を高速化する。
#[cfg(feature = "layerstack-arch")]
#[inline(always)]
pub(crate) fn update_and_evaluate_layer_stacks_cached(
    net: &LayerStacksNetwork,
    pos: &Position,
    stack: &mut LayerStacksAccStack,
    acc_cache: &mut Option<LayerStacksAccCache>,
) -> Value {
    // アキュムレータの更新
    net.prepare_accumulator_for_eval(pos, stack, acc_cache);
    if let Some(bucket) = net.bucket_routing().bucket(pos) {
        return net.evaluate_with_bucket(pos, stack, bucket);
    }

    let bucket = match get_layer_stack_bucket_mode() {
        LayerStackBucketMode::KingRank9 => {
            super::network_layer_stacks::compute_layer_stack_kingrank9_bucket_index(
                pos,
                pos.side_to_move(),
                net.num_buckets(),
            )
        }
        LayerStackBucketMode::ProgressKPAbsQ16 => {
            stack.ensure_progress_q16_bucket(pos, net.num_buckets())
        }
        LayerStackBucketMode::ProgressKPAbs => {
            let num_buckets = get_layer_stack_progress_buckets()
                .expect("LayerStacks progress routing is not configured");
            let stored_buckets = net.num_buckets();
            assert!(
                num_buckets <= stored_buckets,
                "LayerStacks progress routing uses {num_buckets} buckets, but the network stores only {stored_buckets}"
            );
            stack.progress_kpabs_weights().bucket_index(pos, num_buckets)
        }
    };
    net.evaluate_with_bucket(pos, stack, bucket)
}

/// HalfKaHmMerged アキュムレータを更新して評価（内部実装）
#[cfg(feature = "halfkx-arch")]
#[inline]
pub(crate) fn update_and_evaluate_halfka_hm(
    net: &HalfKaHmMergedNetwork,
    pos: &Position,
    stack: &mut HalfKaHmMergedStack,
    cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    // アキュムレータの更新
    if !stack.is_current_computed() {
        let mut updated = false;

        // 1. 直前局面で差分更新を試行
        if let Some(prev_idx) = stack.current_previous()
            && stack.is_entry_computed(prev_idx)
        {
            let dirty = stack.current_dirty_piece();
            if let Some(cache) = cache {
                net.update_accumulator_with_cache(pos, &dirty, stack, prev_idx, cache);
            } else {
                net.update_accumulator(pos, &dirty, stack, prev_idx);
            }
            updated = true;
        }

        // 2. 失敗なら祖先探索 + 複数手差分更新を試行
        if !updated && let Some((source_idx, _depth)) = stack.find_usable_accumulator() {
            updated = net.forward_update_incremental(pos, stack, source_idx);
        }

        // 3. それでも失敗なら全計算
        if !updated {
            if let Some(cache) = cache {
                net.refresh_accumulator_with_cache(pos, stack, cache);
            } else {
                net.refresh_accumulator(pos, stack);
            }
        }
    }

    // 評価
    net.evaluate(pos, stack)
}

/// HalfKaSplit アキュムレータを更新して評価（内部実装）
#[cfg(feature = "halfkx-arch")]
#[inline]
pub(crate) fn update_and_evaluate_halfka(
    net: &HalfKaSplitNetwork,
    pos: &Position,
    stack: &mut HalfKaSplitStack,
    cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    // アキュムレータの更新
    if !stack.is_current_computed() {
        let mut updated = false;

        // 1. 直前局面で差分更新を試行
        if let Some(prev_idx) = stack.current_previous()
            && stack.is_entry_computed(prev_idx)
        {
            let dirty = stack.current_dirty_piece();
            if let Some(cache) = cache {
                net.update_accumulator_with_cache(pos, &dirty, stack, prev_idx, cache);
            } else {
                net.update_accumulator(pos, &dirty, stack, prev_idx);
            }
            updated = true;
        }

        // 2. 失敗なら祖先探索 + 複数手差分更新を試行
        if !updated && let Some((source_idx, _depth)) = stack.find_usable_accumulator() {
            updated = net.forward_update_incremental(pos, stack, source_idx);
        }

        // 3. それでも失敗なら全計算
        if !updated {
            if let Some(cache) = cache {
                net.refresh_accumulator_with_cache(pos, stack, cache);
            } else {
                net.refresh_accumulator(pos, stack);
            }
        }
    }

    // 評価
    net.evaluate(pos, stack)
}

#[cfg(feature = "halfkx-arch")]
pub(crate) fn update_and_evaluate_halfka_merged(
    net: &HalfKaMergedNetwork,
    pos: &Position,
    stack: &mut HalfKaMergedStack,
    cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    if !stack.is_current_computed() {
        let mut updated = false;

        if let Some(prev_idx) = stack.current_previous()
            && stack.is_entry_computed(prev_idx)
        {
            let dirty = stack.current_dirty_piece();
            if let Some(cache) = cache {
                net.update_accumulator_with_cache(pos, &dirty, stack, prev_idx, cache);
            } else {
                net.update_accumulator(pos, &dirty, stack, prev_idx);
            }
            updated = true;
        }

        if !updated && let Some((source_idx, _depth)) = stack.find_usable_accumulator() {
            updated = net.forward_update_incremental(pos, stack, source_idx);
        }

        if !updated {
            if let Some(cache) = cache {
                net.refresh_accumulator_with_cache(pos, stack, cache);
            } else {
                net.refresh_accumulator(pos, stack);
            }
        }
    }

    net.evaluate(pos, stack)
}

#[cfg(feature = "halfkx-arch")]
pub(crate) fn update_and_evaluate_halfka_hm_split(
    net: &HalfKaHmSplitNetwork,
    pos: &Position,
    stack: &mut HalfKaHmSplitStack,
    cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    if !stack.is_current_computed() {
        let mut updated = false;

        if let Some(prev_idx) = stack.current_previous()
            && stack.is_entry_computed(prev_idx)
        {
            let dirty = stack.current_dirty_piece();
            if let Some(cache) = cache {
                net.update_accumulator_with_cache(pos, &dirty, stack, prev_idx, cache);
            } else {
                net.update_accumulator(pos, &dirty, stack, prev_idx);
            }
            updated = true;
        }

        if !updated && let Some((source_idx, _depth)) = stack.find_usable_accumulator() {
            updated = net.forward_update_incremental(pos, stack, source_idx);
        }

        if !updated {
            if let Some(cache) = cache {
                net.refresh_accumulator_with_cache(pos, stack, cache);
            } else {
                net.refresh_accumulator(pos, stack);
            }
        }
    }

    net.evaluate(pos, stack)
}

/// HalfKP アキュムレータを更新して評価（内部実装）
#[cfg(feature = "halfkx-arch")]
#[inline]
pub(crate) fn update_and_evaluate_halfkp(
    net: &HalfKPNetwork,
    pos: &Position,
    stack: &mut HalfKPStack,
    cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    // アキュムレータの更新
    if !stack.is_current_computed() {
        let mut updated = false;

        // 1. 直前局面で差分更新を試行
        if let Some(prev_idx) = stack.current_previous()
            && stack.is_entry_computed(prev_idx)
        {
            let dirty = stack.current_dirty_piece();
            if let Some(cache) = cache {
                net.update_accumulator_with_cache(pos, &dirty, stack, prev_idx, cache);
            } else {
                net.update_accumulator(pos, &dirty, stack, prev_idx);
            }
            updated = true;
        }

        // 2. 失敗なら祖先探索 + 複数手差分更新を試行
        if !updated && let Some((source_idx, _depth)) = stack.find_usable_accumulator() {
            updated = net.forward_update_incremental(pos, stack, source_idx);
        }

        // 3. それでも失敗なら全計算
        if !updated {
            if let Some(cache) = cache {
                net.refresh_accumulator_with_cache(pos, stack, cache);
            } else {
                net.refresh_accumulator(pos, stack);
            }
        }
    }

    // 評価
    net.evaluate(pos, stack)
}

/// ロードされたNNUEがLayerStacksアーキテクチャかどうか
pub fn is_layer_stacks_loaded() -> bool {
    get_network().is_some_and(|n| n.is_layer_stacks())
}

/// ロードされたNNUEがHalfKaHmMerged256アーキテクチャかどうか
pub fn is_halfka_hm_256_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka_hm() && n.l1_size() == 256)
}

/// ロードされたNNUEがHalfKaSplit256アーキテクチャかどうか
pub fn is_halfka_256_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka() && n.l1_size() == 256)
}

/// ロードされたNNUEがHalfKaHmMerged512アーキテクチャかどうか
pub fn is_halfka_hm_512_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka_hm() && n.l1_size() == 512)
}

/// ロードされたNNUEがHalfKaSplit512アーキテクチャかどうか
pub fn is_halfka_512_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka() && n.l1_size() == 512)
}

/// ロードされたNNUEがHalfKaHmMerged1024アーキテクチャかどうか
pub fn is_halfka_hm_1024_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka_hm() && n.l1_size() == 1024)
}

/// ロードされたNNUEがHalfKaSplit1024アーキテクチャかどうか
pub fn is_halfka_1024_loaded() -> bool {
    get_network().is_some_and(|n| n.is_halfka() && n.l1_size() == 1024)
}

/// 局面を評価（LayerStacks用）
///
/// LayerStacksAccStack を使って差分更新し、計算済みなら再利用する。
///
/// # Panics
/// NNUEが未ロードかつMaterial評価も無効の場合はパニックする。
#[cfg(feature = "layerstack-arch")]
pub fn evaluate_layer_stacks(pos: &Position, stack: &mut LayerStacksAccStack) -> Value {
    #[cfg(debug_assertions)]
    pos.debug_assert_no_short_mate_moves();
    if material::is_material_enabled() {
        return material::evaluate_material(pos);
    }

    let Some(network) = get_network() else {
        panic!(
            "NNUE network not loaded and MaterialLevel not set. \
             Use 'setoption name EvalFile' or 'setoption name MaterialLevel'."
        );
    };

    let net = network.as_layer_stacks();
    update_and_evaluate_layer_stacks_cached(net, pos, stack, &mut None)
}

/// アーキテクチャに応じて適切な評価関数を呼び出す
///
/// AccumulatorStackVariant を受け取り、内部のバリアントに応じて
/// 適切な評価関数を呼び出す。
///
/// `acc_cache` は LayerStacks 用 AccumulatorCaches（Finny Tables）。
/// LayerStacks 以外のアーキテクチャでは無視される。
///
/// # Panics
/// NNUEが未ロードかつMaterial評価も無効の場合はパニックする。
pub fn evaluate_dispatch(
    pos: &Position,
    stack: &mut AccumulatorStackVariant,
    acc_cache: &mut Option<LayerStacksAccCache>,
) -> Value {
    evaluate_dispatch_with_caches(
        pos,
        stack,
        acc_cache,
        #[cfg(feature = "halfkx-arch")]
        &mut None,
    )
}

/// worker が所有するアーキテクチャ別の Finny cache を使って評価する。
pub(crate) fn evaluate_dispatch_with_caches(
    pos: &Position,
    stack: &mut AccumulatorStackVariant,
    acc_cache: &mut Option<LayerStacksAccCache>,
    #[cfg(feature = "halfkx-arch")] halfkx_cache: &mut Option<AccumulatorCacheGeneric>,
) -> Value {
    #[cfg(debug_assertions)]
    pos.debug_assert_no_short_mate_moves();
    // layerstack-arch 無効ビルドでは LayerStacks variant が存在せず acc_cache は使われない。
    #[cfg(not(feature = "layerstack-arch"))]
    let _ = acc_cache;

    if material::is_material_enabled() {
        return material::evaluate_material(pos);
    }

    let Some(network) = get_network() else {
        panic!(
            "NNUE network not loaded and MaterialLevel not set. \
             Use 'setoption name EvalFile' or 'setoption name MaterialLevel'."
        );
    };
    // architecture feature を 1 つも持たないビルドでは、下の match に network を参照する arm が無い。
    #[cfg(not(any(
        feature = "layerstack-arch",
        feature = "halfkx-arch",
        feature = "nnue-runtime-dimensions"
    )))]
    let _ = &network;

    // バリアントに応じて適切な評価関数を呼び出し
    match stack {
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicLayerStacks(s) => {
            let NNUENetwork::DynamicLayerStacks(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            let stack = s.get_mut();
            net.ensure(pos, stack);
            net.evaluate(pos, stack)
        }
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicHalfKx(s) => {
            let NNUENetwork::DynamicHalfKx(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            let stack = s.get_mut();
            net.ensure(pos, stack);
            net.evaluate(pos, stack)
        }
        #[cfg(feature = "layerstack-arch")]
        AccumulatorStackVariant::LayerStacks(s) => {
            let net = network.as_layer_stacks();
            update_and_evaluate_layer_stacks_cached(net, pos, s, acc_cache)
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaSplit(s) => {
            let NNUENetwork::HalfKaSplit(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            update_and_evaluate_halfka(net, pos, s, halfkx_cache)
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmMerged(s) => {
            let NNUENetwork::HalfKaHmMerged(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            update_and_evaluate_halfka_hm(net, pos, s, halfkx_cache)
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaMerged(s) => {
            let NNUENetwork::HalfKaMerged(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            update_and_evaluate_halfka_merged(net, pos, s, halfkx_cache)
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmSplit(s) => {
            let NNUENetwork::HalfKaHmSplit(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            update_and_evaluate_halfka_hm_split(net, pos, s, halfkx_cache)
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKP(s) => {
            let NNUENetwork::HalfKP(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            update_and_evaluate_halfkp(net, pos, s, halfkx_cache)
        }
        #[cfg(not(feature = "halfkx-arch"))]
        AccumulatorStackVariant::HalfKaSplit(_)
        | AccumulatorStackVariant::HalfKaHmMerged(_)
        | AccumulatorStackVariant::HalfKaMerged(_)
        | AccumulatorStackVariant::HalfKaHmSplit(_)
        | AccumulatorStackVariant::HalfKP(_) => {
            unreachable!("halfkx-arch disabled: HalfKX variant cannot exist in this build")
        }
    }
}

/// アキュムレータを計算済みにする（評価値の計算はしない）
///
/// 探索は評価値を計算しないノードでもこの関数を呼ばない。アキュムレータは評価時に
/// 計算済みの祖先から差分適用するか refresh するので、未計算のまま残してよい。
/// ライブラリ利用者が評価前にアキュムレータだけを用意したい場合に使う。
///
/// `acc_cache` は LayerStacks 用 AccumulatorCaches（Finny Tables）。
pub fn ensure_accumulator_computed(
    pos: &Position,
    stack: &mut AccumulatorStackVariant,
    acc_cache: &mut Option<LayerStacksAccCache>,
) {
    // layerstack-arch 無効ビルドでは LayerStacks variant が存在せず acc_cache は使われない。
    #[cfg(not(feature = "layerstack-arch"))]
    let _ = acc_cache;

    // NNUEがなければ何もしない
    let Some(network) = get_network() else {
        return;
    };
    // architecture feature を 1 つも持たないビルドでは、下の match に network / pos を参照する arm が無い。
    #[cfg(not(any(
        feature = "layerstack-arch",
        feature = "halfkx-arch",
        feature = "nnue-runtime-dimensions"
    )))]
    let _ = (&network, pos);

    // バリアントに応じてアキュムレータを更新（評価はしない）
    match stack {
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicLayerStacks(s) => {
            let NNUENetwork::DynamicLayerStacks(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            net.ensure(pos, s.get_mut());
        }
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicHalfKx(s) => {
            let NNUENetwork::DynamicHalfKx(net) = &*network else {
                unreachable!("Network/Stack type mismatch")
            };
            net.ensure(pos, s.get_mut());
        }
        #[cfg(feature = "layerstack-arch")]
        AccumulatorStackVariant::LayerStacks(s) => {
            let net = network.as_layer_stacks();
            net.update_accumulator(pos, s, acc_cache);
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaSplit(s) => {
            update_accumulator_only_halfka(&network, pos, s);
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmMerged(s) => {
            update_accumulator_only_halfka_hm(&network, pos, s);
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaMerged(s) => {
            update_accumulator_only_halfka_merged(&network, pos, s);
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmSplit(s) => {
            update_accumulator_only_halfka_hm_split(&network, pos, s);
        }
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKP(s) => {
            update_accumulator_only_halfkp(&network, pos, s);
        }
        #[cfg(not(feature = "halfkx-arch"))]
        AccumulatorStackVariant::HalfKaSplit(_)
        | AccumulatorStackVariant::HalfKaHmMerged(_)
        | AccumulatorStackVariant::HalfKaMerged(_)
        | AccumulatorStackVariant::HalfKaHmSplit(_)
        | AccumulatorStackVariant::HalfKP(_) => {
            unreachable!("halfkx-arch disabled: HalfKX variant cannot exist in this build")
        }
    }
}

/// HalfKaHmMerged アキュムレータを更新のみ（評価なし）
#[cfg(feature = "halfkx-arch")]
#[inline]
fn update_accumulator_only_halfka_hm(
    network: &NNUENetwork,
    pos: &Position,
    stack: &mut HalfKaHmMergedStack,
) {
    if stack.is_current_computed() {
        count_already_computed!();
        return;
    }

    let mut updated = false;

    // 直前局面で差分更新を試行
    if let Some(prev_idx) = stack.current_previous()
        && stack.is_entry_computed(prev_idx)
    {
        let dirty = stack.current_dirty_piece();
        network.update_accumulator_halfka_hm(pos, &dirty, stack, prev_idx);
        count_update!();
        updated = true;
    }

    // 失敗なら全計算
    if !updated {
        network.refresh_accumulator_halfka_hm(pos, stack);
        count_refresh!();
    }
}

/// HalfKaSplit アキュムレータを更新のみ（評価なし）
#[cfg(feature = "halfkx-arch")]
#[inline]
fn update_accumulator_only_halfka(
    network: &NNUENetwork,
    pos: &Position,
    stack: &mut HalfKaSplitStack,
) {
    if stack.is_current_computed() {
        count_already_computed!();
        return;
    }

    let mut updated = false;

    // 直前局面で差分更新を試行
    if let Some(prev_idx) = stack.current_previous()
        && stack.is_entry_computed(prev_idx)
    {
        let dirty = stack.current_dirty_piece();
        network.update_accumulator_halfka(pos, &dirty, stack, prev_idx);
        count_update!();
        updated = true;
    }

    // 失敗なら全計算
    if !updated {
        network.refresh_accumulator_halfka(pos, stack);
        count_refresh!();
    }
}

#[cfg(feature = "halfkx-arch")]
fn update_accumulator_only_halfka_merged(
    network: &NNUENetwork,
    pos: &Position,
    stack: &mut HalfKaMergedStack,
) {
    if stack.is_current_computed() {
        count_already_computed!();
        return;
    }

    let mut updated = false;

    if let Some(prev_idx) = stack.current_previous()
        && stack.is_entry_computed(prev_idx)
    {
        let dirty = stack.current_dirty_piece();
        network.update_accumulator_halfka_merged(pos, &dirty, stack, prev_idx);
        count_update!();
        updated = true;
    }

    if !updated {
        network.refresh_accumulator_halfka_merged(pos, stack);
        count_refresh!();
    }
}

#[cfg(feature = "halfkx-arch")]
fn update_accumulator_only_halfka_hm_split(
    network: &NNUENetwork,
    pos: &Position,
    stack: &mut HalfKaHmSplitStack,
) {
    if stack.is_current_computed() {
        count_already_computed!();
        return;
    }

    let mut updated = false;

    if let Some(prev_idx) = stack.current_previous()
        && stack.is_entry_computed(prev_idx)
    {
        let dirty = stack.current_dirty_piece();
        network.update_accumulator_halfka_hm_split(pos, &dirty, stack, prev_idx);
        count_update!();
        updated = true;
    }

    if !updated {
        network.refresh_accumulator_halfka_hm_split(pos, stack);
        count_refresh!();
    }
}

/// HalfKP アキュムレータを更新のみ（評価なし）
#[cfg(feature = "halfkx-arch")]
#[inline]
fn update_accumulator_only_halfkp(network: &NNUENetwork, pos: &Position, stack: &mut HalfKPStack) {
    if stack.is_current_computed() {
        count_already_computed!();
        return;
    }

    let mut updated = false;

    // 直前局面で差分更新を試行
    if let Some(prev_idx) = stack.current_previous()
        && stack.is_entry_computed(prev_idx)
    {
        let dirty = stack.current_dirty_piece();
        network.update_accumulator_halfkp(pos, &dirty, stack, prev_idx);
        count_update!();
        updated = true;
    }

    // 失敗なら全計算
    if !updated {
        network.refresh_accumulator_halfkp(pos, stack);
        count_refresh!();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::position::SFEN_HIRATE;

    #[test]
    fn progress_sum_matches_q16_for_integral_coefficients() {
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let integers: Vec<i32> = (0..SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS)
            .map(|index| (index % 17) as i32 - 8)
            .collect();
        let floats: Vec<f32> = integers.iter().map(|&value| value as f32).collect();
        assert_eq!(
            compute_progresskpabs_sum(&pos, &floats),
            super::super::progress_q16::compute_progresskpabs_q16_sum(&pos, &integers) as f32,
        );
    }

    #[cfg(any(
        feature = "nnue-runtime-dimensions",
        all(
            feature = "layerstack-arch",
            feature = "nnue-effect-bucket",
            feature = "layerstacks-512x15x32"
        )
    ))]
    #[test]
    fn effect_bucket_e4_alias_matches_canonical_header_evaluation() {
        use crate::nnue::evaluator::NNUEEvaluator;
        use crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks;

        #[cfg(feature = "nnue-runtime-dimensions")]
        const L1: usize = 2;
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        const L1: usize = 512;

        fn replace_architecture(bytes: &mut Vec<u8>, architecture: &str) {
            let original_len =
                u32::from_le_bytes(bytes[8..12].try_into().expect("architecture size"));
            let original_end = 12 + usize::try_from(original_len).expect("architecture length");
            let replacement_len = u32::try_from(architecture.len()).expect("replacement length");
            bytes.splice(
                8..original_end,
                replacement_len.to_le_bytes().into_iter().chain(architecture.bytes()),
            );
        }

        fn evaluate(bytes: &[u8], pos: &Position) -> Value {
            let network = NNUENetwork::from_bytes(bytes).expect("effect bucket network");
            assert!(network.is_layer_stacks());
            let mut evaluator = NNUEEvaluator::new_with_position(Arc::new(network), pos);
            evaluator.evaluate(pos)
        }

        let routing_guard = crate::nnue::network::layer_stack_routing_test_guard();
        let input_dimensions = crate::nnue::EffectBucketConfig::KINGFIXED_2X2.dimensions();
        let synthetic =
            build_synthetic_layer_stacks("HalfKaHmMerged", input_dimensions, L1, 16, 32, 1);
        let mut bytes = synthetic.bytes;
        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 1, Some(1))
            .expect("routing");
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).expect("hirate");

        let canonical_arch = format!(
            "Features=HalfKaHmMerged[{input_dimensions}->{L1}x2],EffectBucket=2x2fixed,l2=16,l3=32"
        );
        replace_architecture(&mut bytes, &canonical_arch);
        let canonical_value = evaluate(&bytes, &pos);

        let alias_arch =
            format!("Features=HalfKaHmMerged[{input_dimensions}->{L1}x2],E4=4xfixed,l2=16,l3=32");
        replace_architecture(&mut bytes, &alias_arch);
        assert_eq!(evaluate(&bytes, &pos), canonical_value);

        reset_layer_stack_progress_buckets();
        drop(routing_guard);
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "ft-halfka_hm_merged",
        feature = "layerstacks-512x15x32",
        not(feature = "nnue-runtime-dimensions"),
        not(feature = "nnue-psqt"),
        not(feature = "nnue-threat"),
        not(feature = "nnue-effect-bucket")
    ))]
    #[test]
    fn const_generic_layer_stacks_applies_all_net_delta_kinds() {
        let routing_guard = crate::nnue::network::layer_stack_routing_test_guard();
        use crate::nnue::constants::HALFKA_HM_DIMENSIONS;
        use crate::nnue::evaluator::NNUEEvaluator;
        use crate::nnue::net_bin_layout::apply_deltas;
        use crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks;
        use crate::nnue::net_delta::{NetCoefficientId, NetDelta, NetTensorKind};

        reset_layer_stack_progress_kpabs_weights();
        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 4, Some(4))
            .expect("routing");
        let synthetic =
            build_synthetic_layer_stacks("HalfKaHmMerged", HALFKA_HM_DIMENSIONS, 512, 16, 32, 4);
        assert_eq!(synthetic.buckets.len(), 4);
        assert!(synthetic.ft_biases < synthetic.buckets[0].l2_weights);
        assert!(synthetic.buckets[0].l2_weights < synthetic.buckets[0].output_bias);
        assert!(synthetic.buckets[0].output_bias < synthetic.buckets[0].output_weights);
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).expect("hirate");
        let selected_bucket = compute_layer_stack_progresskpabs_bucket_index(
            &pos,
            pos.side_to_move(),
            &get_layer_stack_progress_kpabs_weights(),
            4,
        );
        assert_eq!(selected_bucket, 2);

        let evaluate = |deltas: &[NetDelta]| {
            let mut network = NNUENetwork::from_bytes(&synthetic.bytes).expect("synthetic net");
            network.apply_net_deltas(deltas).expect("apply deltas");
            let mut evaluator = NNUEEvaluator::new_with_position(Arc::new(network), &pos);
            evaluator.evaluate(&pos)
        };
        let baseline = evaluate(&[]);
        let cases = [
            (
                NetCoefficientId {
                    kind: NetTensorKind::OutputWeight,
                    bucket: Some(selected_bucket),
                    index: 0,
                },
                64,
            ),
            (
                NetCoefficientId {
                    kind: NetTensorKind::OutputBias,
                    bucket: Some(selected_bucket),
                    index: 0,
                },
                256,
            ),
            (
                NetCoefficientId {
                    kind: NetTensorKind::FtBias,
                    bucket: None,
                    index: 0,
                },
                48,
            ),
            (
                NetCoefficientId {
                    kind: NetTensorKind::L2Weight,
                    bucket: Some(selected_bucket),
                    index: 15,
                },
                64,
            ),
        ];
        let mut all_deltas = Vec::new();
        for (id, delta) in cases {
            let base_network = NNUENetwork::from_bytes(&synthetic.bytes).expect("synthetic net");
            let base = base_network.net_coefficient(&id).expect("coefficient");
            let net_delta = NetDelta {
                id: id.clone(),
                delta,
            };
            let mut network = NNUENetwork::from_bytes(&synthetic.bytes).expect("synthetic net");
            let report =
                network.apply_net_deltas(std::slice::from_ref(&net_delta)).expect("apply delta");
            assert_eq!(report.applied, 1);
            assert_eq!(report.clamped, 0);
            assert_eq!(network.net_coefficient(&id).expect("coefficient"), base + delta);

            let from_delta = evaluate(std::slice::from_ref(&net_delta));
            assert_ne!(
                from_delta,
                baseline,
                "{}: baseline={baseline:?}, from_delta={from_delta:?}",
                id.usi_name()
            );
            all_deltas.push(net_delta);
        }
        let from_runtime_deltas = evaluate(&all_deltas);
        let mut input = std::io::Cursor::new(&synthetic.bytes);
        let mut patched = Vec::new();
        let report = apply_deltas(&mut input, &mut patched, &all_deltas).expect("patch net bytes");
        let patched_network = NNUENetwork::from_bytes(&patched).expect("patched net");
        let mut patched_evaluator =
            NNUEEvaluator::new_with_position(Arc::new(patched_network), &pos);
        assert_eq!(patched_evaluator.evaluate(&pos), from_runtime_deltas);
        assert_eq!(report.applied, all_deltas.len());
        assert_eq!(report.clamped, 0);
        reset_layer_stack_progress_buckets();
        reset_layer_stack_progress_kpabs_weights();

        drop(routing_guard);
    }

    // halfkx-arch 無効ビルドでは HalfKX モデルの load 自体が拒否される。
    #[cfg(any(feature = "halfkx-arch", feature = "nnue-runtime-dimensions"))]
    #[test]
    fn halfkp_loader_override_respects_payload() {
        use super::super::network_halfkp::{HalfKP256CReLU, halfkp_loader_fixture};
        use std::io::Cursor;
        let arch = "Features=HalfKA(Friend)[125388->256x2],l2=32,l3=32";
        let bytes = halfkp_loader_fixture(256, arch);
        let network = NNUENetwork::read_with_architecture_override(
            &mut Cursor::new(&bytes),
            NNUEArchitectureOverride::HalfKP,
        )
        .expect("compatible HalfKP payload with wrong feature header");
        #[cfg(feature = "nnue-runtime-dimensions")]
        assert!(matches!(network, NNUENetwork::DynamicHalfKx(_)));
        let correct =
            halfkp_loader_fixture(256, "Features=HalfKP(Friend)[125388->256x2],l2=32,l3=32");
        assert!(
            NNUENetwork::read_with_architecture_override(
                &mut Cursor::new(&correct),
                NNUEArchitectureOverride::Auto
            )
            .is_ok()
        );

        let mut pos = crate::position::Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .unwrap();
        let fixed = HalfKP256CReLU::read(&mut Cursor::new(&bytes)).unwrap();
        let mut fixed_acc = crate::nnue::network_halfkp::AccumulatorHalfKP::<256>::new();
        fixed.refresh_accumulator(&pos, &mut fixed_acc);
        let mut evaluator =
            crate::nnue::NNUEEvaluator::new_with_position(std::sync::Arc::new(network), &pos);
        assert_eq!(evaluator.evaluate(&pos), fixed.evaluate(&pos, &fixed_acc));
        assert!(fixed.evaluate(&pos, &fixed_acc).raw() != 0);
        assert!(
            NNUENetwork::read_with_architecture_override(
                &mut Cursor::new(&bytes),
                NNUEArchitectureOverride::Auto
            )
            .is_err()
        );
        assert!(
            NNUENetwork::read_with_architecture_override(
                &mut Cursor::new(&bytes[..bytes.len() - 1]),
                NNUEArchitectureOverride::HalfKP
            )
            .is_err()
        );
        assert!(
            NNUENetwork::read_with_architecture_override(
                &mut Cursor::new(&bytes),
                NNUEArchitectureOverride::HalfKaSplit
            )
            .is_err()
        );
    }

    #[test]
    fn test_progress_bucket_thresholds_match_sigmoid() {
        // 浮動小数点演算の丸め差を含めて、sigmoid と閾値比較のバケット選択を照合する。
        let sigmoid_bucket = |sum: f32, n: usize| -> usize {
            let p = (1.0 / (1.0 + (-sum).exp())).clamp(0.0, 1.0);
            let raw = (p * n as f32).floor() as i32;
            raw.clamp(0, (n as i32) - 1) as usize
        };
        let sums = [
            f32::NEG_INFINITY,
            -10.0,
            -5.0,
            -3.0,
            -2.5,
            -1.5,
            -0.8,
            -0.3,
            0.0,
            0.3,
            0.8,
            1.5,
            2.5,
            3.0,
            5.0,
            10.0,
            f32::INFINITY,
        ];
        for &n in &[
            1usize,
            2,
            3,
            4,
            5,
            8,
            9,
            12,
            16,
            32,
            MAX_LAYER_STACK_BUCKETS,
        ] {
            for &sum in &sums {
                let want = sigmoid_bucket(sum, n);
                let got = progress_sum_to_bucket(sum, n);
                assert_eq!(want, got, "mismatch at n={n}, sum={sum}");
            }
        }
        // 閾値 t_k ちょうど での tie-break: sum = t_k ⇔ sigmoid(t_k) = k/N で
        // floor(k) と partition_point の結果はいずれも k になる。
        for n in 2..=MAX_LAYER_STACK_BUCKETS {
            for k in 1..n {
                let t_k = ((k as f32) / (n as f32 - k as f32)).ln();
                assert_eq!(
                    progress_sum_to_bucket(t_k, n),
                    k,
                    "tie-break failed at n={n}, k={k}, t_k={t_k}"
                );
            }
        }
    }

    /// LayerStack num_buckets-header layout の最小ヘッダを in-memory で作成
    ///
    /// `num_buckets` 検証の reject 経路を unit test するために、
    /// FT/LayerStack block を含まないヘッダだけの buffer を返す。
    /// load 側は header 検証で reject する想定なので、それ以降の block は不要。
    #[cfg(all(feature = "layerstack-arch", not(feature = "nnue-effect-bucket")))]
    fn build_num_buckets_header(num_buckets: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&NNUE_VERSION_LAYERSTACK_NUM_BUCKETS.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes()); // network_hash (dummy)
        #[cfg(not(ls_dense_concat))]
        let (l1, l2, l3) = [
            (cfg!(feature = "layerstacks-1536x15x32"), (1536, 16, 32)),
            (cfg!(feature = "layerstacks-1536x31x32"), (1536, 32, 32)),
            (cfg!(feature = "layerstacks-768x15x32"), (768, 16, 32)),
            (cfg!(feature = "layerstacks-768x7x32"), (768, 8, 32)),
            (cfg!(feature = "layerstacks-512x15x32"), (512, 16, 32)),
            (cfg!(feature = "layerstacks-1024x15x32"), (1024, 16, 32)),
            (cfg!(feature = "layerstacks-3072x15x32"), (3072, 16, 32)),
            (cfg!(feature = "layerstacks-1024x15x64"), (1024, 16, 64)),
            (cfg!(feature = "layerstacks-2304x15x64"), (2304, 16, 64)),
            (cfg!(feature = "layerstacks-3072x15x64"), (3072, 16, 64)),
            (cfg!(feature = "layerstacks-1536x15x64"), (1536, 16, 64)),
        ]
        .into_iter()
        .find_map(|(enabled, dims)| enabled.then_some(dims))
        .unwrap_or((1536, 16, 32));
        #[cfg(not(ls_dense_concat))]
        let (ft, input) = [
            (cfg!(feature = "ft-halfka_hm_merged"), ("HalfKaHmMerged", 73305)),
            (cfg!(feature = "ft-halfka_hm_split"), ("HalfKaHmSplit", 76950)),
            (cfg!(feature = "ft-halfka_merged"), ("HalfKaMerged", 131949)),
            (cfg!(feature = "ft-halfka_split"), ("HalfKaSplit", 138510)),
            (cfg!(feature = "ft-halfkp"), ("HalfKP", 125388)),
        ]
        .into_iter()
        .find_map(|(enabled, ft)| enabled.then_some(ft))
        .unwrap_or(("HalfKaHmMerged", 73305));
        #[cfg(not(ls_dense_concat))]
        let arch = format!(
            "Features={ft}(Friend)[{input}->{l1}x2],LayerStacks,l2={l2},l3={l3},FV_SCALE=28"
        );
        #[cfg(ls_dense_concat)]
        let arch = super::super::dense_concat_tests::dense_concat_arch(
            super::super::dense_concat::DENSE_CONCAT_FT,
            16,
            64,
        );
        bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
        bytes.extend_from_slice(arch.as_bytes());
        bytes.extend_from_slice(&num_buckets.to_le_bytes());
        bytes
    }

    #[cfg(all(
        feature = "nnue-runtime-dimensions",
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged",
        not(feature = "nnue-effect-bucket")
    ))]
    #[test]
    fn static_slot_is_used_only_for_supported_dimensions_without_psqt() {
        let uses_static_slot = |l1: usize, suffix: &str| {
            let arch =
                format!("Features=HalfKaHmMerged[73305->{l1}x2],LayerStacks,l2=16,l3=32{suffix}");
            let mut bytes = Vec::new();
            for value in [NNUE_VERSION_LAYERSTACK_NUM_BUCKETS, 0, arch.len() as u32] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes.extend_from_slice(arch.as_bytes());
            bytes.extend_from_slice(&9u32.to_le_bytes());
            layer_stacks_uses_static_slot(
                &mut io::Cursor::new(bytes),
                NNUEArchitectureOverride::Auto,
                false,
            )
            .unwrap()
        };
        assert!(uses_static_slot(1536, ""));
        assert!(!uses_static_slot(1536, ",PSQT=9"));
        assert!(!uses_static_slot(128, ""));
    }

    #[cfg(feature = "nnue-runtime-dimensions")]
    #[test]
    fn legacy_effect_bucket_auto_dispatches_to_dynamic_layer_stacks() {
        let arch = b"Features=HalfKaHmMerged(Friend)[293220->2x2],EffectBucket=2x2fixed,l2=2,l3=1";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&NNUE_VERSION_HALFKA.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
        bytes.extend_from_slice(arch);

        // The truncated payload must get as far as the LayerStacks reader. Before the dispatch
        // fix it was rejected earlier by DynamicHalfKx as an unsupported feature set.
        let err = match NNUENetwork::from_bytes(&bytes) {
            Ok(_) => panic!("truncated legacy EffectBucket model must fail"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{err}");
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x64",
        feature = "ft-halfka_hm_merged",
        not(any(
            feature = "nnue-runtime-dimensions",
            feature = "layerstacks-1536x15x32",
            feature = "nnue-effect-bucket",
            ls_dense_concat,
        )),
    ))]
    #[test]
    fn layer_stacks_fixed_reports_unsupported_dimensions_only() {
        use crate::nnue::unsupported_static_layer_stacks_dimensions;

        let header = |l3: usize, buckets: u32| {
            let arch =
                format!("Features=HalfKaHmMerged(Friend)[73305->1536x2],LayerStacks,l2=16,l3={l3}");
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&NNUE_VERSION_LAYERSTACK_NUM_BUCKETS.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
            bytes.extend_from_slice(arch.as_bytes());
            bytes.extend_from_slice(&buckets.to_le_bytes());
            bytes
        };
        let load_error = |bytes: &[u8]| match NNUENetwork::read_with_architecture_override(
            &mut Cursor::new(bytes),
            NNUEArchitectureOverride::Auto,
        ) {
            Err(error) => error,
            Ok(_) => panic!("header-only input must not load"),
        };
        let rejected = load_error(&header(32, 1));
        assert_eq!(rejected.kind(), io::ErrorKind::InvalidData);
        assert_eq!(unsupported_static_layer_stacks_dimensions(&rejected), Some((1536, 16, 32)));
        assert_eq!(
            rejected.to_string(),
            "Unsupported LayerStacks architecture: 1536x16x32 (build サイズ名は中央の数から shortcut の 1 を除いて数える)"
        );
        let same_text = io::Error::new(rejected.kind(), rejected.to_string());
        assert_eq!(unsupported_static_layer_stacks_dimensions(&same_text), None);

        let mut truncated_hash = header(64, 1);
        truncated_hash.extend_from_slice(&[0, 0]);
        let truncated = load_error(&truncated_hash);
        assert_eq!(truncated.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(unsupported_static_layer_stacks_dimensions(&truncated), None);

        let malformed = load_error(&header(64, 0));
        assert_eq!(malformed.kind(), io::ErrorKind::InvalidData);
        assert!(malformed.to_string().contains("num_buckets=0"));
        assert_eq!(unsupported_static_layer_stacks_dimensions(&malformed), None);
        // 現在の実行ファイルはディレクトリではないので、子のパスは開けない。
        let path = std::env::current_exe().unwrap().join("model.nnue");
        let open_kind = File::open(&path).unwrap_err().kind();
        let Err(open) = NNUENetwork::load(&path) else {
            panic!("a file cannot contain a subpath");
        };
        assert_eq!(open.kind(), open_kind);
        assert_eq!(unsupported_static_layer_stacks_dimensions(&open), None);
    }

    /// num_buckets-header layout で `num_buckets = 0` / 上限超過の値は
    /// `InvalidData` で reject される
    // effect bucket build の LayerStacks reader は `EffectBucket=` token を要求するため、
    // 非 EffectBucket arch の num_buckets header はこのテスト対象外。
    #[cfg(all(feature = "layerstack-arch", not(feature = "nnue-effect-bucket")))]
    #[test]
    fn test_layer_stack_num_buckets_out_of_range_rejected() {
        for &n in &[0u32, (MAX_LAYER_STACK_BUCKETS as u32) + 1, 100, 1024] {
            let bytes = build_num_buckets_header(n);
            let err = match NNUENetwork::from_bytes(&bytes) {
                Ok(_) => panic!(
                    "num_buckets={n} は reject されるべき (許容範囲 1..={MAX_LAYER_STACK_BUCKETS})"
                ),
                Err(e) => e,
            };
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "n={n}");
            let msg = err.to_string();
            assert!(
                msg.contains("num_buckets") || msg.contains(&n.to_string()),
                "n={n} のエラーメッセージに num_buckets / 値が含まれていない: {msg}"
            );
        }
    }

    /// 係数と手順を変えながら、並べ替えた和で選ぶ bucket を全駒から計算した bucket と比べる。
    #[test]
    fn reordered_progress_sum_selects_same_bucket() {
        use crate::movegen::{MoveList, generate_legal};
        use crate::nnue::constants::DEFAULT_NUM_BUCKETS;

        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut near_threshold = 0;
        // 小さい係数では和が中央の閾値 0 に集まり、足し直す経路を通りやすい。
        for scale in [1e-6f32, 0.3, 4.0] {
            let mut coefficients = vec![0.0f32; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS];
            for (i, w) in coefficients.iter_mut().enumerate() {
                if i % FE_OLD_END != 0 {
                    *w = scale * ((next() % 20001) as f32 / 10000.0 - 1.0);
                }
            }
            let weights = ProgressKpAbsWeights::new(Arc::from(coefficients));
            assert!(weights.margin.is_finite());
            for sfen in [
                SFEN_HIRATE,
                // 二枚落ち。駒番号の一部に駒が無い。
                "lnsgkgsnl/9/ppppppppp/9/9/9/PPPPPPPPP/9/LNSGKGSNL w - 1",
            ] {
                for _ in 0..20 {
                    let mut pos = Position::new();
                    pos.set_sfen(sfen).unwrap();
                    for _ in 0..100 {
                        let exact = compute_progresskpabs_sum(&pos, &weights);
                        let sum = weights.reordered_sum(&pos);
                        assert!((exact - sum).abs() <= weights.margin, "{exact} {sum}");
                        let expected = progress_sum_to_bucket(exact, DEFAULT_NUM_BUCKETS);
                        assert_eq!(weights.bucket_index(&pos, DEFAULT_NUM_BUCKETS), expected);
                        near_threshold += usize::from(
                            progress_sum_to_bucket(sum - weights.margin, DEFAULT_NUM_BUCKETS)
                                != progress_sum_to_bucket(
                                    sum + weights.margin,
                                    DEFAULT_NUM_BUCKETS,
                                ),
                        );
                        let mut moves = MoveList::new();
                        generate_legal(&pos, &mut moves);
                        if moves.is_empty() {
                            break;
                        }
                        let mv = moves.as_slice()[next() as usize % moves.len()];
                        let gives_check = pos.gives_check(mv);
                        pos.do_move(mv, gives_check);
                    }
                }
            }
        }
        assert!(near_threshold > 0, "足し直す経路を通っていない");
    }

    #[test]
    fn unusable_progress_coefficients_always_use_exact_sum() {
        // 二枚落ち。駒の無い駒番号は係数 0 番を指す。
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/9/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL w - 1")
            .unwrap();
        for (index, value) in [
            (0, 0.5),
            (0, f32::NAN),
            (3 * FE_OLD_END, 0.5),
            (7, f32::NAN),
            (7, f32::INFINITY),
        ] {
            let mut coefficients = vec![0.0f32; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS];
            coefficients[index] = value;
            let weights = ProgressKpAbsWeights::new(Arc::from(coefficients));
            assert_eq!(weights.margin, f32::INFINITY);
            let sum = compute_progresskpabs_sum(&pos, &weights);
            assert_eq!(weights.bucket_index(&pos, 8), progress_sum_to_bucket(sum, 8));
        }
        // 全行の 0 番だけが NaN なら、駒の無い駒番号を読まない和は 0 のままになる。
        let mut coefficients = vec![0.0f32; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS];
        for row in coefficients.chunks_mut(FE_OLD_END) {
            row[0] = f32::NAN;
        }
        let weights = ProgressKpAbsWeights::new(Arc::from(coefficients));
        assert_eq!(weights.bucket_index(&pos, 8), 4);
    }
}
