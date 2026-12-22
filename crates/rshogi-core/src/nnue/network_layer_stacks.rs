//! NetworkLayerStacks - LayerStacksアーキテクチャのNNUEネットワーク
//!
//! 5 種類の FT (HalfKp / HalfKaSplit / HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged)
//! いずれかを `LsFeatureSpec` 経由で受け取り、LayerStacks 構造の NNUE を実装する。
//! nnue-pytorch で学習したファイルを読み込み、評価を行う。
//!
//! ## アーキテクチャ
//!
//! ```text
//! Feature Transformer (FT::DIMENSIONS 次元): → L1 (各視点)
//! 視点結合: 両視点を連結 → L1*2
//! SqrClippedReLU: L1*2 → L1
//! LayerStacks (選択した bucket ごとのスタック):
//!   L1: L1 → LS_L1_OUT
//!   SqrReLU + concat: LS_L2_IN (= 2 * (LS_L1_OUT - 1))
//!   L2: LS_L2_IN → 32
//!   Output: 32 → 1 + skip
//! ```
//!
//! ## バケット選択
//!
//! ネット内の `ls_bucket=` で bucket を選ぶ。spec がなければ `LS_BUCKET_MODE` を使う。

use super::accumulator::Aligned;
use super::accumulator_layer_stacks::{AccumulatorLayerStacks, AccumulatorStackLayerStacks};
use super::bucket_spec::BucketRouting;
#[cfg(feature = "nnue-effect-bucket")]
use super::constants::HALFKA_EFFECT_BUCKET_DIMENSIONS;
use super::constants::NNUE_PYTORCH_L3;
use super::constants::{
    DEFAULT_NUM_BUCKETS, FV_SCALE_HALFKA, MAX_ARCH_LEN, MAX_LAYER_STACK_BUCKETS,
    NNUE_VERSION_HALFKA, NNUE_VERSION_LAYERSTACK_NUM_BUCKETS,
};
#[cfg(feature = "layerstacks-768x7x32")]
use super::constants::{LAYER_STACK_8X32_L1_OUT, LAYER_STACK_8X32_L2_IN};
#[cfg(any(
    feature = "layerstacks-1536x15x32",
    feature = "layerstacks-768x15x32",
    feature = "layerstacks-512x15x32",
    feature = "layerstacks-1024x15x32",
    feature = "layerstacks-3072x15x32",
    feature = "layerstacks-1024x15x64",
    ls_dense_concat_dedicated,
    feature = "layerstacks-2304x15x64",
    feature = "layerstacks-3072x15x64",
    feature = "layerstacks-1536x15x64"
))]
use super::constants::{LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN};
#[cfg(feature = "layerstacks-1536x31x32")]
use super::constants::{LAYER_STACK_32X32_L1_OUT, LAYER_STACK_32X32_L2_IN};
#[cfg(ls_dense_concat)]
use super::dense_concat::{DENSE_CONCAT_FT, DenseConcatLayerStacks};
use super::feature_transformer_layer_stacks::FeatureTransformerLayerStacks;
#[cfg(not(ls_dense_concat))]
use super::layer_stacks::LayerStacks;
#[cfg(test)]
use super::layer_stacks::sqr_clipped_relu_transform;
use super::layer_stacks::{
    FtQuantization, LsSaturationCounts, sqr_clipped_relu_transform_quantized,
};
#[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
use super::layers::AffineTransform;
#[cfg(feature = "ft-halfka_hm_merged")]
use super::ls_feature_spec::HalfKaHmMergedSpec;
#[cfg(feature = "ft-halfka_hm_split")]
use super::ls_feature_spec::HalfKaHmSplitSpec;
#[cfg(feature = "ft-halfka_merged")]
use super::ls_feature_spec::HalfKaMergedSpec;
#[cfg(feature = "ft-halfka_split")]
use super::ls_feature_spec::HalfKaSplitSpec;
#[cfg(feature = "ft-halfkp")]
use super::ls_feature_spec::HalfKpSpec;
use super::ls_feature_spec::LsFeatureSpec;
#[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
use super::net_delta::{
    NetCoefficientId, NetTensorKind, NetTensorShape, add_i16_delta, add_i32_delta,
};
use super::network::{
    LayerStackBucketMode, compute_layer_stack_progresskpabs_bucket_index, get_fv_scale_override,
    get_layer_stack_bucket_mode, get_layer_stack_progress_buckets,
    get_layer_stack_progress_kpabs_weights, parse_fv_scale_from_arch,
};
#[cfg(feature = "nnue-effect-bucket")]
use super::{EFFECT_BUCKET_KING_BUCKETED, EFFECT_BUCKET_NB};
use crate::position::Position;
use crate::types::{Color, Value};
#[cfg(feature = "diagnostics")]
use log::info;
use std::fs::File;
#[cfg(feature = "layerstack-arch")]
use std::io::SeekFrom;
use std::io::{self, BufReader, Cursor, Read, Seek};
use std::marker::PhantomData;
use std::path::Path;

#[derive(Debug)]
struct UnsupportedStaticLayerStacksDimensions(usize, usize, usize);

impl std::fmt::Display for UnsupportedStaticLayerStacksDimensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(l1, l2, l3) = self;
        write!(
            f,
            "Unsupported LayerStacks architecture: {l1}x{l2}x{l3} \
             (build サイズ名は中央の数から shortcut の 1 を除いて数える)"
        )
    }
}

impl std::error::Error for UnsupportedStaticLayerStacksDimensions {}

/// 静的 LayerStacks ローダーが次元の組をサポートしていない場合だけ、拒否した (L1, L2, L3) を返す。
/// L2 は shortcut を含む。壊れた入力や入出力エラーの判定には使えない。
pub fn unsupported_static_layer_stacks_dimensions(
    error: &io::Error,
) -> Option<(usize, usize, usize)> {
    let &UnsupportedStaticLayerStacksDimensions(l1, l2, l3) = error.get_ref()?.downcast_ref()?;
    Some((l1, l2, l3))
}

#[inline]
fn compute_layer_stacks_bucket_index(
    pos: &Position,
    side_to_move: Color,
    num_buckets: usize,
) -> usize {
    compute_layer_stacks_bucket_index_with_q16(pos, side_to_move, num_buckets, || {
        super::progress_q16::configured_progress_q16_bucket(pos, num_buckets)
    })
}

/// bucket mode を一度だけ読み、Q16 の場合だけ指定した計算経路を使う。
#[inline]
pub(crate) fn compute_layer_stacks_bucket_index_with_q16(
    pos: &Position,
    side_to_move: Color,
    num_buckets: usize,
    q16_bucket: impl FnOnce() -> usize,
) -> usize {
    match get_layer_stack_bucket_mode() {
        LayerStackBucketMode::KingRank9 => {
            compute_layer_stack_kingrank9_bucket_index(pos, side_to_move, num_buckets)
        }
        LayerStackBucketMode::ProgressKPAbsQ16 => q16_bucket(),
        LayerStackBucketMode::ProgressKPAbs => {
            let weights = get_layer_stack_progress_kpabs_weights();
            let routing_buckets = get_layer_stack_progress_buckets()
                .expect("LayerStacks progress routing is not configured");
            assert!(
                routing_buckets <= num_buckets,
                "LayerStacks progress routing uses {routing_buckets} buckets, but the network stores only {num_buckets}"
            );
            compute_layer_stack_progresskpabs_bucket_index(
                pos,
                side_to_move,
                &weights,
                routing_buckets,
            )
        }
    }
}

/// 両玉の相対段から bucket index を計算する。
///
/// `num_buckets` は 9 でなければならない。USI は `isready` で事前検証する。
#[inline]
pub fn compute_layer_stack_kingrank9_bucket_index(
    pos: &Position,
    side_to_move: Color,
    num_buckets: usize,
) -> usize {
    assert_eq!(num_buckets, 9, "kingrank9 requires exactly 9 stored buckets");
    const F_TO_INDEX: [usize; 9] = [0, 0, 0, 3, 3, 3, 6, 6, 6];
    const E_TO_INDEX: [usize; 9] = [0, 0, 0, 1, 1, 1, 2, 2, 2];

    let f_king = pos.king_square(side_to_move);
    let e_king = pos.king_square(!side_to_move);
    let f_rank = if side_to_move == Color::Black {
        f_king.rank().index()
    } else {
        f_king.inverse().rank().index()
    };
    let e_rank = if side_to_move == Color::Black {
        e_king.inverse().rank().index()
    } else {
        e_king.rank().index()
    };

    F_TO_INDEX[f_rank] + E_TO_INDEX[e_rank]
}

/// 駒と Threat の accumulator の要素和 (SIMD 最適化)。
///
/// Threat が L1 より狭いとき、Threat の値は各視点の半分の先頭 `threat_half` 列にだけあり、
/// 残りの列は駒の値を写すだけになる (`threat_width::value` と同じ対応)。
#[cfg(feature = "nnue-threat")]
#[inline]
fn add_i16_arrays<const L1: usize>(
    dst: &mut [i16; L1],
    a: &[i16; L1],
    b: &super::threat_width::ThreatAccumulation<L1>,
) {
    let half = L1 / 2;
    let threat_half = b.len().min(L1) / 2;
    if !L1.is_multiple_of(2) || !half.is_multiple_of(16) || !threat_half.is_multiple_of(16) {
        for i in 0..L1 {
            dst[i] = a[i].wrapping_add(super::threat_width::value::<L1>(b, i));
        }
        return;
    }
    for (column, threat_column) in [(0, 0), (half, threat_half)] {
        add_i16_segment(
            &mut dst[column..column + threat_half],
            &a[column..column + threat_half],
            &b[threat_column..threat_column + threat_half],
        );
        dst[column + threat_half..column + half]
            .copy_from_slice(&a[column + threat_half..column + half]);
    }
}

/// `dst[i] = a[i] + b[i]` (長さは 16 の倍数)
#[cfg(feature = "nnue-threat")]
#[inline]
fn add_i16_segment(dst: &mut [i16], a: &[i16], b: &[i16]) {
    assert!(dst.len() == a.len() && dst.len() == b.len() && dst.len().is_multiple_of(16));
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    {
        // SAFETY: 3 つのスライスは同じ長さで、長さは 16 の倍数 (直前の assert で確かめている)。
        // 16 要素単位の非整列 load/store は各スライスの範囲内に収まる。
        unsafe {
            use std::arch::x86_64::*;
            let dst_ptr = dst.as_mut_ptr();
            let a_ptr = a.as_ptr();
            let b_ptr = b.as_ptr();
            for i in 0..dst.len() / 16 {
                let va = _mm256_loadu_si256(a_ptr.add(i * 16).cast());
                let vb = _mm256_loadu_si256(b_ptr.add(i * 16).cast());
                _mm256_storeu_si256(dst_ptr.add(i * 16).cast(), _mm256_add_epi16(va, vb));
            }
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    for ((d, &x), &y) in dst.iter_mut().zip(a).zip(b) {
        *d = x.wrapping_add(y);
    }
}

#[inline]
pub(super) fn with_combined_accumulators<const L1: usize, R>(
    acc: &AccumulatorLayerStacks<L1>,
    side_to_move: Color,
    #[cfg(feature = "nnue-threat")] has_threat: bool,
    f: impl FnOnce(&[i16; L1], &[i16; L1]) -> R,
) -> R {
    let (us, them) = if side_to_move == Color::Black {
        (acc.get(0), acc.get(1))
    } else {
        (acc.get(1), acc.get(0))
    };
    #[cfg(feature = "nnue-threat")]
    if has_threat {
        let (us_threat, them_threat) = if side_to_move == Color::Black {
            (acc.get_threat(0), acc.get_threat(1))
        } else {
            (acc.get_threat(1), acc.get_threat(0))
        };
        let mut us_combined = Aligned([0i16; L1]);
        let mut them_combined = Aligned([0i16; L1]);
        add_i16_arrays(&mut us_combined.0, us, us_threat);
        add_i16_arrays(&mut them_combined.0, them, them_threat);
        return f(&us_combined.0, &them_combined.0);
    }
    f(us, them)
}

/// 両視点の駒 (と Threat) の accumulator から、評価に使う L1 入力を作る。
///
/// AVX-512 の融合カーネルを使わないときの評価経路で使う。AVX2 では Threat を合算した配列を
/// 作らず、変換の中で足す。
#[inline]
pub(super) fn transform_accumulators<const L1: usize, const QA: i16, const SHIFT: i32>(
    acc: &AccumulatorLayerStacks<L1>,
    side_to_move: Color,
    #[cfg(feature = "nnue-threat")] has_threat: bool,
) -> Aligned<[u8; L1]> {
    #[cfg(all(
        feature = "nnue-threat",
        target_arch = "x86_64",
        target_feature = "avx2",
        not(all(target_feature = "avx512f", target_feature = "avx512bw"))
    ))]
    if has_threat && super::layer_stacks::threat_transform_supported::<L1>() {
        let (us, them) = (side_to_move as usize, (!side_to_move) as usize);
        return super::layer_stacks::sqr_clipped_relu_new_with_threat::<L1, QA, SHIFT>(
            acc.get(us),
            acc.get(them),
            acc.get_threat(us),
            acc.get_threat(them),
        );
    }
    with_combined_accumulators(
        acc,
        side_to_move,
        #[cfg(feature = "nnue-threat")]
        has_threat,
        super::layer_stacks::sqr_clipped_relu_new_quantized::<L1, QA, SHIFT>,
    )
}

/// LayerStacksアーキテクチャのNNUEネットワーク
///
/// `FT` は LS の Feature Transformer 軸 (5 種類のうち 1 つ) を表す marker type。
/// FT::DIMENSIONS 次元 + L1 次元 Feature Transformer + `num_buckets` 個の bucket
/// による LayerStacks。`num_buckets` は net file の header から読まれる。
#[derive(Clone)]
pub struct NetworkLayerStacks<
    const L1: usize,
    const LS_L1_OUT: usize,
    const LS_L2_IN: usize,
    const LS_L2_PADDED_INPUT: usize,
    FT: LsFeatureSpec,
    const LS_L2_OUT: usize = NNUE_PYTORCH_L3,
> {
    /// Feature Transformer (FT::DIMENSIONS → L1)
    pub feature_transformer: FeatureTransformerLayerStacks<L1, FT>,
    /// LayerStacks (`num_buckets` 個の bucket)
    #[cfg(not(ls_dense_concat))]
    pub layer_stacks: LayerStacks<L1, LS_L1_OUT, LS_L2_IN, LS_L2_PADDED_INPUT, LS_L2_OUT>,
    /// DenseConcat の bucket 集合。
    #[cfg(ls_dense_concat)]
    pub layer_stacks: DenseConcatLayerStacks<L1, LS_L1_OUT, LS_L2_OUT>,
    /// 評価値スケーリング係数（アーキテクチャ文字列から取得、USIオプションでオーバーライド可）
    pub fv_scale: i32,
    /// bucket 数 (= net file の `num_buckets` field、legacy `.bin` は 9)
    pub num_buckets: usize,
    bucket_routing: BucketRouting,
    ft_quantization: FtQuantization,
    _ft: PhantomData<FT>,
}

impl<
    const L1: usize,
    const LS_L1_OUT: usize,
    const LS_L2_IN: usize,
    const LS_L2_PADDED_INPUT: usize,
    FT: LsFeatureSpec,
    const LS_L2_OUT: usize,
> NetworkLayerStacks<L1, LS_L1_OUT, LS_L2_IN, LS_L2_PADDED_INPUT, FT, LS_L2_OUT>
{
    /// ファイルから読み込み
    pub fn load<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path.as_ref())?;
        let mut reader = BufReader::new(file);
        #[cfg(feature = "prepacked-nnue")]
        if super::prepacked::PackedModel::is_packed(&mut reader)? {
            let packed = super::prepacked::PackedModel::open(path.as_ref())?;
            let net = Self::read_with_source(&mut packed.metadata()?, None, Some(&packed))?;
            packed.finish()?;
            return Ok(net);
        }
        Self::read(&mut reader)
    }

    /// リーダーから読み込み（PSQT は arch_str から自動検出）
    pub fn read<R: Read + Seek>(reader: &mut R) -> io::Result<Self> {
        Self::read_with_options(reader, None)
    }

    /// リーダーから読み込み（PSQT オーバーライドオプション付き）
    ///
    /// `psqt_override`:
    /// - `None`: arch_str から自動検出（デフォルト）
    /// - `Some(true)`: arch_str を無視して PSQT ブロックを読む
    /// - `Some(false)`: arch_str を無視して PSQT ブロックを読まない
    pub fn read_with_options<R: Read + Seek>(
        reader: &mut R,
        psqt_override: Option<bool>,
    ) -> io::Result<Self> {
        Self::read_with_source(
            reader,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    pub(super) fn read_with_source<R: Read + Seek>(
        reader: &mut R,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        let mut buf4 = [0u8; 4];

        // version（呼び出し元 NNUENetwork::read で大枠の受理範囲を確認済み）
        // ここでは LayerStack として受理する 2 つ:
        // - `NNUE_VERSION_HALFKA` (= `0x7AF32F20`): num_buckets field 無し、格納数は 9
        // - `NNUE_VERSION_LAYERSTACK_NUM_BUCKETS` (= `0x7AF32F21`): arch_str 直後に
        //   格納 bucket 数を示す num_buckets u32 field を持つ self-describing layout
        // version は binary layout の判別にだけ使い、推論 routing の意味論は決めない。
        //
        // HalfKP version `NNUE_VERSION (0x7AF32F16)` を `NNUE_ARCHITECTURE=LayerStacks`
        // override 経由で本関数に渡されるケースの防衛: silent な偽 9-bucket 読込を
        // 避けるため、ここで明示的に reject する。
        reader.read_exact(&mut buf4)?;
        let version = u32::from_le_bytes(buf4);
        if version != NNUE_VERSION_HALFKA && version != NNUE_VERSION_LAYERSTACK_NUM_BUCKETS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "LayerStack reader expected version {NNUE_VERSION_HALFKA:#x} (legacy, \
                     implicit num_buckets=9) or {NNUE_VERSION_LAYERSTACK_NUM_BUCKETS:#x} \
                     (self-describing with num_buckets header), got {version:#x}. \
                     Non-LayerStack `.bin` cannot be dispatched to LayerStacks even via \
                     `NNUE_ARCHITECTURE=LayerStacks` override."
                ),
            ));
        }
        let has_num_buckets_field = version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS;

        // 構造ハッシュ
        reader.read_exact(&mut buf4)?;

        // アーキテクチャ文字列を読み込み
        reader.read_exact(&mut buf4)?;
        let arch_len = u32::from_le_bytes(buf4) as usize;
        if arch_len == 0 || arch_len > MAX_ARCH_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid arch string length: {arch_len} (max: {MAX_ARCH_LEN})"),
            ));
        }
        let mut arch = vec![0u8; arch_len];
        reader.read_exact(&mut arch)?;

        // アーキテクチャ文字列を解析
        let arch_str = String::from_utf8_lossy(&arch);
        validate_static_layer_stacks_head(&arch_str)?;
        let ft_quantization = FtQuantization::from_arch(&arch_str)?;
        #[cfg(all(feature = "prepacked-nnue", ls_dense_concat))]
        if packed.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Prepacked NNUE does not support Head=DenseConcat",
            ));
        }
        #[cfg(ls_dense_concat)]
        validate_dense_concat_dimensions(&arch_str, (L1, LS_L1_OUT, LS_L2_OUT))?;

        // num_buckets-header layout: u32 を arch_str 直後・ft_hash 直前に読む。
        // legacy: field 無し → DEFAULT_NUM_BUCKETS (9) として進める。
        // tatara `save_quantised` の write 順と対称 (version → network_hash →
        // arch_len → arch_str → num_buckets → ft_hash → FT/PSQT/LayerStack blocks)。
        let num_buckets = if has_num_buckets_field {
            reader.read_exact(&mut buf4)?;
            let n = u32::from_le_bytes(buf4) as usize;
            if n == 0 || n > MAX_LAYER_STACK_BUCKETS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "NNUE LayerStack num_buckets={n} out of range (1..={MAX_LAYER_STACK_BUCKETS}). \
                         Rebuild rshogi-core with a larger MAX_LAYER_STACK_BUCKETS if needed."
                    ),
                ));
            }
            n
        } else {
            DEFAULT_NUM_BUCKETS
        };
        let psqt_in_header = arch_str.contains("PSQT=");
        let has_psqt = psqt_override.unwrap_or(psqt_in_header);
        if psqt_in_header || has_psqt {
            super::net_bin_layout::validate_psqt_bucket_count(num_buckets)?;
        }
        let bucket_routing = BucketRouting::from_arch(&arch_str, num_buckets)?;

        #[cfg(feature = "nnue-effect-bucket")]
        {
            let model_config = super::spec::parse_effect_bucket_config(&arch_str).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "effect bucket build requires EffectBucket= or E4= token in arch string: {arch_str}"
                    ),
                )
            })?;
            if (model_config.nb, model_config.king_bucketed)
                != (EFFECT_BUCKET_NB, EFFECT_BUCKET_KING_BUCKETED)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "effect bucket config mismatch: model=({}x{}), engine=({}x{}). \
                         Use a model trained with the matching effect bucket config.",
                        model_config.nb,
                        if model_config.king_bucketed {
                            "bucketed"
                        } else {
                            "fixed"
                        },
                        EFFECT_BUCKET_NB,
                        if EFFECT_BUCKET_KING_BUCKETED {
                            "bucketed"
                        } else {
                            "fixed"
                        },
                    ),
                ));
            }
            let model_dims =
                super::spec::parse_feature_input_dimensions(&arch_str).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "effect bucket model is missing feature dimensions in arch string: {arch_str}"
                        ),
                    )
                })?;
            if model_dims != HALFKA_EFFECT_BUCKET_DIMENSIONS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "effect bucket input dimensions mismatch: model={model_dims}, engine={HALFKA_EFFECT_BUCKET_DIMENSIONS}"
                    ),
                ));
            }
        }
        #[cfg(not(feature = "nnue-effect-bucket"))]
        if matches!(
            super::spec::detect_layer_stacks_feature(&arch_str),
            Ok(super::spec::FeatureSet::HalfKaHmMergedEffectBucket)
        ) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "effect bucket model requires nnue-effect-bucket feature",
            ));
        }

        // FV_SCALE 検出
        let fv_scale = parse_fv_scale_from_arch(&arch_str).unwrap_or(FV_SCALE_HALFKA);

        let threat_dimensions =
            super::spec::validate_layer_stacks_architecture_header(&arch_str)
                .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;

        let pinned_pieces = super::spec::parse_pinned_pieces(&arch_str)?;
        if pinned_pieces && (!cfg!(feature = "king-features") || cfg!(feature = "threat-refresh")) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PinnedPieces requires a static full-Threat build with the king-features feature",
            ));
        }
        if pinned_pieces
            && (threat_dimensions.is_none()
                || arch_str
                    .split(',')
                    .any(|token| token.starts_with("ThreatProfile=") && token != "ThreatProfile=0"))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PinnedPieces requires full Threat",
            ));
        }
        #[cfg(feature = "nnue-threat")]
        if pinned_pieces && super::threat_exclusion::THREAT_PROFILE_ID != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PinnedPieces requires full Threat",
            ));
        }
        let threat_defended = super::spec::parse_threat_defended(&arch_str)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        if threat_defended && !cfg!(feature = "threat-refresh") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ThreatDefended requires a static threat-refresh build",
            ));
        }
        let model_threat_width = super::spec::parse_threat_width(&arch_str, L1)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        #[cfg(feature = "nnue-threat")]
        if threat_dimensions.is_some() && model_threat_width != super::threat_width::width(L1) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Threat width mismatch: model={model_threat_width}, engine={}",
                    super::threat_width::width(L1)
                ),
            ));
        }
        #[cfg(not(feature = "nnue-threat"))]
        let _ = model_threat_width;

        // Feature transformer hash を読み飛ばす
        reader.read_exact(&mut buf4)?;
        let _ft_hash = u32::from_le_bytes(buf4);

        // Feature Transformer を読み込み（圧縮形式を自動検出）
        let feature_transformer = FeatureTransformerLayerStacks::read_with_source(
            reader,
            Some("FT weights"),
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )?;
        #[cfg(any(feature = "nnue-psqt", feature = "nnue-threat"))]
        let mut feature_transformer = feature_transformer;

        // PSQT 読み込み:
        // - psqt_override == Some(true): USI オプションで PSQT 強制 ON（arch_str を無視）
        // - psqt_override == Some(false): USI オプションで PSQT 強制 OFF（arch_str を無視）
        // - psqt_override == None: arch_str から自動検出
        #[cfg(feature = "nnue-psqt")]
        {
            if has_psqt {
                feature_transformer.read_psqt_with_source(
                    reader,
                    num_buckets,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
            }
        }
        #[cfg(not(feature = "nnue-psqt"))]
        if has_psqt {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PSQT model requires nnue-psqt feature",
            ));
        }

        // Threat 読み込み（arch_str に "Threat=" があれば）
        #[cfg(feature = "nnue-threat")]
        {
            // arch_str の `Threat=<dims>` を構造化 parse し compiled THREAT_DIMENSIONS と
            // 照合。tatara export は profile の dims を必ず書くため、不一致は engine と
            // model の profile / feature set 不整合を意味する (旧 profile 0 net の
            // Threat=216720 は engine profile 0 のとき通る)。
            if let Some(model_dims) = threat_dimensions {
                let engine_dims =
                    super::threat_features::THREAT_DIMENSIONS * (1 + usize::from(threat_defended));
                #[cfg(feature = "king-features")]
                let extra = if pinned_pieces {
                    super::threat_features::PIN_DIMENSIONS
                } else {
                    0
                };
                #[cfg(feature = "king-features")]
                let engine_dims = engine_dims + extra;
                if model_dims != engine_dims {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Threat dims mismatch: model={model_dims}, engine={engine_dims}. \
                             Use a model trained with the matching threat profile / feature set."
                        ),
                    ));
                }
                // ThreatProfile= が arch_str にあれば profile id を読み込み検証
                // なければ旧モデル (profile 0): profile id フィールド無し
                let has_profile_field = arch_str.contains("ThreatProfile=");
                if has_profile_field {
                    reader.read_exact(&mut buf4)?;
                    let model_profile_id = u32::from_le_bytes(buf4);
                    let engine_profile_id = super::threat_exclusion::THREAT_PROFILE_ID;
                    if model_profile_id != engine_profile_id {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "Threat profile mismatch: model={model_profile_id}, engine={engine_profile_id}"
                            ),
                        ));
                    }
                } else {
                    // 旧モデル: profile id フィールドなし → profile 0 と見なす
                    let engine_profile_id = super::threat_exclusion::THREAT_PROFILE_ID;
                    if engine_profile_id != 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "Old model (no ThreatProfile) requires engine profile 0, \
                                 but engine has profile {engine_profile_id}. \
                                 Use a model trained with the matching exclusion profile."
                            ),
                        ));
                    }
                }
                feature_transformer.read_threat_with_source(
                    reader,
                    threat_defended,
                    #[cfg(feature = "king-features")]
                    extra,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
            }
        }
        #[cfg(not(feature = "nnue-threat"))]
        if threat_dimensions.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Threat model requires nnue-threat feature",
            ));
        }

        #[cfg(all(feature = "prepacked-nnue", not(ls_dense_concat)))]
        let layer_stacks = if let Some(packed) = packed {
            LayerStacks::read_packed(reader, num_buckets, packed)?
        } else {
            LayerStacks::read(reader, num_buckets)?
        };
        #[cfg(all(not(feature = "prepacked-nnue"), not(ls_dense_concat)))]
        let layer_stacks = LayerStacks::read(reader, num_buckets)?;
        #[cfg(ls_dense_concat)]
        let layer_stacks = DenseConcatLayerStacks::read(reader, num_buckets)?;

        // EOF検証: 余りデータがないことを確認
        // factorizedモデル（非coalesced）を誤って読んだ場合、
        // 余りデータが発生する可能性がある。
        let mut probe = [0u8; 1];
        match reader.read(&mut probe) {
            Ok(0) => {
                // EOF到達 - 正常（coalesce済みモデル）
            }
            Ok(_) => {
                // 余りデータあり - おそらくfactorizedモデル
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "NNUE file has unexpected trailing data.\n\
                     This likely indicates a factorized (non-coalesced) model.\n\
                     This engine only supports coalesced models.\n\n\
                     To fix: Re-export the model using nnue-pytorch serialize.py:\n\
                       python serialize.py model.ckpt output.nnue\n\n\
                     The serialize.py script automatically coalesces factor weights.",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                // EOF - 正常
            }
            Err(e) => {
                // その他のIOエラー
                return Err(e);
            }
        }

        // 診断ログを出力
        #[cfg(feature = "diagnostics")]
        {
            Self::log_load_diagnostics(&feature_transformer, &layer_stacks.buckets[0].l1().biases);
        }

        #[cfg(any(feature = "nnue-psqt", feature = "nnue-threat"))]
        feature_transformer.share_auxiliary_weights();

        Ok(Self {
            feature_transformer,
            layer_stacks,
            fv_scale,
            num_buckets,
            bucket_routing,
            ft_quantization,
            _ft: PhantomData,
        })
    }

    /// 読み込み時の診断ログを出力
    #[cfg(feature = "diagnostics")]
    fn log_load_diagnostics(
        ft: &FeatureTransformerLayerStacks<L1, FT>,
        l1_biases: &[i32; LS_L1_OUT],
    ) {
        // FT統計
        let bias_sum: i64 = ft.biases.0.iter().map(|&x| x as i64).sum();
        let weights = || ft.piece_weights();
        let weight_min = weights().min().unwrap_or(0);
        let weight_max = weights().max().unwrap_or(0);
        let weight_nonzero = weights().filter(|&x| x != 0).count();
        let weight_total = weights().len();

        info!("[NNUE Load] FT bias sum: {bias_sum}");
        info!("[NNUE Load] FT weight: min={weight_min}, max={weight_max}");
        info!(
            "[NNUE Load] FT weight nonzero: {weight_nonzero}/{weight_total} ({:.2}%)",
            weight_nonzero as f64 / weight_total as f64 * 100.0
        );

        // LayerStacks bucket0 の l1_biases
        info!("[NNUE Load] LayerStacks bucket0 l1_biases: {l1_biases:?}");
    }

    /// バイト列から読み込み
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut cursor = Cursor::new(bytes);
        Self::read(&mut cursor)
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_tensor_shape(&self, kind: NetTensorKind) -> NetTensorShape {
        match kind {
            NetTensorKind::OutputWeight => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: AffineTransform::<LS_L2_OUT, 1>::weight_len(),
            },
            NetTensorKind::OutputBias => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: 1,
            },
            NetTensorKind::FtBias => NetTensorShape {
                bucket_count: None,
                element_count: L1,
            },
            NetTensorKind::L2Weight => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: AffineTransform::<LS_L2_IN, LS_L2_OUT>::weight_len(),
            },
        }
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_coefficient(&self, id: &NetCoefficientId) -> i32 {
        match id.kind {
            NetTensorKind::OutputWeight => i32::from(
                self.layer_stacks.buckets[id.bucket.expect("validated bucket")]
                    .output
                    .file_weight(id.index),
            ),
            NetTensorKind::OutputBias => {
                self.layer_stacks.buckets[id.bucket.expect("validated bucket")].output.biases[0]
            }
            NetTensorKind::FtBias => i32::from(self.feature_transformer.biases.0[id.index]),
            NetTensorKind::L2Weight => i32::from(
                self.layer_stacks.buckets[id.bucket.expect("validated bucket")]
                    .l2
                    .file_weight(id.index),
            ),
        }
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn apply_net_delta(&mut self, id: &NetCoefficientId, delta: i32) -> bool {
        match id.kind {
            NetTensorKind::OutputWeight => self.layer_stacks.buckets
                [id.bucket.expect("validated bucket")]
            .output
            .apply_file_weight_delta(id.index, delta),
            NetTensorKind::OutputBias => {
                let bias = &mut self.layer_stacks.buckets[id.bucket.expect("validated bucket")]
                    .output
                    .biases[0];
                let (value, clamped) = add_i32_delta(*bias, delta);
                *bias = value;
                clamped
            }
            NetTensorKind::FtBias => {
                let bias = &mut self.feature_transformer.biases.0[id.index];
                let (value, clamped) = add_i16_delta(*bias, delta);
                *bias = value;
                clamped
            }
            NetTensorKind::L2Weight => self.layer_stacks.buckets
                [id.bucket.expect("validated bucket")]
            .l2
            .apply_file_weight_delta(id.index, delta),
        }
    }

    /// ネットに記録された bucket spec を返す。
    pub fn bucket_spec(&self) -> Option<super::LayerStackBucketSpec> {
        self.bucket_routing.spec()
    }

    fn bucket_index(&self, pos: &Position) -> usize {
        self.bucket_routing.bucket(pos).unwrap_or_else(|| {
            compute_layer_stacks_bucket_index(pos, pos.side_to_move(), self.num_buckets)
        })
    }

    /// 評価値を計算。
    ///
    /// stackを持たないため、progress係数は評価ごとにglobal設定から取得する。
    /// f32係数をresetまで保持する場合は `NNUEEvaluator` を使う。
    pub fn evaluate(&self, pos: &Position, acc: &AccumulatorLayerStacks<L1>) -> Value {
        let bucket_index = self.bucket_index(pos);
        self.evaluate_with_bucket(pos, acc, bucket_index)
    }

    fn transform_for_diagnostics(&self, us: &[i16; L1], them: &[i16; L1], output: &mut [u8; L1]) {
        match self.ft_quantization {
            FtQuantization::Qa127 => {
                sqr_clipped_relu_transform_quantized::<L1, 127, 7>(us, them, output)
            }
            FtQuantization::Qa255 => {
                sqr_clipped_relu_transform_quantized::<L1, 255, 9>(us, them, output)
            }
        }
    }

    /// ネットの QA と Threat 設定を使い、両視点のアキュムレータから L1 入力を生成する。
    pub fn transform_for_l1(
        &self,
        acc: &AccumulatorLayerStacks<L1>,
        side_to_move: Color,
        output: &mut [u8; L1],
    ) {
        with_combined_accumulators(
            acc,
            side_to_move,
            #[cfg(feature = "nnue-threat")]
            self.feature_transformer.has_threat,
            |us, them| self.transform_for_diagnostics(us, them, output),
        );
    }

    /// forward と同じ因子・入力から活性飽和数を計測する。
    ///
    /// 戻り値は両視点の FT 因子が net の QA 以上となる数（総数は 2 * L1）。
    /// `counts` には指定 bucket の dense 活性飽和数を加算する。
    /// Threat 有効時は i16 の wrapping 和を使い、PSQT は含めない。
    pub fn accumulate_saturation_counts(
        &self,
        acc: &AccumulatorLayerStacks<L1>,
        side_to_move: Color,
        bucket_index: usize,
        counts: &mut LsSaturationCounts,
    ) -> u64 {
        with_combined_accumulators(
            acc,
            side_to_move,
            #[cfg(feature = "nnue-threat")]
            self.feature_transformer.has_threat,
            |us, them| {
                let max_factor = self.ft_quantization.max_factor();
                let ft_saturated =
                    us.iter().chain(them.iter()).filter(|&&x| x >= max_factor).count() as u64;
                let mut transformed = Aligned([0u8; L1]);
                self.transform_for_diagnostics(us, them, &mut transformed.0);
                self.layer_stacks.buckets[bucket_index]
                    .propagate_counting_saturation(&transformed.0, counts);
                ft_saturated
            },
        )
    }

    /// 評価値を計算（事前計算済み bucket index を使用）
    #[inline]
    pub fn evaluate_with_bucket(
        &self,
        pos: &Position,
        acc: &AccumulatorLayerStacks<L1>,
        bucket_index: usize,
    ) -> Value {
        self.evaluate_bucket(pos, acc, bucket_index).0
    }

    /// 評価値と、PSQT 加算・スケーリング前の生スコアを返す。
    #[inline]
    pub fn evaluate_with_bucket_and_raw(
        &self,
        pos: &Position,
        acc: &AccumulatorLayerStacks<L1>,
        bucket_index: usize,
    ) -> (Value, i32) {
        self.evaluate_bucket(pos, acc, bucket_index)
    }

    #[inline]
    fn evaluate_bucket(
        &self,
        pos: &Position,
        acc: &AccumulatorLayerStacks<L1>,
        bucket_index: usize,
    ) -> (Value, i32) {
        let side_to_move = pos.side_to_move();
        let bucket = &self.layer_stacks.buckets[bucket_index];
        #[cfg(feature = "nnue-threat")]
        let has_threat = self.feature_transformer.has_threat;
        let evaluate_incremental = || match self.ft_quantization {
            FtQuantization::Qa127 => bucket.evaluate_accumulators_quantized::<127, 7>(
                acc,
                side_to_move,
                #[cfg(feature = "nnue-threat")]
                has_threat,
            ),
            FtQuantization::Qa255 => bucket.evaluate_accumulators_quantized::<255, 9>(
                acc,
                side_to_move,
                #[cfg(feature = "nnue-threat")]
                has_threat,
            ),
        };
        #[cfg(feature = "threat-refresh")]
        let raw_score = if self.feature_transformer.refresh_threat {
            let mut output = Aligned([0u8; L1]);
            match self.ft_quantization {
                FtQuantization::Qa127 => super::threat_refresh::transform::<L1, 127, 7, FT>(
                    &self.feature_transformer,
                    pos,
                    acc,
                    &mut output.0,
                ),
                FtQuantization::Qa255 => super::threat_refresh::transform::<L1, 255, 9, FT>(
                    &self.feature_transformer,
                    pos,
                    acc,
                    &mut output.0,
                ),
            }
            bucket.propagate(&output.0)
        } else {
            evaluate_incremental()
        };
        #[cfg(not(feature = "threat-refresh"))]
        let raw_score = evaluate_incremental();

        // PSQT ショートカット ((stm - nstm) / 2)
        // 各駒は両視点に逆符号で寄与するため、stm - nstm は正味の配置価値を
        // 約2倍にカウントする。/2 はこの二重カウントを補正する正規化。
        #[cfg(feature = "nnue-psqt")]
        let psqt_value = if self.feature_transformer.has_psqt {
            let stm = side_to_move as usize;
            let nstm = (!side_to_move) as usize;
            (acc.psqt_accumulation[stm][bucket_index] - acc.psqt_accumulation[nstm][bucket_index])
                / 2
        } else {
            0
        };
        #[cfg(not(feature = "nnue-psqt"))]
        let psqt_value = 0;

        let fv_scale = get_fv_scale_override().unwrap_or(self.fv_scale);
        (Value::new(raw_score.saturating_add(psqt_value) / fv_scale), raw_score)
    }

    /// 評価値を計算（詳細診断ログ付き）
    ///
    /// Python (nnue-pytorch) との比較検証用。
    /// 各中間値をログ出力する。
    /// stackを持たないため、progress係数は評価ごとにglobal設定から取得する。
    #[cfg(feature = "diagnostics")]
    pub fn evaluate_with_diagnostics(
        &self,
        pos: &Position,
        acc: &AccumulatorLayerStacks<L1>,
    ) -> Value {
        use log::info;

        #[cfg(feature = "threat-refresh")]
        let refreshed;
        #[cfg(feature = "threat-refresh")]
        let acc = if self.feature_transformer.refresh_threat {
            refreshed = {
                let mut reference = acc.clone();
                self.feature_transformer.materialize_threat(pos, &mut reference);
                reference
            };
            &refreshed
        } else {
            acc
        };

        let side_to_move = pos.side_to_move();

        // アキュムレータの統計
        let (us_acc, them_acc) = if side_to_move == Color::Black {
            (acc.get(Color::Black as usize), acc.get(Color::White as usize))
        } else {
            (acc.get(Color::White as usize), acc.get(Color::Black as usize))
        };

        // us_acc の統計
        let us_min = us_acc.iter().copied().min().unwrap_or(0);
        let us_max = us_acc.iter().copied().max().unwrap_or(0);
        let us_first_half_positive: usize = us_acc[0..L1 / 2].iter().filter(|&&x| x > 0).count();
        let us_second_half_positive: usize = us_acc[L1 / 2..L1].iter().filter(|&&x| x > 0).count();

        info!("[NNUE Eval] us_acc: min={us_min}, max={us_max}");
        let half = L1 / 2;
        info!(
            "[NNUE Eval] us_acc positive: first_half={us_first_half_positive}/{half}, second_half={us_second_half_positive}/{half}"
        );
        info!("[NNUE Eval] us_acc (piece) first 16: {:?}", &us_acc[0..16]);

        // Threat 結合 (evaluate_with_bucket と同一ロジック)
        let mut transformed: Aligned<[u8; L1]> = Aligned([0u8; L1]);
        #[cfg(feature = "nnue-threat")]
        {
            if self.feature_transformer.has_threat {
                let mut us_combined = [0i16; L1];
                let mut them_combined = [0i16; L1];
                us_combined.copy_from_slice(us_acc);
                them_combined.copy_from_slice(them_acc);

                let (us_t, them_t) = if side_to_move == Color::Black {
                    (acc.get_threat(Color::Black as usize), acc.get_threat(Color::White as usize))
                } else {
                    (acc.get_threat(Color::White as usize), acc.get_threat(Color::Black as usize))
                };
                info!("[NNUE Eval] us_threat first 16: {:?}", &us_t[0..16]);
                for i in 0..L1 {
                    us_combined[i] =
                        us_combined[i].wrapping_add(super::threat_width::value::<L1>(us_t, i));
                    them_combined[i] =
                        them_combined[i].wrapping_add(super::threat_width::value::<L1>(them_t, i));
                }

                info!("[NNUE Eval] us_combined (piece+threat) first 16: {:?}", &us_combined[0..16]);
                self.transform_for_diagnostics(&us_combined, &them_combined, &mut transformed.0);
            } else {
                self.transform_for_diagnostics(us_acc, them_acc, &mut transformed.0);
            }
        }
        #[cfg(not(feature = "nnue-threat"))]
        {
            self.transform_for_diagnostics(us_acc, them_acc, &mut transformed.0);
        }

        let transformed_nonzero: usize = transformed.0.iter().filter(|&&x| x > 0).count();
        let transformed_sum: u64 = transformed.0.iter().map(|&x| x as u64).sum();
        info!("[NNUE Eval] transformed: nonzero={transformed_nonzero}/{L1}, sum={transformed_sum}");
        info!("[NNUE Eval] transformed first 32: {:?}", &transformed.0[0..32]);

        // バケットインデックスを計算（通常パスと同じ共通関数を使用）
        let bucket_index = self.bucket_index(pos);
        let mode = if self.bucket_spec().is_some() {
            "spec"
        } else {
            get_layer_stack_bucket_mode().as_str()
        };
        info!("[NNUE Eval] bucket_mode={mode}, bucket_index={bucket_index}");

        // LayerStacks で評価（詳細ログ付き）
        let (raw_score, l1_out, l1_skip) =
            self.layer_stacks.evaluate_raw_with_diagnostics(bucket_index, &transformed.0);

        info!("[NNUE Eval] l1_out (16 elements): {l1_out:?}");
        info!("[NNUE Eval] l1_skip: {l1_skip}");
        info!("[NNUE Eval] raw_score (with skip): {raw_score}");

        // PSQT ショートカット
        #[cfg(feature = "nnue-psqt")]
        let psqt_value = if self.feature_transformer.has_psqt {
            let stm = side_to_move as usize;
            let nstm = (!side_to_move) as usize;
            let v = (acc.psqt_accumulation[stm][bucket_index]
                - acc.psqt_accumulation[nstm][bucket_index])
                / 2;
            info!(
                "[NNUE Eval] psqt_acc[stm][{bucket_index}]: {}",
                acc.psqt_accumulation[stm][bucket_index]
            );
            info!(
                "[NNUE Eval] psqt_acc[nstm][{bucket_index}]: {}",
                acc.psqt_accumulation[nstm][bucket_index]
            );
            info!("[NNUE Eval] psqt_value: {v}");
            v
        } else {
            info!("[NNUE Eval] PSQT: disabled");
            0
        };
        #[cfg(not(feature = "nnue-psqt"))]
        let psqt_value = {
            info!("[NNUE Eval] PSQT: disabled (feature not enabled)");
            0
        };

        let fv_scale = get_fv_scale_override().unwrap_or(self.fv_scale);
        let combined = raw_score.saturating_add(psqt_value);
        let score = combined / fv_scale;
        let score_float = combined as f64 / fv_scale as f64;
        info!("[NNUE Eval] fv_scale: {fv_scale}");
        info!(
            "[NNUE Eval] score: {score} (raw_score={raw_score} + psqt={psqt_value} = {combined}, float: {score_float:.4})"
        );

        Value::new(score)
    }

    /// 差分計算を使わずにAccumulatorを計算
    pub fn refresh_accumulator(&self, pos: &Position, acc: &mut AccumulatorLayerStacks<L1>) {
        self.feature_transformer.refresh_accumulator(pos, acc);
    }

    /// 差分計算を使わずにAccumulatorを計算（キャッシュ使用版）
    pub fn refresh_accumulator_with_cache(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        cache: &mut super::accumulator_layer_stacks::AccumulatorCacheLayerStacks<L1>,
    ) {
        self.feature_transformer.refresh_accumulator_with_cache(pos, acc, cache);
    }

    /// 差分計算でAccumulatorを更新
    pub fn update_accumulator(
        &self,
        pos: &Position,
        dirty_piece: &super::accumulator::DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
    ) {
        self.feature_transformer.update_accumulator(pos, dirty_piece, acc, prev_acc);
    }

    /// 差分計算でAccumulatorを更新（キャッシュ使用版）
    pub fn update_accumulator_with_cache(
        &self,
        pos: &Position,
        dirty_piece: &super::accumulator::DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
        cache: &mut super::accumulator_layer_stacks::AccumulatorCacheLayerStacks<L1>,
    ) {
        self.feature_transformer.update_accumulator_with_cache(
            pos,
            dirty_piece,
            acc,
            prev_acc,
            cache,
        );
    }

    /// 複数手分の差分を適用してアキュムレータを更新
    pub fn forward_update_incremental(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        source_idx: usize,
    ) -> bool {
        self.feature_transformer.forward_update_incremental(pos, stack, source_idx)
    }
}

// 旧 alias (HalfKaHmMerged 固定の名前): 既存 tools / tests からの参照を切らないため
// 互換のため保持する。新規コードは `NetworkLayerStacks<L1, ..., FT>` を直接書く。
#[cfg(all(feature = "layerstacks-1536x15x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks1536x16x32 = NetworkLayerStacks<
    1536,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-1536x31x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks1536x32x32 = NetworkLayerStacks<
    1536,
    LAYER_STACK_32X32_L1_OUT,
    LAYER_STACK_32X32_L2_IN,
    64,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-768x15x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks768x16x32 = NetworkLayerStacks<
    768,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-768x7x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks768x8x32 = NetworkLayerStacks<
    768,
    LAYER_STACK_8X32_L1_OUT,
    LAYER_STACK_8X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-512x15x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks512x16x32 = NetworkLayerStacks<
    512,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-1024x15x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks1024x16x32 = NetworkLayerStacks<
    1024,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-3072x15x32", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks3072x16x32 = NetworkLayerStacks<
    3072,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
>;
#[cfg(all(feature = "layerstacks-1024x15x64", feature = "ft-halfka_hm_merged"))]
/// HalfKaHmMerged の固定寸法 1024×16×64 の LayerStacks。
pub type NetworkLayerStacks1024x16x64 = NetworkLayerStacks<
    1024,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
    64,
>;
#[cfg(all(feature = "layerstacks-2304x15x64", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks2304x16x64 = NetworkLayerStacks<
    2304,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
    64,
>;
#[cfg(all(feature = "layerstacks-3072x15x64", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks3072x16x64 = NetworkLayerStacks<
    3072,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
    64,
>;
#[cfg(all(feature = "layerstacks-1536x15x64", feature = "ft-halfka_hm_merged"))]
pub type NetworkLayerStacks1536x16x64 = NetworkLayerStacks<
    1536,
    LAYER_STACK_16X32_L1_OUT,
    LAYER_STACK_16X32_L2_IN,
    32,
    HalfKaHmMergedSpec,
    64,
>;

// =============================================================================
// LayerStacksNetwork - 2-tier (FT, 寸法) dispatch enum
// =============================================================================

/// LayerStacks ネットワークの FT 別内部 enum。寸法の軸を持つ。
///
/// 外側の `LayerStacksNetwork` が FT 軸 (5 種類のうち 1 つ) で dispatch し、
/// この内部 enum が寸法の軸 (10 構成のうち 1 つ) で dispatch する。
///
/// **重要**: 大会ビルドでは必ず単一 (FT, 寸法) のみを有効化すること。複数
/// バリアントを同時有効にすると dispatch match の overhead が出る (実測 ~5%)。
#[derive(Clone)]
pub enum LsNetByFt<FT: LsFeatureSpec + 'static> {
    #[cfg(feature = "layerstacks-1536x15x32")]
    L1536x16x32(
        Box<NetworkLayerStacks<1536, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT>>,
    ),
    #[cfg(feature = "layerstacks-1536x31x32")]
    L1536x32x32(
        Box<NetworkLayerStacks<1536, LAYER_STACK_32X32_L1_OUT, LAYER_STACK_32X32_L2_IN, 64, FT>>,
    ),
    #[cfg(feature = "layerstacks-1024x15x32")]
    L1024x16x32(
        Box<NetworkLayerStacks<1024, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT>>,
    ),
    #[cfg(feature = "layerstacks-3072x15x32")]
    L3072x16x32(
        Box<NetworkLayerStacks<3072, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT>>,
    ),
    #[cfg(feature = "layerstacks-1024x15x64")]
    L1024x16x64(
        Box<
            NetworkLayerStacks<1024, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT, 64>,
        >,
    ),
    #[cfg(feature = "layerstacks-2304x15x64")]
    L2304x16x64(
        Box<
            NetworkLayerStacks<2304, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT, 64>,
        >,
    ),
    /// SplitSkip と寸法 slot を共有しない DenseConcat。既存の公開 variant 名を使う。
    #[cfg(ls_dense_concat_dedicated)]
    LargeDenseConcat(
        Box<
            NetworkLayerStacks<
                DENSE_CONCAT_FT,
                LAYER_STACK_16X32_L1_OUT,
                LAYER_STACK_16X32_L2_IN,
                32,
                FT,
                64,
            >,
        >,
    ),
    #[cfg(feature = "layerstacks-3072x15x64")]
    L3072x16x64(
        Box<
            NetworkLayerStacks<3072, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT, 64>,
        >,
    ),
    #[cfg(feature = "layerstacks-1536x15x64")]
    L1536x16x64(
        Box<
            NetworkLayerStacks<1536, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT, 64>,
        >,
    ),
    #[cfg(feature = "layerstacks-768x15x32")]
    L768x16x32(
        Box<NetworkLayerStacks<768, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT>>,
    ),
    #[cfg(feature = "layerstacks-768x7x32")]
    L768x8x32(
        Box<NetworkLayerStacks<768, LAYER_STACK_8X32_L1_OUT, LAYER_STACK_8X32_L2_IN, 32, FT>>,
    ),
    #[cfg(feature = "layerstacks-512x15x32")]
    L512x16x32(
        Box<NetworkLayerStacks<512, LAYER_STACK_16X32_L1_OUT, LAYER_STACK_16X32_L2_IN, 32, FT>>,
    ),
    #[cfg(not(any(
        feature = "layerstacks-1536x15x32",
        feature = "layerstacks-1536x31x32",
        feature = "layerstacks-768x15x32",
        feature = "layerstacks-768x7x32",
        feature = "layerstacks-512x15x32",
        feature = "layerstacks-1024x15x32",
        feature = "layerstacks-3072x15x32",
        feature = "layerstacks-1024x15x64",
        ls_dense_concat_dedicated,
        feature = "layerstacks-2304x15x64",
        feature = "layerstacks-3072x15x64",
        feature = "layerstacks-1536x15x64",
    )))]
    _Unused(std::convert::Infallible, PhantomData<FT>),
}

/// `LsNetByFt<FT>` の variants 上で同じ式を展開する dispatch マクロ。
///
/// すべての layerstacks-* feature が無効の場合 (例: WASM ビルド) は本来到達不能で、
/// wildcard arm が必要になる。
macro_rules! ls_match_size {
    ($val:expr, $pat:ident => $body:expr) => {
        match $val {
            #[cfg(feature = "layerstacks-1536x15x32")]
            LsNetByFt::L1536x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1536x31x32")]
            LsNetByFt::L1536x32x32($pat) => $body,
            #[cfg(feature = "layerstacks-768x15x32")]
            LsNetByFt::L768x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-768x7x32")]
            LsNetByFt::L768x8x32($pat) => $body,
            #[cfg(feature = "layerstacks-512x15x32")]
            LsNetByFt::L512x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1024x15x32")]
            LsNetByFt::L1024x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-3072x15x32")]
            LsNetByFt::L3072x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1024x15x64")]
            LsNetByFt::L1024x16x64($pat) => $body,
            #[cfg(feature = "layerstacks-2304x15x64")]
            LsNetByFt::L2304x16x64($pat) => $body,
            #[cfg(ls_dense_concat_dedicated)]
            LsNetByFt::LargeDenseConcat($pat) => $body,
            #[cfg(feature = "layerstacks-3072x15x64")]
            LsNetByFt::L3072x16x64($pat) => $body,
            #[cfg(feature = "layerstacks-1536x15x64")]
            LsNetByFt::L1536x16x64($pat) => $body,
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    };
}

impl<FT: LsFeatureSpec + 'static> LsNetByFt<FT> {
    /// L1 サイズを取得
    pub fn l1_size(&self) -> usize {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(_) => 1536,
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(_) => 1536,
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(_) => 768,
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(_) => 768,
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(_) => 512,
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(_) => 1024,
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(_) => 3072,
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(_) => 1024,
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(_) => 2304,
            #[cfg(ls_dense_concat_dedicated)]
            Self::LargeDenseConcat(_) => DENSE_CONCAT_FT,
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(_) => 3072,
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(_) => 1536,
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    }

    /// (L1, L2, L3) を取得
    pub fn architecture_dims(&self) -> (usize, usize, usize) {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(_) => (1536, 16, 32),
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(_) => (1536, 32, 32),
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(_) => (768, 16, 32),
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(_) => (768, 8, 32),
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(_) => (512, 16, 32),
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(_) => (1024, 16, 32),
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(_) => (3072, 16, 32),
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(_) => (1024, 16, 64),
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(_) => (2304, 16, 64),
            #[cfg(ls_dense_concat_dedicated)]
            Self::LargeDenseConcat(_) => (DENSE_CONCAT_FT, 16, 64),
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(_) => (3072, 16, 64),
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(_) => (1536, 16, 64),
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    }

    /// アーキテクチャ仕様を取得
    pub fn architecture_spec(&self) -> super::spec::ArchitectureSpec {
        let (l1, l2, l3) = self.architecture_dims();
        super::spec::ArchitectureSpec::new(
            super::spec::FeatureSet::LayerStacks,
            l1,
            l2,
            l3,
            super::spec::Activation::CReLU,
        )
    }

    /// FV_SCALE を取得
    pub fn fv_scale(&self) -> i32 {
        ls_match_size!(self, net => net.fv_scale)
    }

    /// 現在 load されている net の bucket 数 (= `.bin` header の `num_buckets`)
    pub fn num_buckets(&self) -> usize {
        ls_match_size!(self, net => net.num_buckets)
    }

    #[cfg(feature = "layerstack-arch")]
    pub(super) fn piece_ft_storage(&self) -> &'static str {
        ls_match_size!(self, net => net.feature_transformer.piece_ft_storage())
    }

    /// ネットに記録された bucket spec を返す。
    pub fn bucket_spec(&self) -> Option<super::LayerStackBucketSpec> {
        ls_match_size!(self, net => net.bucket_spec())
    }

    #[cfg(feature = "layerstack-arch")]
    #[inline(always)]
    fn bucket_routing(&self) -> &BucketRouting {
        ls_match_size!(self, net => &net.bucket_routing)
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_tensor_shape(&self, kind: NetTensorKind) -> NetTensorShape {
        ls_match_size!(self, net => net.net_tensor_shape(kind))
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_coefficient(&self, id: &NetCoefficientId) -> i32 {
        ls_match_size!(self, net => net.net_coefficient(id))
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn apply_net_delta(&mut self, id: &NetCoefficientId, delta: i32) -> bool {
        ls_match_size!(self, net => net.apply_net_delta(id, delta))
    }

    /// (L1, L2, L3) と PSQT override から読み込み (FT は型レベルで固定)。
    #[cfg(feature = "layerstack-arch")]
    fn read_with_options<R: Read + Seek>(
        reader: &mut R,
        l1: usize,
        l2: usize,
        l3: usize,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        match (l1, l2, l3) {
            #[cfg(feature = "layerstacks-1536x15x32")]
            (1536, 16, 32) => {
                let net = NetworkLayerStacks::<
                    1536,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L1536x16x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-1536x31x32")]
            (1536, 32, 32) => {
                let net = NetworkLayerStacks::<
                    1536,
                    LAYER_STACK_32X32_L1_OUT,
                    LAYER_STACK_32X32_L2_IN,
                    64,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L1536x32x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-768x15x32")]
            (768, 16, 32) => {
                let net = NetworkLayerStacks::<
                    768,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L768x16x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-768x7x32")]
            (768, 8, 32) => {
                let net = NetworkLayerStacks::<
                    768,
                    LAYER_STACK_8X32_L1_OUT,
                    LAYER_STACK_8X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L768x8x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-512x15x32")]
            (512, 16, 32) => {
                let net = NetworkLayerStacks::<
                    512,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L512x16x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-1024x15x32")]
            (1024, 16, 32) => {
                let net = NetworkLayerStacks::<
                    1024,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L1024x16x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-3072x15x32")]
            (3072, 16, 32) => {
                let net = NetworkLayerStacks::<
                    3072,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L3072x16x32(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-1024x15x64")]
            (1024, 16, 64) => {
                let net = NetworkLayerStacks::<
                    1024,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                    64,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L1024x16x64(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-2304x15x64")]
            (2304, 16, 64) => {
                let net = NetworkLayerStacks::<
                    2304,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                    64,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L2304x16x64(Box::new(net)))
            }
            #[cfg(ls_dense_concat_dedicated)]
            (DENSE_CONCAT_FT, 16, 64) => {
                let net = NetworkLayerStacks::<
                    DENSE_CONCAT_FT,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                    64,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::LargeDenseConcat(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-3072x15x64")]
            (3072, 16, 64) => {
                let net = NetworkLayerStacks::<
                    3072,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                    64,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L3072x16x64(Box::new(net)))
            }
            #[cfg(feature = "layerstacks-1536x15x64")]
            (1536, 16, 64) => {
                let net = NetworkLayerStacks::<
                    1536,
                    LAYER_STACK_16X32_L1_OUT,
                    LAYER_STACK_16X32_L2_IN,
                    32,
                    FT,
                    64,
                >::read_with_source(
                    reader,
                    psqt_override,
                    #[cfg(feature = "prepacked-nnue")]
                    packed,
                )?;
                Ok(Self::L1536x16x64(Box::new(net)))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                UnsupportedStaticLayerStacksDimensions(l1, l2, l3),
            )),
        }
    }

    /// 評価値を計算。
    #[cfg(feature = "layerstack-arch")]
    pub fn evaluate(
        &self,
        pos: &Position,
        stack: &super::accumulator_layer_stacks::LayerStacksAccStack,
    ) -> Value {
        let bucket = if let Some(bucket) = self.bucket_routing().bucket(pos) {
            Some(bucket)
        } else if get_layer_stack_bucket_mode() == LayerStackBucketMode::ProgressKPAbs {
            let routing_buckets = get_layer_stack_progress_buckets()
                .expect("LayerStacks progress routing is not configured");
            assert!(
                routing_buckets <= self.num_buckets(),
                "progress routing exceeds stored buckets"
            );
            Some(compute_layer_stack_progresskpabs_bucket_index(
                pos,
                pos.side_to_move(),
                stack.progress_kpabs_weights(),
                routing_buckets,
            ))
        } else {
            None
        };
        self.evaluate_impl(pos, stack, bucket)
    }

    #[cfg(feature = "layerstack-arch")]
    fn evaluate_with_bucket(
        &self,
        pos: &Position,
        stack: &super::accumulator_layer_stacks::LayerStacksAccStack,
        bucket: usize,
    ) -> Value {
        self.evaluate_impl(pos, stack, Some(bucket))
    }

    /// 評価値を計算 (stack の L1 と一致する variant 上で実行)。
    #[cfg(feature = "layerstack-arch")]
    fn evaluate_impl(
        &self,
        pos: &Position,
        stack: &super::accumulator_layer_stacks::LayerStacksAccStack,
        bucket: Option<usize>,
    ) -> Value {
        // (self, stack) tuple match で同じ L1 variant の組のみ matched arm を持つ。
        // 2 サイズ以上 enable のときだけ cross-pair の不一致 arm が到達可能で、
        // 単一 size build では 1 arm の match 自体が exhaustive となる。
        //
        // 以下の 21-pair (C(7,2)) cfg は本 file 内で 4 箇所 (本 fallback / update_accumulator
        // の net_dims / stack_dims / fallback) に同じ式を持つ。LS サイズ追加時は
        // すべての any(all(...)) を C(N,2) に揃えて同期更新すること (match arm は
        // item ではないため共通 cfg を file-local macro に括り出せない)。
        match (self, stack) {
            #[cfg(feature = "layerstacks-1536x15x32")]
            (
                Self::L1536x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-1536x31x32")]
            (
                Self::L1536x32x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x32x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-768x15x32")]
            (
                Self::L768x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L768x16x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-768x7x32")]
            (
                Self::L768x8x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L768x8x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-512x15x32")]
            (
                Self::L512x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L512x16x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-1024x15x32")]
            (
                Self::L1024x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-3072x15x32")]
            (
                Self::L3072x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x32(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-1024x15x64")]
            (
                Self::L1024x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x64(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-2304x15x64")]
            (
                Self::L2304x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L2304x16x64(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(ls_dense_concat_dedicated)]
            (
                Self::LargeDenseConcat(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::LargeDenseConcat(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-3072x15x64")]
            (
                Self::L3072x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x64(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(feature = "layerstacks-1536x15x64")]
            (
                Self::L1536x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x64(st),
            ) => match bucket {
                Some(bucket) => net.evaluate_with_bucket(pos, &st.current().accumulator, bucket),
                None => net.evaluate(pos, &st.current().accumulator),
            },
            #[cfg(any(
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x31x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-2304x15x64", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-3072x15x64", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-2304x15x64", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-1536x15x64"),
                all(
                    feature = "layerstacks-1024x15x64",
                    any(
                        feature = "layerstacks-1536x15x32",
                        feature = "layerstacks-1536x31x32",
                        feature = "layerstacks-768x15x32",
                        feature = "layerstacks-768x7x32",
                        feature = "layerstacks-512x15x32",
                        feature = "layerstacks-1024x15x32",
                        feature = "layerstacks-3072x15x32",
                        ls_dense_concat_dedicated,
                        feature = "layerstacks-2304x15x64",
                        feature = "layerstacks-3072x15x64",
                        feature = "layerstacks-1536x15x64",
                    )
                ),
            ))]
            _ => panic!(
                "LayerStacksNetwork / LayerStacksAccStack の寸法が不一致 (net={:?}, stack={:?})",
                self.architecture_dims(),
                stack.architecture_dims()
            ),
        }
    }

    /// アキュムレータを更新 (キャッシュ対応)。
    #[cfg(feature = "layerstack-arch")]
    pub fn update_accumulator(
        &self,
        pos: &Position,
        stack: &mut super::accumulator_layer_stacks::LayerStacksAccStack,
        cache: &mut Option<super::accumulator_layer_stacks::LayerStacksAccCache>,
    ) {
        self.prepare_accumulator::<true>(pos, stack, cache);
    }

    #[cfg(feature = "layerstack-arch")]
    pub(super) fn prepare_accumulator<const MATERIALIZE_THREAT: bool>(
        &self,
        pos: &Position,
        stack: &mut super::accumulator_layer_stacks::LayerStacksAccStack,
        cache: &mut Option<super::accumulator_layer_stacks::LayerStacksAccCache>,
    ) {
        // mismatch arm の panic で表示する用に事前計算しておく (stack は match 内で
        // mutable borrow されるため arm 内では参照できない)。2 サイズ以上 enable の
        // ときだけ mismatch arm が到達可能なので同じ cfg gate を共有する。
        #[cfg(any(
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x31x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-2304x15x64", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-3072x15x64", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-2304x15x64", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-1536x15x64"),
            all(
                feature = "layerstacks-1024x15x64",
                any(
                    feature = "layerstacks-1536x15x32",
                    feature = "layerstacks-1536x31x32",
                    feature = "layerstacks-768x15x32",
                    feature = "layerstacks-768x7x32",
                    feature = "layerstacks-512x15x32",
                    feature = "layerstacks-1024x15x32",
                    feature = "layerstacks-3072x15x32",
                    ls_dense_concat_dedicated,
                    feature = "layerstacks-2304x15x64",
                    feature = "layerstacks-3072x15x64",
                    feature = "layerstacks-1536x15x64",
                )
            ),
        ))]
        let net_dims = self.architecture_dims();
        #[cfg(any(
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x31x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-768x7x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-512x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-1024x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-2304x15x64", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-3072x15x64", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-2304x15x64", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-768x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-768x7x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-512x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x32"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-3072x15x32", feature = "layerstacks-1536x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-2304x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x64"),
            all(feature = "layerstacks-1024x15x32", feature = "layerstacks-1536x15x64"),
            all(
                feature = "layerstacks-1024x15x64",
                any(
                    feature = "layerstacks-1536x15x32",
                    feature = "layerstacks-1536x31x32",
                    feature = "layerstacks-768x15x32",
                    feature = "layerstacks-768x7x32",
                    feature = "layerstacks-512x15x32",
                    feature = "layerstacks-1024x15x32",
                    feature = "layerstacks-3072x15x32",
                    ls_dense_concat_dedicated,
                    feature = "layerstacks-2304x15x64",
                    feature = "layerstacks-3072x15x64",
                    feature = "layerstacks-1536x15x64",
                )
            ),
        ))]
        let stack_dims = stack.architecture_dims();
        macro_rules! do_update {
            ($net:expr, $stack:expr, $cache_variant:ident) => {{
                let cache = if let Some(
                    super::accumulator_layer_stacks::LayerStacksAccCache::$cache_variant(c),
                ) = cache
                {
                    Some(c)
                } else {
                    None
                };
                $net.feature_transformer.ensure_accumulator(pos, $stack, cache);
                #[cfg(feature = "threat-refresh")]
                if MATERIALIZE_THREAT {
                    $net.feature_transformer
                        .materialize_threat(pos, &mut $stack.current_mut().accumulator);
                }
            }};
        }

        match (self, stack) {
            #[cfg(feature = "layerstacks-1536x15x32")]
            (
                Self::L1536x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x32(st),
            ) => {
                do_update!(net, st, L1536x16x32);
            }
            #[cfg(feature = "layerstacks-1536x31x32")]
            (
                Self::L1536x32x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x32x32(st),
            ) => {
                do_update!(net, st, L1536x32x32);
            }
            #[cfg(feature = "layerstacks-768x15x32")]
            (
                Self::L768x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L768x16x32(st),
            ) => {
                do_update!(net, st, L768x16x32);
            }
            #[cfg(feature = "layerstacks-768x7x32")]
            (
                Self::L768x8x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L768x8x32(st),
            ) => {
                do_update!(net, st, L768x8x32);
            }
            #[cfg(feature = "layerstacks-512x15x32")]
            (
                Self::L512x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L512x16x32(st),
            ) => {
                do_update!(net, st, L512x16x32);
            }
            #[cfg(feature = "layerstacks-1024x15x32")]
            (
                Self::L1024x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x32(st),
            ) => {
                do_update!(net, st, L1024x16x32);
            }
            #[cfg(feature = "layerstacks-3072x15x32")]
            (
                Self::L3072x16x32(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x32(st),
            ) => {
                do_update!(net, st, L3072x16x32);
            }
            #[cfg(feature = "layerstacks-1024x15x64")]
            (
                Self::L1024x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x64(st),
            ) => {
                do_update!(net, st, L1024x16x64);
            }
            #[cfg(feature = "layerstacks-2304x15x64")]
            (
                Self::L2304x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L2304x16x64(st),
            ) => {
                do_update!(net, st, L2304x16x64);
            }
            #[cfg(ls_dense_concat_dedicated)]
            (
                Self::LargeDenseConcat(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::LargeDenseConcat(st),
            ) => {
                do_update!(net, st, LargeDenseConcat);
            }
            #[cfg(feature = "layerstacks-3072x15x64")]
            (
                Self::L3072x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x64(st),
            ) => {
                do_update!(net, st, L3072x16x64);
            }
            #[cfg(feature = "layerstacks-1536x15x64")]
            (
                Self::L1536x16x64(net),
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x64(st),
            ) => {
                do_update!(net, st, L1536x16x64);
            }
            #[cfg(any(
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x31x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-768x7x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-512x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-1024x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-2304x15x64", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-3072x15x64", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-2304x15x64", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1536x31x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-768x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-768x7x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-512x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x32"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-3072x15x32", feature = "layerstacks-1536x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-2304x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-3072x15x64"),
                all(feature = "layerstacks-1024x15x32", feature = "layerstacks-1536x15x64"),
                all(
                    feature = "layerstacks-1024x15x64",
                    any(
                        feature = "layerstacks-1536x15x32",
                        feature = "layerstacks-1536x31x32",
                        feature = "layerstacks-768x15x32",
                        feature = "layerstacks-768x7x32",
                        feature = "layerstacks-512x15x32",
                        feature = "layerstacks-1024x15x32",
                        feature = "layerstacks-3072x15x32",
                        ls_dense_concat_dedicated,
                        feature = "layerstacks-2304x15x64",
                        feature = "layerstacks-3072x15x64",
                        feature = "layerstacks-1536x15x64",
                    )
                ),
            ))]
            _ => panic!(
                "LayerStacksNetwork / LayerStacksAccStack の寸法が不一致 (net={:?}, stack={:?})",
                net_dims, stack_dims
            ),
        }
    }

    /// 新しい L1 サイズに対応する AccStack を作成
    #[cfg(feature = "layerstack-arch")]
    pub fn new_acc_stack(&self) -> super::accumulator_layer_stacks::LayerStacksAccStack {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<1536>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x32x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<1536>::new(),
                )
            }
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L768x16x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<768>::new(),
                )
            }
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(_) => super::accumulator_layer_stacks::LayerStacksAccStack::L768x8x32(
                super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<768>::new(),
            ),
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L512x16x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<512>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<1024>::new(),
                )
            }
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x32(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<3072>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L1024x16x64(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<1024>::new(),
                )
            }
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L2304x16x64(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<2304>::new(),
                )
            }
            #[cfg(ls_dense_concat_dedicated)]
            Self::LargeDenseConcat(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::LargeDenseConcat(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<DENSE_CONCAT_FT>::new(),
                )
            }
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L3072x16x64(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<3072>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccStack::L1536x16x64(
                    super::accumulator_layer_stacks::AccumulatorStackLayerStacks::<1536>::new(),
                )
            }
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    }

    /// 新しい L1 サイズに対応する AccCache を作成
    #[cfg(feature = "layerstack-arch")]
    pub fn new_acc_cache(&self) -> super::accumulator_layer_stacks::LayerStacksAccCache {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L1536x16x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<1536>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L1536x32x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<1536>::new(),
                )
            }
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L768x16x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<768>::new(),
                )
            }
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(_) => super::accumulator_layer_stacks::LayerStacksAccCache::L768x8x32(
                super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<768>::new(),
            ),
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L512x16x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<512>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L1024x16x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<1024>::new(),
                )
            }
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L3072x16x32(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<3072>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L1024x16x64(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<1024>::new(),
                )
            }
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L2304x16x64(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<2304>::new(),
                )
            }
            #[cfg(ls_dense_concat_dedicated)]
            Self::LargeDenseConcat(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::LargeDenseConcat(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<DENSE_CONCAT_FT>::new(),
                )
            }
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L3072x16x64(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<3072>::new(),
                )
            }
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(_) => {
                super::accumulator_layer_stacks::LayerStacksAccCache::L1536x16x64(
                    super::accumulator_layer_stacks::AccumulatorCacheLayerStacks::<1536>::new(),
                )
            }
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    }

    /// `eval diag` 用: refresh + evaluate_with_diagnostics を全寸法の variant 上で実行する。
    ///
    /// `LayerStacksNetwork::refresh_and_evaluate_with_diagnostics` から委譲される。
    #[cfg(all(feature = "layerstack-arch", feature = "diagnostics"))]
    pub fn refresh_and_evaluate_with_diagnostics(&self, pos: &Position) -> Value {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(net) => {
                let mut acc = AccumulatorLayerStacks::<1536>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(net) => {
                let mut acc = AccumulatorLayerStacks::<1536>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(net) => {
                let mut acc = AccumulatorLayerStacks::<768>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(net) => {
                let mut acc = AccumulatorLayerStacks::<768>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(net) => {
                let mut acc = AccumulatorLayerStacks::<512>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(net) => {
                let mut acc = AccumulatorLayerStacks::<1024>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(net) => {
                let mut acc = AccumulatorLayerStacks::<3072>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(net) => {
                let mut acc = AccumulatorLayerStacks::<1024>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(net) => {
                let mut acc = AccumulatorLayerStacks::<2304>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(ls_dense_concat_dedicated)]
            Self::LargeDenseConcat(net) => {
                let mut acc = AccumulatorLayerStacks::<DENSE_CONCAT_FT>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(net) => {
                let mut acc = AccumulatorLayerStacks::<3072>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(net) => {
                let mut acc = AccumulatorLayerStacks::<1536>::new();
                net.refresh_accumulator(pos, &mut acc);
                net.evaluate_with_diagnostics(pos, &acc)
            }
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_dedicated,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => unreachable!("no LayerStacks size variant enabled"),
        }
    }
}

/// LayerStacks ネットワークの FT 軸 dispatch enum。各 variant の内部に寸法の軸の dispatch
/// `LsNetByFt<FT>` を持つ二段構造。
///
/// active な FT variant は `ft-*` feature で、active な寸法の variant は `layerstacks-*` feature で
/// 制御される。
#[derive(Clone)]
pub enum LayerStacksNetwork {
    #[cfg(feature = "nnue-effect-bucket")]
    HalfKaHmMergedEffectBucket(LsNetByFt<HalfKaHmMergedSpec>),
    #[cfg(feature = "ft-halfka_hm_merged")]
    HalfKaHmMerged(LsNetByFt<HalfKaHmMergedSpec>),
    #[cfg(feature = "ft-halfka_hm_split")]
    HalfKaHmSplit(LsNetByFt<HalfKaHmSplitSpec>),
    #[cfg(feature = "ft-halfka_merged")]
    HalfKaMerged(LsNetByFt<HalfKaMergedSpec>),
    #[cfg(feature = "ft-halfka_split")]
    HalfKaSplit(LsNetByFt<HalfKaSplitSpec>),
    #[cfg(feature = "ft-halfkp")]
    HalfKP(LsNetByFt<HalfKpSpec>),
}

/// `LayerStacksNetwork` の FT × 寸法の軸を 1 段 match で展開する公開マクロ。
///
/// 5 FT × 11 寸法 = 55 組合せを `all(ft-*, layerstacks-*)` cfg gate 付きで列挙し、
/// マッチした variant の内部 `&NetworkLayerStacks<L1, ..., FT>` (concrete 型) を
/// `$inner` として body に渡す。tools crate (bench / eval / verify) の dispatch
/// マクロをこれに統合することで、FT/寸法の軸が増えたときの 3 ファイル同時更新漏れを防ぐ。
///
/// マッチアームは呼び出し crate 側の cfg を見て展開されるため、`rshogi-core` 側で
/// 有効な variant を caller 側がすべては有効化していない場合に備えて `_ =>`
/// fallback を引数として受け取る。caller のすべての (`ft-*`, `layerstacks-*`) feature が
/// 揃っている = 55 arm (`nnue-effect-bucket` の 11 arm は別) で exhaustive なときは
/// fallback arm を cfg gate でドロップし、
/// `#[allow(unreachable_patterns)]` を不要にする。
///
/// 構文 (既存の `with_ls_net!` 等と互換):
/// ```ignore
/// use rshogi_core::nnue::ls_dispatch_ft_size;
/// ls_dispatch_ft_size!(ls_net, |net| {
///     run_layer_stack_bench(net, /* ... */)?;
/// }, _ => bail!("有効な LayerStacks (FT × 寸法) バリアントがありません"))
/// ```
#[macro_export]
macro_rules! ls_dispatch_ft_size {
    ($net:expr, |$inner:ident| $body:expr, _ => $fallback:expr $(,)?) => {
        match $net {
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L1536x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L1536x32x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L768x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L768x8x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L512x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L1024x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L3072x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L1024x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L2304x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L3072x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "nnue-effect-bucket", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMergedEffectBucket(
                $crate::nnue::LsNetByFt::L1536x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L1536x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L1536x32x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L768x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L768x8x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L512x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L1024x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L3072x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L1024x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L2304x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", any(
                feature = "layerstacks-dense-concat-768x16x64",
                feature = "layerstacks-dense-concat-4096x16x64",
                feature = "layerstacks-dense-concat-6144x16x64",
                feature = "layerstacks-dense-concat-8192x16x64",
                feature = "layerstacks-dense-concat-12288x16x64",
            )))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::LargeDenseConcat($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L3072x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_merged", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmMerged(
                $crate::nnue::LsNetByFt::L1536x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L1536x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L1536x32x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L768x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L768x8x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L512x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L1024x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L3072x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L1024x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L2304x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L3072x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_hm_split", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaHmSplit(
                $crate::nnue::LsNetByFt::L1536x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L1536x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L1536x32x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L768x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged($crate::nnue::LsNetByFt::L768x8x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L512x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L1024x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L3072x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L1024x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L2304x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L3072x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_merged", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaMerged(
                $crate::nnue::LsNetByFt::L1536x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L1536x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L1536x32x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit($crate::nnue::LsNetByFt::L768x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit($crate::nnue::LsNetByFt::L768x8x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit($crate::nnue::LsNetByFt::L512x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L1024x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L3072x16x32($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L1024x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L2304x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L3072x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfka_split", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKaSplit(
                $crate::nnue::LsNetByFt::L1536x16x64($inner),
            ) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-1536x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L1536x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-1536x31x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L1536x32x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-768x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L768x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-768x7x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L768x8x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-512x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L512x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-1024x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L1024x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-3072x15x32"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L3072x16x32(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-1024x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L1024x16x64(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-2304x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L2304x16x64(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-3072x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L3072x16x64(
                $inner,
            )) => $body,
            #[cfg(all(feature = "ft-halfkp", feature = "layerstacks-1536x15x64"))]
            $crate::nnue::LayerStacksNetwork::HalfKP($crate::nnue::LsNetByFt::L1536x16x64(
                $inner,
            )) => $body,
            // caller の (ft-*, layerstacks-*) を 5 × 11 全部有効化したときは 55 arm が
            // exhaustive。そのときだけ fallback arm を cfg gate でドロップして
            // unreachable warning を避ける。
            #[cfg(not(all(
                feature = "ft-halfka_hm_merged",
                feature = "ft-halfka_hm_split",
                feature = "ft-halfka_merged",
                feature = "ft-halfka_split",
                feature = "ft-halfkp",
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64",
            )))]
            _ => $fallback,
        }
    };
}

/// LayerStacksNetwork の FT variants を網羅する dispatch マクロ。
///
/// 全 FT feature が無効の場合 (現状の build.rs check では layerstack-arch + ft-* >= 1 を必須化
/// しているため発生しないが、念のため) は wildcard arm でコンパイルを通す。
macro_rules! ls_match_ft {
    ($val:expr, $pat:ident => $body:expr) => {
        match $val {
            #[cfg(feature = "nnue-effect-bucket")]
            LayerStacksNetwork::HalfKaHmMergedEffectBucket($pat) => $body,
            #[cfg(feature = "ft-halfka_hm_merged")]
            LayerStacksNetwork::HalfKaHmMerged($pat) => $body,
            #[cfg(feature = "ft-halfka_hm_split")]
            LayerStacksNetwork::HalfKaHmSplit($pat) => $body,
            #[cfg(feature = "ft-halfka_merged")]
            LayerStacksNetwork::HalfKaMerged($pat) => $body,
            #[cfg(feature = "ft-halfka_split")]
            LayerStacksNetwork::HalfKaSplit($pat) => $body,
            #[cfg(feature = "ft-halfkp")]
            LayerStacksNetwork::HalfKP($pat) => $body,
            #[cfg(not(any(
                feature = "ft-halfka_hm_merged",
                feature = "ft-halfka_hm_split",
                feature = "ft-halfka_merged",
                feature = "ft-halfka_split",
                feature = "ft-halfkp",
                feature = "nnue-effect-bucket",
            )))]
            _ => unreachable!("no LayerStacks FT variant enabled"),
        }
    };
}

impl LayerStacksNetwork {
    /// アーキテクチャ寸法 (L1, L2, L3) を返す
    pub fn architecture_dims(&self) -> (usize, usize, usize) {
        ls_match_ft!(self, by_ft => by_ft.architecture_dims())
    }

    /// L1 サイズを取得
    pub fn l1_size(&self) -> usize {
        ls_match_ft!(self, by_ft => by_ft.l1_size())
    }

    /// 現在 load されている net の bucket 数 (= `.bin` header の `num_buckets`)
    pub fn num_buckets(&self) -> usize {
        ls_match_ft!(self, by_ft => by_ft.num_buckets())
    }

    #[cfg(feature = "layerstack-arch")]
    pub(super) fn piece_ft_storage(&self) -> &'static str {
        ls_match_ft!(self, by_ft => by_ft.piece_ft_storage())
    }

    /// ネットに記録された bucket spec を返す。
    pub fn bucket_spec(&self) -> Option<super::LayerStackBucketSpec> {
        ls_match_ft!(self, by_ft => by_ft.bucket_spec())
    }

    #[cfg(feature = "layerstack-arch")]
    #[inline(always)]
    pub(super) fn bucket_routing(&self) -> &BucketRouting {
        ls_match_ft!(self, by_ft => by_ft.bucket_routing())
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_tensor_shape(&self, kind: NetTensorKind) -> NetTensorShape {
        ls_match_ft!(self, by_ft => by_ft.net_tensor_shape(kind))
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn net_coefficient(&self, id: &NetCoefficientId) -> i32 {
        ls_match_ft!(self, by_ft => by_ft.net_coefficient(id))
    }

    #[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
    pub(crate) fn apply_net_delta(&mut self, id: &NetCoefficientId, delta: i32) -> bool {
        ls_match_ft!(self, by_ft => by_ft.apply_net_delta(id, delta))
    }

    /// アーキテクチャ仕様を取得
    pub fn architecture_spec(&self) -> super::spec::ArchitectureSpec {
        ls_match_ft!(self, by_ft => by_ft.architecture_spec())
    }

    /// FV_SCALE を取得
    pub fn fv_scale(&self) -> i32 {
        ls_match_ft!(self, by_ft => by_ft.fv_scale())
    }

    /// ファイルから読み込み (FT は arch_str から検出、L1/L2/L3 は呼び出し元が渡す)。
    #[cfg(feature = "layerstack-arch")]
    pub fn read_with_options<R: Read + Seek>(
        reader: &mut R,
        l1: usize,
        l2: usize,
        l3: usize,
        psqt_override: Option<bool>,
    ) -> io::Result<Self> {
        Self::read_with_source(
            reader,
            l1,
            l2,
            l3,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    #[cfg(feature = "layerstack-arch")]
    pub(super) fn read_with_source<R: Read + Seek>(
        reader: &mut R,
        l1: usize,
        l2: usize,
        l3: usize,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        let ft_set = peek_layer_stacks_feature_set(reader)?;
        Self::read_feature_with_source(
            reader,
            ft_set,
            l1,
            l2,
            l3,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )
    }

    /// header の arch 文字列から L1/L2/L3 を決めて読み込む。
    ///
    /// `NNUENetwork::read_with_source` の静的 LayerStacks 分岐と、静的 net を必要とする
    /// 診断ツール向けの `NNUENetwork::load_static_layer_stacks` が共通で使う。
    /// 旧 header 向けの default 規則 (`l1 == 0 → 1536`、`(l2, l3) == (0, 0) → (16, 32)`)
    /// をここへ一本化し、呼び出し側で重複させない。
    #[cfg(feature = "layerstack-arch")]
    pub(super) fn read_auto_dims_with_source<R: Read + Seek>(
        reader: &mut R,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let (l1, l2, l3) = peek_layer_stacks_dimensions(reader)?;
        Self::read_with_source(
            reader,
            l1,
            l2,
            l3,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )
    }

    /// ファイルから読み込み (FT 明示)。テスト・診断ツールから FT を強制したい場合に使う。
    #[cfg(feature = "layerstack-arch")]
    pub fn read_with_feature_set<R: Read + Seek>(
        reader: &mut R,
        feature_set: super::spec::FeatureSet,
        l1: usize,
        l2: usize,
        l3: usize,
        psqt_override: Option<bool>,
    ) -> io::Result<Self> {
        Self::read_feature_with_source(
            reader,
            feature_set,
            l1,
            l2,
            l3,
            psqt_override,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    #[cfg(feature = "layerstack-arch")]
    fn read_feature_with_source<R: Read + Seek>(
        reader: &mut R,
        feature_set: super::spec::FeatureSet,
        l1: usize,
        l2: usize,
        l3: usize,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        // FT 軸を `match feature_set` で dispatch する。各 FT について該当 `ft-*` feature が
        // 有効なら `LsNetByFt::<spec>` に読み込み、無効なら Unsupported エラーを返す。
        // arch_str が `LayerStacks` キーワードのみの旧モデル (FT 未指定) は HalfKaHmMerged
        // (= 旧 HalfKA_hm デフォルト) と見なす。
        macro_rules! read_into_variant {
            ($ft_feat:literal, $ft_spec:ty, $self_variant:ident, $name:literal) => {{
                #[cfg(feature = $ft_feat)]
                {
                    let inner = LsNetByFt::<$ft_spec>::read_with_options(
                        reader,
                        l1,
                        l2,
                        l3,
                        psqt_override,
                        #[cfg(feature = "prepacked-nnue")]
                        packed,
                    )?;
                    Ok(Self::$self_variant(inner))
                }
                #[cfg(not(feature = $ft_feat))]
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    concat!(
                        "LayerStacks FT `",
                        $name,
                        "` model requires the corresponding `",
                        $ft_feat,
                        "` feature; rebuild rshogi-core with an Edition that enables it.",
                    ),
                ))
            }};
        }
        use super::spec::FeatureSet as Fs;
        match feature_set {
            Fs::HalfKaHmMergedEffectBucket => {
                read_into_variant!(
                    "nnue-effect-bucket",
                    HalfKaHmMergedSpec,
                    HalfKaHmMergedEffectBucket,
                    "HalfKaHmMergedEffectBucket"
                )
            }
            Fs::HalfKaHmMerged | Fs::LayerStacks => {
                read_into_variant!(
                    "ft-halfka_hm_merged",
                    HalfKaHmMergedSpec,
                    HalfKaHmMerged,
                    "HalfKaHmMerged"
                )
            }
            Fs::HalfKaHmSplit => {
                read_into_variant!(
                    "ft-halfka_hm_split",
                    HalfKaHmSplitSpec,
                    HalfKaHmSplit,
                    "HalfKaHmSplit"
                )
            }
            Fs::HalfKaMerged => {
                read_into_variant!(
                    "ft-halfka_merged",
                    HalfKaMergedSpec,
                    HalfKaMerged,
                    "HalfKaMerged"
                )
            }
            Fs::HalfKaSplit => {
                read_into_variant!("ft-halfka_split", HalfKaSplitSpec, HalfKaSplit, "HalfKaSplit")
            }
            Fs::HalfKP => {
                read_into_variant!("ft-halfkp", HalfKpSpec, HalfKP, "HalfKP")
            }
        }
    }

    /// 評価値を計算
    #[cfg(feature = "layerstack-arch")]
    pub fn evaluate(
        &self,
        pos: &Position,
        stack: &super::accumulator_layer_stacks::LayerStacksAccStack,
    ) -> Value {
        ls_match_ft!(self, by_ft => by_ft.evaluate(pos, stack))
    }

    /// 計算済みの routing bucket を直接使って評価する。
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn evaluate_with_bucket(
        &self,
        pos: &Position,
        stack: &super::accumulator_layer_stacks::LayerStacksAccStack,
        bucket: usize,
    ) -> Value {
        ls_match_ft!(self, by_ft => by_ft.evaluate_with_bucket(pos, stack, bucket))
    }

    /// アキュムレータを更新 (キャッシュ対応)
    #[cfg(feature = "layerstack-arch")]
    pub fn update_accumulator(
        &self,
        pos: &Position,
        stack: &mut super::accumulator_layer_stacks::LayerStacksAccStack,
        cache: &mut Option<super::accumulator_layer_stacks::LayerStacksAccCache>,
    ) {
        ls_match_ft!(self, by_ft => by_ft.update_accumulator(pos, stack, cache))
    }

    #[cfg(feature = "layerstack-arch")]
    pub(super) fn prepare_accumulator_for_eval(
        &self,
        pos: &Position,
        stack: &mut super::accumulator_layer_stacks::LayerStacksAccStack,
        cache: &mut Option<super::accumulator_layer_stacks::LayerStacksAccCache>,
    ) {
        ls_match_ft!(self, by_ft => by_ft.prepare_accumulator::<false>(pos, stack, cache))
    }

    /// 新しい L1 サイズに対応する AccStack を作成
    #[cfg(feature = "layerstack-arch")]
    pub fn new_acc_stack(&self) -> super::accumulator_layer_stacks::LayerStacksAccStack {
        ls_match_ft!(self, by_ft => by_ft.new_acc_stack())
    }

    /// 新しい L1 サイズに対応する AccCache を作成
    #[cfg(feature = "layerstack-arch")]
    pub fn new_acc_cache(&self) -> super::accumulator_layer_stacks::LayerStacksAccCache {
        ls_match_ft!(self, by_ft => by_ft.new_acc_cache())
    }

    /// 診断ログ向け: refresh + evaluate_with_diagnostics を全 FT × 寸法の variant 上で実行する。
    ///
    /// `eval diag` USI コマンドから呼ばれる。FT/寸法の軸をすべて束ねた high-level helper。
    #[cfg(all(feature = "layerstack-arch", feature = "diagnostics"))]
    pub fn refresh_and_evaluate_with_diagnostics(&self, pos: &Position) -> Value {
        ls_match_ft!(self, by_ft => by_ft.refresh_and_evaluate_with_diagnostics(pos))
    }
}

#[cfg(all(feature = "nnue-runtime-dimensions", feature = "layerstack-arch"))]
pub(super) fn static_slot_available(
    feature: super::spec::FeatureSet,
    dims: (usize, usize, usize),
) -> bool {
    use super::spec::FeatureSet;
    // 指定された FT と寸法の組が build に含まれなければ静的型を生成できない。
    let ft = (matches!(feature, FeatureSet::HalfKP) && cfg!(feature = "ft-halfkp"))
        || (matches!(feature, FeatureSet::HalfKaSplit) && cfg!(feature = "ft-halfka_split"))
        || (matches!(feature, FeatureSet::HalfKaMerged) && cfg!(feature = "ft-halfka_merged"))
        || (matches!(feature, FeatureSet::HalfKaHmSplit) && cfg!(feature = "ft-halfka_hm_split"))
        || (matches!(feature, FeatureSet::HalfKaHmMerged) && cfg!(feature = "ft-halfka_hm_merged"));
    ft && match dims {
        (1536, 16, 32) => cfg!(feature = "layerstacks-1536x15x32"),
        (1536, 32, 32) => cfg!(feature = "layerstacks-1536x31x32"),
        (768, 16, 32) => cfg!(feature = "layerstacks-768x15x32"),
        (768, 8, 32) => cfg!(feature = "layerstacks-768x7x32"),
        (512, 16, 32) => cfg!(feature = "layerstacks-512x15x32"),
        (1024, 16, 32) => cfg!(feature = "layerstacks-1024x15x32"),
        (3072, 16, 32) => cfg!(feature = "layerstacks-3072x15x32"),
        (1024, 16, 64) => cfg!(feature = "layerstacks-1024x15x64"),
        (2304, 16, 64) => cfg!(feature = "layerstacks-2304x15x64"),
        (3072, 16, 64) => cfg!(feature = "layerstacks-3072x15x64"),
        (1536, 16, 64) => cfg!(feature = "layerstacks-1536x15x64"),
        _ => false,
    }
}

/// reader の現在位置から LayerStacks ヘッダ (version / hash / arch_len / arch) を peek する。
///
/// 戻り値は `(version, arch_str)`。arch_len は `MAX_ARCH_LEN` で検証する。
///
/// 読み取り後は `Seek::seek(SeekFrom::Start(original))` で reader 位置を巻き戻す。
/// `BufReader<File>` 等の seekable reader では seek 時に内部 buffer が破棄・再同期される
/// ため、後続の本読み込みに影響しない。peek 自体が失敗しても巻き戻しは試みる。
#[cfg(feature = "layerstack-arch")]
pub(super) fn peek_layer_stacks_header<R: Read + Seek>(
    reader: &mut R,
) -> io::Result<(u32, String)> {
    let original = reader.stream_position()?;
    let result = (|| -> io::Result<(u32, String)> {
        let mut buf4 = [0u8; 4];
        reader.read_exact(&mut buf4)?;
        let version = u32::from_le_bytes(buf4);
        reader.read_exact(&mut buf4)?; // ネットワークハッシュ
        reader.read_exact(&mut buf4)?;
        let arch_len = u32::from_le_bytes(buf4) as usize;
        if arch_len == 0 || arch_len > MAX_ARCH_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid arch string length: {arch_len} (max: {MAX_ARCH_LEN})"),
            ));
        }
        let mut arch = vec![0u8; arch_len];
        reader.read_exact(&mut arch)?;
        Ok((version, String::from_utf8_lossy(&arch).into_owned()))
    })();
    reader.seek(SeekFrom::Start(original))?;
    result
}

/// reader の現在位置から LayerStacks ヘッダの arch_str を peek し、FT を判別する。
///
/// tatara emit 形式の arch_str は `Features=<FT>(Friend)[<dim>->1536x2],...` で、
/// 共有 helper が EffectBucket alias、`Features=` keyword、旧 header の substring を
/// dynamic reader と同じ規則で判定する。明示された未知 keyword はエラーとし、
/// keyword が無く FT を特定できない旧 header だけ `FeatureSet::LayerStacks` へ fallback
/// して、上位の `read_with_feature_set` で HalfKaHmMerged 互換扱いにする。
///
/// 読み取り後の reader 位置は `peek_layer_stacks_header` が元の位置へ巻き戻す
/// (`read_with_source` はこの巻き戻しに依存する)。
#[cfg(feature = "layerstack-arch")]
fn peek_layer_stacks_feature_set<R: Read + Seek>(
    reader: &mut R,
) -> io::Result<super::spec::FeatureSet> {
    let (_, arch_str) = peek_layer_stacks_header(reader)?;
    validate_static_layer_stacks_head(&arch_str)?;
    detect_layer_stacks_feature_set(&arch_str)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))
}

fn validate_static_layer_stacks_head(arch: &str) -> io::Result<()> {
    #[cfg(not(ls_dense_concat))]
    return super::spec::require_split_skip_layer_stacks_head(arch, "SplitSkip LayerStacks build");

    #[cfg(ls_dense_concat)]
    {
        use super::spec::{LayerStacksHead, parse_layer_stacks_head};

        match parse_layer_stacks_head(arch)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?
        {
            LayerStacksHead::DenseConcat => Ok(()),
            LayerStacksHead::SplitSkip => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DenseConcat build requires Head=DenseConcat (model head is SplitSkip)",
            )),
        }
    }
}

#[cfg(ls_dense_concat)]
pub(super) fn validate_dense_concat_dimensions(
    arch: &str,
    expected: (usize, usize, usize),
) -> io::Result<()> {
    fn invalid() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, "Invalid DenseConcat network architecture")
    }

    FtQuantization::from_arch(arch)?;
    let mut tokens = arch.split(',').filter(|part| !part.starts_with("qa=")).peekable();
    let features = tokens.next().ok_or_else(invalid)?;
    let psqt = tokens.next_if(|part| part.starts_with("PSQT="));
    let threat = tokens.next_if(|part| part.starts_with("Threat="));
    let profile = tokens.next_if(|part| part.starts_with("ThreatProfile="));
    let effect = tokens.next_if(|part| part.starts_with("EffectBucket="));
    if tokens.next() != Some("Head=DenseConcat") {
        return Err(invalid());
    }
    let network = tokens.next().ok_or_else(invalid)?;
    let fv_scale = tokens.next_if(|part| part.starts_with("fv_scale="));
    let defended = tokens.next_if(|part| part.starts_with("ThreatDefended="));
    if defended.is_some() {
        super::spec::parse_threat_defended(arch).map_err(|_| invalid())?;
    }
    if tokens.next_if(|part| part.starts_with("PinnedPieces=")).is_some() {
        super::spec::parse_pinned_pieces(arch)?;
    }
    let threat_width = tokens.next_if(|part| part.starts_with("ThreatWidth="));
    let bucket = tokens.next_if(|part| part.starts_with("ls_bucket="));
    if tokens.next().is_some()
        || (threat.is_none() && (profile.is_some() || threat_width.is_some()))
        || [psqt, threat, profile, threat_width].into_iter().flatten().any(|token| {
            let (_, value) = token.split_once('=').expect("known token prefix");
            value.parse::<usize>().map_or(true, |n| n.to_string() != value)
        })
        || fv_scale.is_some_and(|token| {
            let value = &token["fv_scale=".len()..];
            value.parse::<i32>().map_or(true, |n| n.to_string() != value)
        })
        || bucket.is_some_and(|token| token["ls_bucket=".len()..].is_empty())
        || arch.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(invalid());
    }

    let input_dims = if let Some(effect) = effect {
        if !matches!(
            effect,
            "EffectBucket=2x2fixed"
                | "EffectBucket=2x2bucketed"
                | "EffectBucket=3x3fixed"
                | "EffectBucket=3x3bucketed"
        ) {
            return Err(invalid());
        }
        super::spec::parse_effect_bucket_config(effect)
            .ok_or_else(invalid)?
            .dimensions()
    } else {
        super::constants::HALFKA_HM_DIMENSIONS
    };
    // tatara は Threat 付きの net の Features= に駒の特徴と Threat の次元の和を書く。
    let threat_dims = threat.map_or(0, |token| token["Threat=".len()..].parse().unwrap_or(0));
    let input_dims = input_dims.checked_add(threat_dims).ok_or_else(invalid)?;
    let (ft, l1, l2) = expected;
    let actual = super::spec::parse_arch_dimensions(arch);
    if actual != expected || !super::dense_concat::is_supported_ft(ft) || (l1, l2) != (16, 64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "DenseConcat dimensions (FT, L1, L2) mismatch: model={actual:?}, build={expected:?}"
            ),
        ));
    }

    let ft2 = 2 * ft;
    let c0 = 2 * l1;
    let c = c0 + 2 * l2;
    if features != format!("Features=HalfKaHmMerged(Friend)[{input_dims}->{ft}x2]") {
        return Err(invalid());
    }
    let expected_network = format!(
        "Network=AffineTransform[1<-{c}](DenseConcat[{c}](AffineTransform[{l2}<-{c0}](SqrClippedReLU[{c0}](AffineTransform[{l1}<-{ft2}](InputSlice[{ft2}(0:{ft2})])))))"
    );
    if network != expected_network {
        return Err(invalid());
    }
    Ok(())
}

/// header の arch 文字列から LayerStacks の (L1, L2, L3) を決める。
///
/// 次元が arch 文字列に現れない旧 header 向けに `l1 == 0 → 1536`、
/// `(l2, l3) == (0, 0) → (16, 32)` の default を当てる。
///
/// 読み取り後の reader 位置は `peek_layer_stacks_header` が元の位置へ巻き戻す。
#[cfg(feature = "layerstack-arch")]
fn peek_layer_stacks_dimensions<R: Read + Seek>(
    reader: &mut R,
) -> io::Result<(usize, usize, usize)> {
    let (_, arch_str) = peek_layer_stacks_header(reader)?;
    validate_static_layer_stacks_head(&arch_str)?;
    #[cfg(ls_dense_concat)]
    validate_dense_concat_dimensions(&arch_str, (DENSE_CONCAT_FT, 16, 64))?;
    let (l1_from_arch, l2_from_arch, l3_from_arch) = super::spec::parse_arch_dimensions(&arch_str);
    let l1 = if l1_from_arch == 0 {
        1536
    } else {
        l1_from_arch
    };
    let (l2, l3) = match (l2_from_arch, l3_from_arch) {
        (0, 0) => (16, 32),
        dims => dims,
    };
    Ok((l1, l2, l3))
}

/// arch_str から LS の FT を判別する pure helper (peek の純粋ロジック部分)。
#[cfg(feature = "layerstack-arch")]
fn detect_layer_stacks_feature_set(arch_str: &str) -> Result<super::spec::FeatureSet, String> {
    use super::spec::FeatureSet as Fs;
    match super::spec::detect_layer_stacks_feature(arch_str) {
        Ok(feature) => Ok(feature),
        Err(_) => {
            // 明示 keyword の解析エラーを伝播し、keyword が無い旧 header だけ互換扱いする。
            super::spec::parse_layer_stacks_feature_set_keyword(arch_str)?;
            Ok(Fs::LayerStacks)
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(ls_dense_concat)]
    use super::DenseConcatLayerStacks as TestLayerStacks;
    use super::FtQuantization;
    #[cfg(not(ls_dense_concat))]
    use super::LayerStacks as TestLayerStacks;
    #[cfg(feature = "layerstack-arch")]
    use super::*;
    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    use crate::position::{Position, SFEN_HIRATE};

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn fixed_network_sizes() {
        use super::NetworkLayerStacks;
        use crate::nnue::ls_feature_spec::HalfKaHmMergedSpec;

        // x86_64 Linux の net が占めるキャッシュライン数を、3 軸対応で増やさない。
        let overhead = match (cfg!(feature = "nnue-psqt"), cfg!(feature = "nnue-threat")) {
            (false, false) => 128,
            (false, true) => 192,
            (true, false) => 320,
            (true, true) => 384,
        };
        macro_rules! check_size {
            ($l1:literal, $l2:literal, $l2in:literal, $padded:literal, $l3:literal, $ft:ty) => {
                assert_eq!(
                    std::mem::size_of::<NetworkLayerStacks<$l1, $l2, $l2in, $padded, $ft, $l3>>(),
                    2 * $l1 + overhead,
                )
            };
        }
        check_size!(2304, 16, 30, 32, 64, HalfKaHmMergedSpec);
        #[cfg(not(ls_dense_concat))]
        {
            use crate::nnue::ls_feature_spec::HalfKaHmSplitSpec;

            check_size!(512, 16, 30, 32, 32, HalfKaHmMergedSpec);
            check_size!(768, 8, 14, 32, 32, HalfKaHmMergedSpec);
            check_size!(768, 16, 30, 32, 32, HalfKaHmMergedSpec);
            check_size!(1024, 16, 30, 32, 32, HalfKaHmMergedSpec);
            check_size!(1536, 16, 30, 32, 32, HalfKaHmMergedSpec);
            check_size!(1536, 16, 30, 32, 32, HalfKaHmSplitSpec);
            check_size!(1536, 32, 62, 64, 32, HalfKaHmMergedSpec);
            check_size!(1536, 16, 30, 32, 64, HalfKaHmMergedSpec);
            check_size!(1024, 16, 30, 32, 64, HalfKaHmMergedSpec);
            check_size!(3072, 16, 30, 32, 32, HalfKaHmMergedSpec);
            check_size!(3072, 16, 30, 32, 64, HalfKaHmMergedSpec);
        }
    }

    #[cfg(feature = "layerstack-arch")]
    #[test]
    fn test_bucket_routing_only_calls_q16_for_q16_mode() {
        use super::super::network::{
            configure_layer_stack_routing, layer_stack_routing_test_guard,
            reset_layer_stack_progress_buckets, reset_layer_stack_progress_kpabs_weights,
        };

        let routing_guard = layer_stack_routing_test_guard();
        let mut pos = Position::new();
        pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
        reset_layer_stack_progress_kpabs_weights();

        for (mode, count, expected) in [
            (LayerStackBucketMode::KingRank9, None, 8),
            (LayerStackBucketMode::ProgressKPAbs, Some(4), 2),
            (LayerStackBucketMode::ProgressKPAbs, Some(1), 0),
        ] {
            configure_layer_stack_routing(mode, 9, count).unwrap();
            assert_eq!(
                compute_layer_stacks_bucket_index_with_q16(&pos, pos.side_to_move(), 9, || {
                    panic!("Q16 routing must not run for {mode:?}")
                }),
                expected
            );
            assert_eq!(compute_layer_stacks_bucket_index(&pos, pos.side_to_move(), 9), expected);
        }

        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbsQ16, 9, Some(4)).unwrap();
        let mut calls = 0;
        assert_eq!(
            compute_layer_stacks_bucket_index_with_q16(&pos, pos.side_to_move(), 9, || {
                calls += 1;
                3
            }),
            3
        );
        assert_eq!(calls, 1);
        reset_layer_stack_progress_buckets();
        drop(routing_guard);
    }

    #[cfg(feature = "layerstack-arch")]
    #[test]
    fn test_kingrank9_oracle_fixtures() {
        let fixtures = [
            (
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
                8,
                "先手番: 自玉5iは f_rank=8 で kF=6、敵玉5aは反転後 e_rank=8 で kE=2",
            ),
            (
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL w - 1",
                8,
                "後手番: 自玉5aは反転後 f_rank=8 で kF=6、敵玉5iは e_rank=8 で kE=2",
            ),
            (
                "4K4/9/9/9/9/9/4k4/9/9 b - 1",
                0,
                "先手番: 自玉5aは f_rank=0 で kF=0、敵玉5gは反転後 e_rank=2 で kE=0",
            ),
            (
                "9/9/9/K8/8k/9/9/9/9 b - 1",
                4,
                "先手番: 自玉9dは f_rank=3 で kF=3、敵玉1eは反転後 e_rank=4 で kE=1",
            ),
        ];

        for (sfen, expected, reason) in fixtures {
            let mut pos = Position::new();
            pos.set_sfen(sfen).expect("oracle SFEN should be valid");

            // 段一=0、段九=8。inverse() で盤面を180度回転する。
            assert_eq!(
                compute_layer_stack_kingrank9_bucket_index(
                    &pos,
                    pos.side_to_move(),
                    DEFAULT_NUM_BUCKETS,
                ),
                expected,
                "{reason}"
            );
        }
    }

    #[cfg(feature = "layerstack-arch")]
    #[test]
    #[should_panic(expected = "kingrank9 requires exactly 9 stored buckets")]
    fn test_kingrank9_rejects_non_nine_bucket_network() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .unwrap();

        compute_layer_stack_kingrank9_bucket_index(&pos, Color::Black, 4);
    }

    #[test]
    fn test_validate_layer_stacks_architecture_header() {
        use crate::nnue::spec::validate_layer_stacks_architecture_header as validate;
        assert_eq!(validate("FV_SCALE=16,Threat=216720,").unwrap(), Some(216720));
        assert_eq!(validate("Threat=96320,ThreatProfile=10,").unwrap(), Some(96320));
        assert_eq!(validate("ThreatProfile=10,Threat=96320,").unwrap(), Some(96320));
        assert_eq!(validate("ThreatProfile=10,").unwrap(), None);
        assert_eq!(validate("Threat=216720").unwrap(), Some(216720));
        assert_eq!(validate("PSQT=1,").unwrap(), None);
        assert!(validate("Threat=abc,").is_err());
        assert!(validate("Threat=0,").is_err());
        assert!(validate("Factorizer").is_err());
        assert_eq!(
            validate("Threat=192640,ThreatProfile=10,ThreatDefended=1").unwrap(),
            Some(192640)
        );
        for arch in [
            "ThreatDefended=1",
            "Threat=96320,ThreatProfile=10,ThreatDefended=1",
            "Threat=192640,ThreatProfile=1,ThreatDefended=1",
            "Threat=192640,ThreatProfile=10,ThreatDefended=0",
            "Threat=192640,ThreatProfile=10,ThreatDefended=1,ThreatDefended=1",
        ] {
            assert!(validate(arch).is_err(), "{arch}");
        }
    }

    #[cfg(all(feature = "nnue-threat", feature = "layerstack-arch"))]
    #[test]
    fn transform_accumulators_matches_combined_transform() {
        fn check<const N: usize, const QA: i16, const SHIFT: i32>() {
            let mut acc = AccumulatorLayerStacks::<N>::new();
            for side in 0..2 {
                for (i, x) in acc.accumulation[side].iter_mut().enumerate() {
                    *x = [i16::MIN, i16::MAX, -1, 0, 1, 64, 127, 200, 255, 300][(i + side) % 10];
                }
                for (i, x) in acc.threat_accumulation[side].iter_mut().enumerate() {
                    *x = ((i * 73 + side * 31) as i16).wrapping_mul(191);
                }
            }
            for side in [Color::Black, Color::White] {
                for has_threat in [false, true] {
                    let expected = with_combined_accumulators(
                        &acc,
                        side,
                        has_threat,
                        super::super::layer_stacks::sqr_clipped_relu_new_quantized::<N, QA, SHIFT>,
                    );
                    let actual = transform_accumulators::<N, QA, SHIFT>(&acc, side, has_threat);
                    assert_eq!(
                        actual.0, expected.0,
                        "N={N} QA={QA} side={side:?} threat={has_threat}"
                    );
                }
            }
        }
        check::<1536, 127, 7>();
        check::<1536, 255, 9>();
        check::<128, 127, 7>();
        check::<96, 127, 7>();
    }

    #[cfg(all(feature = "nnue-threat", feature = "layerstack-arch"))]
    #[test]
    fn partial_threat_forward_matches_zero_padded_scalar_and_avx512_lane_model() {
        #[cfg(ls_dense_concat)]
        const N: usize = super::DENSE_CONCAT_FT;
        #[cfg(not(ls_dense_concat))]
        const N: usize = if cfg!(feature = "layerstacks-1024x15x64") {
            1024
        } else if cfg!(feature = "layerstacks-2304x15x64") {
            2304
        } else {
            1536
        };
        let width = super::super::expected_threat_width(N);
        let half = width / 2;
        let mut acc = AccumulatorLayerStacks::<N>::new();
        for side in 0..2 {
            for (i, x) in acc.accumulation[side].iter_mut().enumerate() {
                *x = [i16::MIN, i16::MAX, -1, 0, 1, 64, 127, 128][(i + side) % 8];
            }
            for (i, x) in acc.threat_accumulation[side].iter_mut().enumerate() {
                *x = ((i * 73 + side * 31) as i16).wrapping_mul(191);
            }
        }
        let mut combined = [Aligned([0i16; N]); 2];
        for (side, output) in combined.iter_mut().enumerate() {
            add_i16_arrays(&mut output.0, acc.get(side), acc.get_threat(side));
            let mut expected = acc.accumulation[side];
            let compact = acc.get_threat(side);
            assert_eq!(compact.len(), width);
            assert!(half <= N / 2 && half.is_multiple_of(64));
            for (j, &value) in compact.iter().enumerate() {
                let column = if j < half { j } else { N / 2 + j - half };
                expected[column] = expected[column].wrapping_add(value);
            }
            assert_eq!(output.0, expected);
        }
        for (us, them) in [(0, 1), (1, 0)] {
            let mut actual = Aligned([0u8; N]);
            sqr_clipped_relu_transform(&combined[us].0, &combined[them].0, &mut actual.0);
            for (side, base) in [(us, 0), (them, N / 2)] {
                let threat = acc.get_threat(side);
                for block in 0..N / 128 {
                    let mut packed = [0u8; 64];
                    for (lane, byte) in packed.iter_mut().enumerate() {
                        let local = (lane / 16) * 8 + lane % 8 + ((lane % 16) / 8) * 32;
                        let i = block * 64 + local;
                        let (mut a, mut b) = (acc.get(side)[i], acc.get(side)[N / 2 + i]);
                        if block * 64 < half {
                            a = a.wrapping_add(threat[i]);
                            b = b.wrapping_add(threat[half + i]);
                        }
                        *byte =
                            ((i32::from(a).clamp(0, 127) * i32::from(b).clamp(0, 127)) >> 7) as u8;
                        assert_eq!(*byte, actual.0[base + i]);
                    }
                }
            }
        }
    }

    #[cfg(all(
        feature = "nnue-threat",
        feature = "layerstack-arch",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn loader_checks_threat_width_before_reading_ft() {
        #[cfg(ls_dense_concat)]
        const N: usize = super::DENSE_CONCAT_FT;
        #[cfg(not(ls_dense_concat))]
        const N: usize = if cfg!(feature = "layerstacks-1024x15x64") {
            1024
        } else if cfg!(feature = "layerstacks-2304x15x64") {
            2304
        } else {
            1536
        };
        const L3: usize = if cfg!(any(
            ls_dense_concat,
            feature = "layerstacks-1024x15x64",
            feature = "layerstacks-2304x15x64",
            feature = "layerstacks-1536x15x64"
        )) {
            64
        } else {
            32
        };
        let expected_width = super::super::expected_threat_width(N);
        for width in [128, expected_width, N] {
            #[cfg(not(ls_dense_concat))]
            let mut arch = format!(
                "Features=HalfKA_hm[138510->{N}x2],LayerStacks,l2=16,l3={L3},Threat=216720"
            );
            #[cfg(ls_dense_concat)]
            let mut arch =
                super::super::dense_concat_tests::dense_concat_threat_arch(N, 16, L3, 216_720);
            if width != N {
                use std::fmt::Write;
                write!(arch, ",ThreatWidth={width}").unwrap();
            }
            arch.push_str(",ls_bucket=ownking:2");
            let mut bytes = Vec::new();
            bytes.extend_from_slice(
                &super::super::constants::NNUE_VERSION_LAYERSTACK_NUM_BUCKETS.to_le_bytes(),
            );
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
            bytes.extend_from_slice(arch.as_bytes());
            bytes.extend_from_slice(&2u32.to_le_bytes());
            let error = NetworkLayerStacks::<
                N,
                16,
                30,
                32,
                super::super::ls_feature_spec::HalfKaHmMergedSpec,
                L3,
            >::read(&mut std::io::Cursor::new(bytes))
            .err()
            .unwrap();
            if width == expected_width {
                assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
            } else {
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("Threat width mismatch"), "{error}");
            }
        }
    }

    #[test]
    fn threat_width_header_validation() {
        use super::super::spec::parse_threat_width;
        assert_eq!(parse_threat_width("Threat=216720", 1536).unwrap(), 1536);
        for width in [256, 512, 768, 1536] {
            assert_eq!(
                parse_threat_width(&format!("Threat=216720,ThreatWidth={width}"), 1536).unwrap(),
                width
            );
        }
        for arch in [
            "ThreatWidth=512",
            "Threat=1,ThreatWidth=0",
            "Threat=1,ThreatWidth=129",
            "Threat=1,ThreatWidth=1664",
            "Threat=1,ThreatWidth=abc",
            "Threat=1,ThreatWidth=512,ThreatWidth=512",
        ] {
            assert!(parse_threat_width(arch, 1536).is_err(), "{arch}");
        }
    }

    #[cfg(not(ls_dense_concat))]
    #[test]
    fn saturation_uses_forward_accumulators() {
        use super::super::ls_feature_spec::HalfKpSpec;
        use super::*;
        let mut network = NetworkLayerStacks::<64, 16, 30, 32, HalfKpSpec> {
            feature_transformer: FeatureTransformerLayerStacks::for_accumulator_tests(),
            layer_stacks: TestLayerStacks::with_num_buckets(1),
            fv_scale: 1,
            num_buckets: 1,
            bucket_routing: BucketRouting::NONE,
            ft_quantization: FtQuantization::Qa127,
            _ft: PhantomData,
        };
        let bucket = &mut network.layer_stacks.buckets[0];
        bucket.edit_l1(|l1| l1.weights.make_mut().fill(4));
        bucket.l2.weights.make_mut().fill(4);
        bucket.output.weights.make_mut().fill(1);
        let mut acc = AccumulatorLayerStacks::<64>::new();
        acc.accumulation[0].fill(50);
        acc.accumulation[1].fill(30);
        #[cfg(feature = "nnue-threat")]
        {
            acc.threat_accumulation[0].fill(100);
            acc.threat_accumulation[1].fill(110);
            // 飽和加算ではなく i16 wrapping で合成される境界も固定する。
            acc.accumulation[0][0] = i16::MAX;
            acc.threat_accumulation[0][0] = 1;
        }
        for use_threat in [false, true] {
            #[cfg(not(feature = "nnue-threat"))]
            if use_threat {
                continue;
            }
            #[cfg(feature = "nnue-threat")]
            {
                network.feature_transformer.has_threat = use_threat;
            }
            for side in [Color::Black, Color::White] {
                let us = side as usize;
                let them = (!side) as usize;
                let expected = |perspective: usize| {
                    std::array::from_fn::<i16, 64, _>(|i| {
                        let piece = acc.accumulation[perspective][i];
                        #[cfg(feature = "nnue-threat")]
                        if use_threat {
                            return piece.wrapping_add(acc.threat_accumulation[perspective][i]);
                        }
                        piece
                    })
                };
                let us_expected = Aligned(expected(us));
                let them_expected = Aligned(expected(them));
                with_combined_accumulators(
                    &acc,
                    side,
                    #[cfg(feature = "nnue-threat")]
                    use_threat,
                    |us_actual, them_actual| {
                        assert_eq!(*us_actual, us_expected.0);
                        assert_eq!(*them_actual, them_expected.0);
                    },
                );
                let mut transformed = Aligned([0u8; 64]);
                sqr_clipped_relu_transform(&us_expected.0, &them_expected.0, &mut transformed.0);
                let mut expected_counts = LsSaturationCounts::default();
                let raw = network.layer_stacks.buckets[0]
                    .propagate_counting_saturation(&transformed.0, &mut expected_counts);
                let expected_ft = us_expected
                    .0
                    .iter()
                    .chain(them_expected.0.iter())
                    .filter(|&&x| x >= 127)
                    .count() as u64;
                let mut counts = LsSaturationCounts::default();
                assert_eq!(
                    network.accumulate_saturation_counts(&acc, side, 0, &mut counts),
                    expected_ft
                );
                assert_eq!(
                    (
                        counts.l1_act_sat,
                        counts.l1_act_total,
                        counts.l2_act_sat,
                        counts.l2_act_total
                    ),
                    (
                        expected_counts.l1_act_sat,
                        expected_counts.l1_act_total,
                        expected_counts.l2_act_sat,
                        expected_counts.l2_act_total
                    )
                );
                if use_threat {
                    assert_eq!(expected_ft, 127);
                    assert_eq!((counts.l1_act_sat, counts.l2_act_sat), (30, 32));
                } else {
                    assert_eq!((counts.l1_act_sat, counts.l2_act_sat), (0, 0));
                }
                let mut pos = Position::new();
                pos.set_sfen(if side == Color::Black {
                    "4k4/9/9/9/9/9/9/9/4K4 b - 1"
                } else {
                    "4k4/9/9/9/9/9/9/9/4K4 w - 1"
                })
                .unwrap();
                assert_eq!(
                    network.evaluate_with_bucket(&pos, &acc, 0),
                    Value::new(raw / get_fv_scale_override().unwrap_or(1))
                );
                #[cfg(feature = "nnue-psqt")]
                {
                    network.feature_transformer.has_psqt = true;
                    acc.psqt_accumulation[us][0] = 300;
                    acc.psqt_accumulation[them][0] = 100;
                    let mut psqt_counts = LsSaturationCounts::default();
                    assert_eq!(
                        network.accumulate_saturation_counts(&acc, side, 0, &mut psqt_counts),
                        expected_ft
                    );
                    assert_eq!(
                        (psqt_counts.l1_act_sat, psqt_counts.l2_act_sat),
                        (counts.l1_act_sat, counts.l2_act_sat)
                    );
                    assert_eq!(
                        network.evaluate_with_bucket(&pos, &acc, 0),
                        Value::new(raw.saturating_add(100) / get_fv_scale_override().unwrap_or(1))
                    );
                    network.feature_transformer.has_psqt = false;
                }
            }
        }
    }

    #[cfg(not(ls_dense_concat))]
    #[test]
    fn initialized_layerstack_forward_matches_explicit_buffer() {
        use super::super::ls_feature_spec::HalfKpSpec;
        use super::*;
        let mut network = NetworkLayerStacks::<64, 16, 30, 32, HalfKpSpec> {
            feature_transformer: FeatureTransformerLayerStacks::read(&mut std::io::repeat(0))
                .unwrap(),
            layer_stacks: TestLayerStacks::with_num_buckets(1),
            fv_scale: 16,
            num_buckets: 1,
            bucket_routing: BucketRouting::NONE,
            ft_quantization: FtQuantization::Qa127,
            _ft: PhantomData,
        };
        let bucket = &mut network.layer_stacks.buckets[0];
        bucket.edit_l1(|l1| {
            l1.weights.make_mut().fill(1);
            l1.biases.fill(1024);
        });
        bucket.l2.weights.make_mut().fill(1);
        bucket.l2.biases.fill(1024);
        bucket.output.weights.make_mut().fill(1);
        let mut acc = AccumulatorLayerStacks::<64>::new();
        for i in 0..64 {
            acc.accumulation[0][i] = (i * 7) as i16;
            acc.accumulation[1][i] = (255 - i * 3) as i16;
        }
        for side in [Color::Black, Color::White] {
            let mut pos = Position::new();
            pos.set_sfen(if side == Color::Black {
                "4k4/9/9/9/9/9/9/9/4K4 b - 1"
            } else {
                "4k4/9/9/9/9/9/9/9/4K4 w - 1"
            })
            .unwrap();
            let mut transformed = Aligned([0u8; 64]);
            sqr_clipped_relu_transform(
                acc.get(side as usize),
                acc.get(1 - side as usize),
                &mut transformed.0,
            );
            assert!(transformed.0.iter().any(|&v| v != 0));
            let expected = network.layer_stacks.evaluate_raw(0, &transformed.0)
                / get_fv_scale_override().unwrap_or(16);
            assert_eq!(network.evaluate_with_bucket(&pos, &acc, 0), Value::new(expected));
        }
    }

    #[cfg(all(
        not(feature = "nnue-effect-bucket"),
        any(
            not(ls_dense_concat),
            feature = "layerstacks-dense-concat-768x16x64",
            feature = "layerstacks-dense-concat-1536x16x64"
        )
    ))]
    fn check_packed8_accumulators<const N: usize>() {
        use super::super::ls_feature_spec::HalfKaHmMergedSpec;
        use super::super::piece_weights;
        use super::*;
        use crate::nnue::accumulator::{AlignedBox, WeightBox};
        use crate::nnue::accumulator_layer_stacks::AccumulatorCacheLayerStacks;
        use crate::types::Move;

        let mut pos = Position::new();
        pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
        let mut ft =
            FeatureTransformerLayerStacks::<N, HalfKaHmMergedSpec>::for_output_transform_tests();
        ft.biases.0.fill(41);
        ft.biases.0[0] = i16::MAX;
        ft.biases.0[N / 2] = i16::MIN;
        let mut weights = AlignedBox::new_zeroed(HalfKaHmMergedSpec::DIMENSIONS * N);
        for (i, value) in weights.iter_mut().enumerate() {
            *value = if i % 32 == 0 {
                if (i / N).is_multiple_of(2) { -127 } else { 127 }
            } else {
                (i.wrapping_mul(17) % 11) as i16 - 5
            };
        }
        let mut reference_weights = weights.clone().into();
        ft.weights = piece_weights::select(WeightBox::from(weights), None);
        assert_eq!(ft.piece_ft_storage(), "int8");

        #[cfg(feature = "nnue-psqt")]
        if N == 768 {
            ft.psqt_weights = AlignedBox::new_zeroed(HalfKaHmMergedSpec::DIMENSIONS).into();
            for (i, weight) in ft.psqt_weights.make_mut().iter_mut().enumerate() {
                *weight = (i % 17) as i32 - 8;
            }
            ft.psqt_num_buckets = 1;
            ft.has_psqt = true;
        }

        #[cfg(feature = "nnue-threat")]
        {
            use super::super::{threat_features, threat_width};
            let width = threat_width::width(N);
            let mut weights = AlignedBox::new_zeroed(threat_features::THREAT_DIMENSIONS * width);
            for (i, value) in weights.iter_mut().enumerate() {
                *value = ((i * 73 + i / width * 19) % 17) as i8 - 8;
            }
            ft.threat_weights = weights.into();
        }

        #[cfg(not(ls_dense_concat))]
        let layer_stacks = {
            let mut layers = TestLayerStacks::with_num_buckets(1);
            let bucket = &mut layers.buckets[0];
            bucket.edit_l1(|l1| l1.weights.make_mut().fill(1));
            bucket.l2.weights.make_mut().fill(1);
            bucket.output.weights.make_mut().fill(8);
            layers
        };
        #[cfg(ls_dense_concat)]
        let layer_stacks = {
            let mut bytes = vec![0; 4];
            for (inputs, outputs) in [(N, 16), (32, 64), (160, 1)] {
                bytes.resize(bytes.len() + 4 * outputs, 0);
                bytes.resize(bytes.len() + inputs * outputs, 1);
            }
            TestLayerStacks::read(&mut bytes.as_slice(), 1).unwrap()
        };
        let mut net = NetworkLayerStacks::<N, 16, 30, 32, HalfKaHmMergedSpec, 64> {
            feature_transformer: ft,
            layer_stacks,
            fv_scale: 16,
            num_buckets: 1,
            bucket_routing: BucketRouting::NONE,
            ft_quantization: FtQuantization::Qa127,
            _ft: PhantomData,
        };

        let moves = [
            "7g7f", "3c3d", "8h2b+", "3a2b", "B*7g", "B*3c", "5i6h", "5a6b", "6h5i",
        ];
        for use_threat in [false, true] {
            #[cfg(feature = "nnue-threat")]
            {
                net.feature_transformer.has_threat = use_threat;
            }
            #[cfg(not(feature = "nnue-threat"))]
            if use_threat {
                continue;
            }

            pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
            let mut packed = AccumulatorStackLayerStacks::<N>::new();
            let mut reference = AccumulatorStackLayerStacks::<N>::new();
            let mut packed_cache = AccumulatorCacheLayerStacks::new();
            let mut reference_cache = AccumulatorCacheLayerStacks::new();
            let mut nonzero_score = false;
            for (ply, move_text) in
                std::iter::once(None).chain(moves.into_iter().map(Some)).enumerate()
            {
                if let Some(move_text) = move_text {
                    let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
                    assert!(pos.is_legal(mv));
                    let dirty = pos.do_move(mv, pos.gives_check(mv));
                    for stack in [&mut packed, &mut reference] {
                        stack.push();
                        stack.current_mut().dirty_piece = dirty;
                    }
                }

                // 3 手分をまとめて適用。玉が動く 7 手目では親も未計算で Finny に戻る。
                if !matches!(ply, 0 | 3 | 4 | 7..=9) {
                    continue;
                }
                if ply == 3 {
                    assert_eq!(packed.find_usable_accumulator(4), Some((0, 3)));
                    #[cfg(feature = "nnue-threat")]
                    if use_threat {
                        use super::super::{accumulator::IndexList, threat_features};
                        let mut ancestor = threat_features::ThreatAncestor::new(&pos);
                        for index in (1..=ply).rev() {
                            ancestor.undo(&packed.entry_at(index).dirty_piece);
                        }
                        assert!(
                            [Color::Black, Color::White]
                                .into_iter()
                                .all(|side| ancestor.same_mirror(side))
                        );
                        assert!(threat_features::append_threat_endpoint_diff(
                            &ancestor,
                            &mut std::array::from_fn(|_| IndexList::new()),
                            &mut std::array::from_fn(|_| IndexList::new()),
                        ));
                    }
                }
                if ply == 7 {
                    assert_eq!(packed.find_usable_accumulator(4), None);
                }

                // 1536 幅の 3 手目では祖先探索上限により、通常の full refresh を通る。
                let cached = ply != 3 || use_threat;
                let ft = &mut net.feature_transformer;
                ft.ensure_accumulator(&pos, &mut packed, cached.then_some(&mut packed_cache));
                std::mem::swap(&mut ft.weights, &mut reference_weights);
                assert_eq!(ft.piece_ft_storage(), "i16");
                ft.ensure_accumulator(&pos, &mut reference, cached.then_some(&mut reference_cache));
                let mut fresh = AccumulatorLayerStacks::new();
                ft.refresh_accumulator(&pos, &mut fresh);
                std::mem::swap(&mut ft.weights, &mut reference_weights);

                let actual = &packed.current().accumulator;
                let reference_acc = &reference.current().accumulator;
                assert!(actual.computed_accumulation && reference_acc.computed_accumulation);
                for expected in [reference_acc, &fresh] {
                    assert_eq!(actual.accumulation, expected.accumulation, "width={N}, ply={ply}");
                    #[cfg(feature = "nnue-threat")]
                    assert_eq!(actual.threat_accumulation, expected.threat_accumulation);
                    #[cfg(feature = "nnue-psqt")]
                    assert_eq!(actual.psqt_accumulation, expected.psqt_accumulation);
                    let score = net.evaluate_bucket(&pos, expected, 0);
                    assert_eq!(net.evaluate_bucket(&pos, actual, 0), score);
                    nonzero_score |= score.1 != 0;
                }
                #[cfg(feature = "threat-refresh")]
                if use_threat {
                    for qa in [FtQuantization::Qa127, FtQuantization::Qa255] {
                        net.ft_quantization = qa;
                        let expected = net.evaluate_bucket(&pos, actual, 0);
                        net.feature_transformer.refresh_threat = true;
                        let refreshed = net.evaluate_bucket(&pos, actual, 0);
                        net.feature_transformer.refresh_threat = false;
                        assert_eq!(refreshed, expected, "width={N}, ply={ply}, QA={qa:?}");
                    }
                }
            }
            assert!(nonzero_score);
        }
    }

    #[cfg(all(
        not(feature = "nnue-effect-bucket"),
        any(
            not(ls_dense_concat),
            feature = "layerstacks-dense-concat-768x16x64",
            feature = "layerstacks-dense-concat-1536x16x64"
        )
    ))]
    #[cfg_attr(
        not(all(target_arch = "x86_64", target_feature = "avx2")),
        ignore = "requires an AVX2 or AVX-512F/BW build"
    )]
    #[test]
    fn packed8_search_updates_match_i16() {
        #[cfg(any(not(ls_dense_concat), feature = "layerstacks-dense-concat-768x16x64"))]
        check_packed8_accumulators::<768>();
        #[cfg(any(not(ls_dense_concat), feature = "layerstacks-dense-concat-1536x16x64"))]
        check_packed8_accumulators::<1536>();
    }

    fn synthetic_evaluate_with_bucket_matches_scalar<const N: usize, const L2: usize>(
        use_threat: bool,
        ft_quantization: FtQuantization,
    ) {
        use super::super::ls_feature_spec::HalfKpSpec;
        use super::*;
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x1536_0016_0009);
        let mut bytes = Vec::new();
        const FC0_OUT: usize = 16;
        let output_input = if cfg!(ls_dense_concat) {
            2 * FC0_OUT + 2 * L2
        } else {
            L2
        };
        for _ in 0..DEFAULT_NUM_BUCKETS {
            bytes.extend_from_slice(&0u32.to_le_bytes());
            for (input, output) in [(N, FC0_OUT), (32, L2), (output_input, 1)] {
                for _ in 0..output {
                    bytes.extend_from_slice(&rng.random_range(-1024i32..1024).to_le_bytes());
                }
                bytes.extend((0..input * output).map(|_| rng.random_range(-8i8..8) as u8));
            }
        }
        let network = NetworkLayerStacks::<N, FC0_OUT, 30, 32, HalfKpSpec, L2> {
            feature_transformer: FeatureTransformerLayerStacks::for_output_transform_tests(),
            layer_stacks: TestLayerStacks::read(&mut &bytes[..], DEFAULT_NUM_BUCKETS).unwrap(),
            fv_scale: 16,
            num_buckets: DEFAULT_NUM_BUCKETS,
            bucket_routing: BucketRouting::NONE,
            ft_quantization,
            _ft: PhantomData,
        };
        #[cfg(feature = "nnue-threat")]
        let network = {
            let mut network = network;
            network.feature_transformer.has_threat = use_threat;
            network
        };
        #[cfg(not(feature = "nnue-threat"))]
        assert!(!use_threat);
        let qa = i32::from(ft_quantization.max_factor());
        let divisor = match ft_quantization {
            FtQuantization::Qa127 => 128,
            FtQuantization::Qa255 => 512,
        };
        let mut acc = AccumulatorLayerStacks::<N>::new();
        for _ in 0..8 {
            for perspective in 0..2 {
                for i in 0..N {
                    acc.accumulation[perspective][i] = match ft_quantization {
                        FtQuantization::Qa127 => rng.random_range(-32..160),
                        FtQuantization::Qa255 => rng.random_range(-32..300),
                    };
                    #[cfg(feature = "nnue-threat")]
                    if use_threat && i < acc.threat_accumulation[perspective].len() {
                        if i % 31 == 0 {
                            acc.accumulation[perspective][i] = i16::MAX;
                            acc.threat_accumulation[perspective][i] = 1;
                        } else if i % 2 == 0 {
                            acc.threat_accumulation[perspective][i] = rng.random_range(-64..64);
                        } else {
                            acc.accumulation[perspective][i] = rng.random();
                            acc.threat_accumulation[perspective][i] = rng.random();
                        }
                    }
                }
            }
            for side in [Color::Black, Color::White] {
                let mut pos = Position::new();
                pos.set_sfen(if side == Color::Black {
                    "4k4/9/9/9/9/9/9/9/4K4 b - 1"
                } else {
                    "4k4/9/9/9/9/9/9/9/4K4 w - 1"
                })
                .unwrap();
                // 自然順のスカラー変換と従来の密 L1 を参照にし、視点の順序も検証する。
                let mut transformed = Aligned([0u8; N]);
                for (perspective, base) in [(side, 0), (!side, (N / 2))] {
                    let values = acc.get(perspective as usize);
                    for i in 0..(N / 2) {
                        #[cfg(feature = "nnue-threat")]
                        let (a, b) = if use_threat {
                            let threat = acc.get_threat(perspective as usize);
                            let width = super::super::expected_threat_width(N);
                            assert_eq!(threat.len(), width);
                            if i < width / 2 {
                                (
                                    values[i].wrapping_add(threat[i]),
                                    values[i + N / 2].wrapping_add(threat[width / 2 + i]),
                                )
                            } else {
                                (values[i], values[i + N / 2])
                            }
                        } else {
                            (values[i], values[i + N / 2])
                        };
                        #[cfg(not(feature = "nnue-threat"))]
                        let (a, b) = (values[i], values[i + N / 2]);
                        transformed.0[base + i] =
                            (i32::from(a).clamp(0, qa) * i32::from(b).clamp(0, qa) / divisor) as u8;
                    }
                }
                let mut input = [0u8; N];
                network.transform_for_l1(&acc, side, &mut input);
                assert_eq!(input, transformed.0, "side={side:?}");
                for bucket in 0..DEFAULT_NUM_BUCKETS {
                    let raw = network.layer_stacks.evaluate_raw(bucket, &transformed.0);
                    let expected = raw / get_fv_scale_override().unwrap_or(network.fv_scale);
                    assert_eq!(
                        network.evaluate_with_bucket_and_raw(&pos, &acc, bucket),
                        (Value::new(expected), raw),
                        "side={side:?}, bucket={bucket}"
                    );
                }
            }
        }
    }

    #[test]
    fn synthetic_fused_shapes_evaluate_with_bucket_match_legacy() {
        #[cfg(ls_dense_concat)]
        synthetic_evaluate_with_bucket_matches_scalar::<{ super::DENSE_CONCAT_FT }, 64>(
            false,
            FtQuantization::Qa127,
        );
        #[cfg(not(ls_dense_concat))]
        {
            synthetic_evaluate_with_bucket_matches_scalar::<2304, 64>(false, FtQuantization::Qa127);
            synthetic_evaluate_with_bucket_matches_scalar::<1024, 64>(false, FtQuantization::Qa127);
            synthetic_evaluate_with_bucket_matches_scalar::<1536, 32>(false, FtQuantization::Qa127);
            synthetic_evaluate_with_bucket_matches_scalar::<1536, 64>(false, FtQuantization::Qa127);
            synthetic_evaluate_with_bucket_matches_scalar::<3072, 64>(false, FtQuantization::Qa127);
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn synthetic_threat_evaluation_matches_scalar_for_both_sides() {
        #[cfg(ls_dense_concat)]
        const SHAPE: (usize, usize) = (super::DENSE_CONCAT_FT, 64);
        #[cfg(not(ls_dense_concat))]
        const SHAPE: (usize, usize) = if cfg!(feature = "layerstacks-1024x15x64") {
            (1024, 64)
        } else if cfg!(feature = "layerstacks-1536x15x64") {
            (1536, 64)
        } else if cfg!(feature = "layerstacks-2304x15x64") {
            (2304, 64)
        } else {
            (1536, 32)
        };
        synthetic_evaluate_with_bucket_matches_scalar::<{ SHAPE.0 }, { SHAPE.1 }>(
            true,
            FtQuantization::Qa127,
        );
    }

    #[test]
    fn qa255_static_evaluation_matches_scalar_with_and_without_threat() {
        #[cfg(ls_dense_concat)]
        const WIDTH: usize = super::DENSE_CONCAT_FT;
        #[cfg(not(ls_dense_concat))]
        const WIDTH: usize = 1536;
        synthetic_evaluate_with_bucket_matches_scalar::<WIDTH, 64>(false, FtQuantization::Qa255);
        #[cfg(feature = "nnue-threat")]
        if super::super::expected_threat_width(WIDTH) <= WIDTH {
            synthetic_evaluate_with_bucket_matches_scalar::<WIDTH, 64>(true, FtQuantization::Qa255);
        }
        #[cfg(not(ls_dense_concat))]
        synthetic_evaluate_with_bucket_matches_scalar::<3072, 64>(false, FtQuantization::Qa255);
    }

    /// LayerStacks NNUEファイルの読み込みと評価テスト
    ///
    /// このテストは外部NNUEファイルが必要なため通常はスキップ。
    /// 実行方法: `cargo test test_load_layer_stacks_file -- --ignored`
    ///
    /// テスト結果 (epoch82.nnue):
    /// - FT bias sum: -1
    /// - FT weight nonzero: 2,143,627
    /// - L1 bias (bucket 0): [-15, 57, -182, -97, -202, -55, 120, 1, 87, -133, -16, 44, -27, -37, -201, -186]
    /// - Initial position score: 0 (epoch82は学習初期のため)
    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    #[ignore]
    fn test_load_layer_stacks_file() {
        const TEST_L1: usize = crate::nnue::constants::NNUE_PYTORCH_L1;
        let routing_guard = crate::nnue::network::layer_stack_routing_test_guard();
        use crate::nnue::layer_stacks::{compute_bucket_index, sqr_clipped_relu_transform};

        // テスト用NNUEファイルのパスを設定してください
        let path = std::env::var("NNUE_TEST_FILE")
            .unwrap_or_else(|_| "/path/to/your/layer_stacks.nnue".to_string());

        let network = match NetworkLayerStacks1536x16x32::load(path) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("Skipping test: {e}");
                return;
            }
        };

        // 評価前に routing の明示設定が必要。smoke 用に stored=routing の progresskpabs
        // (係数ゼロ = 常に中央 bucket) を使う。
        crate::nnue::configure_layer_stack_routing(
            crate::nnue::LayerStackBucketMode::ProgressKPAbs,
            network.num_buckets,
            Some(network.num_buckets),
        )
        .unwrap();

        // Feature Transformer のバイアスが読み込まれていることを確認
        let bias_sum: i64 = network.feature_transformer.biases.0.iter().map(|&x| x as i64).sum();
        eprintln!("FT bias sum: {bias_sum}");

        // Feature Transformer の重みの一部を確認
        let weights = || network.feature_transformer.piece_weights();
        let weight_sample: Vec<i16> = weights().take(10).collect();
        eprintln!("FT weight sample (first 10): {weight_sample:?}");

        // 異なるオフセットで重みを確認
        let weight_total = weights().len();
        let weight_nonzero: usize = weights().filter(|&x| x != 0).count();
        eprintln!("FT weight total: {weight_total}, nonzero: {weight_nonzero}");

        // 中間位置の重みをサンプル
        let mid_offset = weight_total / 2;
        let weight_mid_sample: Vec<i16> = weights().skip(mid_offset).take(10).collect();
        eprintln!("FT weight sample (mid): {weight_mid_sample:?}");

        // 最初のnonzero重みの位置を探す
        let first_nonzero_pos = weights().position(|x| x != 0);
        if let Some(weight_pos) = first_nonzero_pos {
            let sample_end = (weight_pos + 10usize).min(weight_total);
            let first_nonzero_sample: Vec<i16> =
                weights().skip(weight_pos).take(sample_end - weight_pos).collect();
            eprintln!("First nonzero at position {weight_pos}, sample: {first_nonzero_sample:?}");
            // 特徴インデックスを計算 (weight layout: [feature_index][output_dim])
            let feature_idx = weight_pos / TEST_L1;
            eprintln!("  -> Feature index: {feature_idx}");
        }

        // LayerStacks の重みの一部を確認
        let l1_bias_sample: Vec<i32> = network.layer_stacks.buckets[0].l1().biases.to_vec();
        eprintln!("L1 bias (bucket 0): {l1_bias_sample:?}");

        // 初期局面を評価
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();

        // アクティブ特徴量を確認
        use crate::nnue::features::{FeatureSet, HalfKaHmMergedFeatureSet};
        use crate::types::Color;
        let active_black = HalfKaHmMergedFeatureSet::collect_active_indices(&pos, Color::Black);
        eprintln!("Active features for Black: {} features", active_black.len());
        let first_5: Vec<usize> = active_black.iter().take(5).collect();
        eprintln!("  First 5 indices: {first_5:?}");

        // 最初のアクティブ特徴量の重みを確認
        if let Some(first_idx) = active_black.iter().next() {
            let offset = first_idx * TEST_L1;
            eprintln!("  Weight offset for feature {first_idx}: {offset}");
            if offset + 10 <= weight_total {
                let active_weight_sample: Vec<i16> = weights().skip(offset).take(10).collect();
                eprintln!("  Weight sample for first active feature: {active_weight_sample:?}");
            }
        }

        let mut acc = AccumulatorLayerStacks::<TEST_L1>::new();
        network.refresh_accumulator(&pos, &mut acc);

        // Accumulatorの値を確認
        let black_acc = acc.get(0);
        let white_acc = acc.get(1);
        let black_acc_sum: i64 = black_acc.iter().map(|&x| x as i64).sum();
        let white_acc_sum: i64 = white_acc.iter().map(|&x| x as i64).sum();
        eprintln!("Black acc sum: {black_acc_sum}, White acc sum: {white_acc_sum}");
        eprintln!("Black acc sample (first 10): {:?}", &black_acc[0..10]);

        // アキュムレータの統計
        let black_min = black_acc.iter().copied().min().unwrap_or(0);
        let black_max = black_acc.iter().copied().max().unwrap_or(0);
        let black_positive: usize = black_acc.iter().filter(|&&x| x > 0).count();
        eprintln!(
            "Black acc: min={black_min}, max={black_max}, positive={black_positive}/{TEST_L1}"
        );

        // 前半と後半の統計（SqrClippedReLUでペア乗算される）
        let half = TEST_L1 / 2;
        let first_half = &black_acc[0..half];
        let second_half = &black_acc[half..TEST_L1];
        let first_positive: usize = first_half.iter().filter(|&&x| x > 0).count();
        let second_positive: usize = second_half.iter().filter(|&&x| x > 0).count();
        eprintln!(
            "First half positive: {first_positive}/{half}, Second half positive: {second_positive}/{half}"
        );

        // ペア乗算で非ゼロになるペアの数
        let mut pairs_both_positive = 0usize;
        for i in 0..half {
            if first_half[i] > 0 && second_half[i] > 0 {
                pairs_both_positive += 1;
            }
        }
        eprintln!("Pairs where both halves > 0: {pairs_both_positive}/{half}");

        // SqrClippedReLU変換後の値を確認
        let mut transformed: Aligned<[u8; TEST_L1]> = Aligned([0u8; TEST_L1]);
        sqr_clipped_relu_transform(black_acc, white_acc, &mut transformed.0);
        let transformed_sum: u64 = transformed.0.iter().map(|&x| x as u64).sum();
        let transformed_nonzero: usize = transformed.0.iter().filter(|&&x| x > 0).count();
        eprintln!("Transformed sum: {transformed_sum}, nonzero count: {transformed_nonzero}");
        eprintln!("Transformed sample (first 20): {:?}", &transformed.0[0..20]);

        // バケットインデックスを計算（玉の段に基づく）
        let side_to_move = pos.side_to_move();
        let f_king = pos.king_square(side_to_move);
        let e_king = pos.king_square(!side_to_move);
        let (f_rank, e_rank) =
            crate::nnue::layer_stacks::compute_king_ranks(side_to_move, f_king, e_king);
        let bucket_index = compute_bucket_index(f_rank, e_rank);
        eprintln!("King ranks: f={f_rank}, e={e_rank}, bucket index: {bucket_index}");

        // LayerStacks の生スコアを計算
        let raw_score = network.layer_stacks.evaluate_raw(bucket_index, &transformed.0);
        eprintln!("Raw score (before /fv_scale): {raw_score}, fv_scale: {}", network.fv_scale);

        // 評価値を計算
        let value = network.evaluate(&pos, &acc);
        eprintln!("Initial position score: {}", value.raw());

        // 評価値が妥当な範囲内であることを確認（-1000〜1000）
        assert!(value.raw().abs() < 1000, "Score {} is out of expected range", value.raw());

        // 様々な局面での評価値を確認
        eprintln!("\n=== Various positions ===");
        let test_positions = [
            ("初期局面", "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1"),
            ("後手1歩得", "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPP1/1B5R1/LNSGKGSNL b p 1"),
            ("先手1歩得", "lnsgkgsnl/1r5b1/pppppppp1/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b P 1"),
            ("後手飛車落ち", "lnsgkgsnl/7b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1"),
            ("先手角得", "lnsgkgsnl/1r7/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b B 1"),
        ];

        for (name, sfen) in test_positions {
            pos.set_sfen(sfen).unwrap();
            network.refresh_accumulator(&pos, &mut acc);

            // raw score（/600前）を計算
            let (us_acc, them_acc) = (acc.get(0), acc.get(1));
            let mut transformed: Aligned<[u8; TEST_L1]> = Aligned([0u8; TEST_L1]);
            sqr_clipped_relu_transform(us_acc, them_acc, &mut transformed.0);
            let stm = pos.side_to_move();
            let f_k = pos.king_square(stm);
            let e_k = pos.king_square(!stm);
            let (f_r, e_r) = crate::nnue::layer_stacks::compute_king_ranks(stm, f_k, e_k);
            let bucket_idx = compute_bucket_index(f_r, e_r);
            let raw = network.layer_stacks.evaluate_raw(bucket_idx, &transformed.0);

            let val = network.evaluate(&pos, &acc);
            eprintln!("{:15}: {:6} (raw: {:6})", name, val.raw(), raw);
        }

        drop(routing_guard);
    }

    /// `detect_layer_stacks_feature_set` が underscore / PascalCase の arch_str を
    /// 5 FT 全てで正しく分岐することを確認する。
    ///
    /// 実 NNUE の arch_str は `LayerStacks` キーワードを含まないため、`SqrClippedReLU`
    /// と `ClippedReLU` の混在指紋で `parse_feature_set_from_arch` は `LayerStacks` を
    /// 返してしまう (旧バグの根因)。`detect_layer_stacks_feature_set` は `Features=`
    /// keyword 優先で FT を識別する。
    #[cfg(feature = "layerstack-arch")]
    #[test]
    fn test_detect_feature_set_from_real_arch_strings() {
        use crate::nnue::spec::FeatureSet as Fs;

        let cases: &[(&str, Fs)] = &[
            (
                "Features=HalfKA(Friend)[138510->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaSplit,
            ),
            (
                "Features=HalfKA_merged(Friend)[131949->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaMerged,
            ),
            (
                "Features=HalfKA_hm_split(Friend)[76950->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmSplit,
            ),
            (
                "Features=HalfKA_hm(Friend)[73305->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMerged,
            ),
            (
                "Features=HalfKP(Friend)[125388->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKP,
            ),
            (
                "Features=HalfKaSplit(Friend)[138510->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaSplit,
            ),
            (
                "Features=HalfKaMerged(Friend)[131949->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaMerged,
            ),
            (
                "Features=HalfKaHmSplit(Friend)[76950->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmSplit,
            ),
            (
                "Features=HalfKaHmMerged(Friend)[73305->1536x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMerged,
            ),
            (
                "Features=HalfKP(Friend)[125388->1536x2],PSQT=9,Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKP,
            ),
            (
                "Features=HalfKaHmMerged(Friend)[73305->1536x2],PSQT=9,Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMerged,
            ),
            (
                "Features=HalfKaHmMerged(Friend)[73305->1536x2],EffectBucket=2x2fixed,Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMergedEffectBucket,
            ),
            (
                "Features=HalfKaHmMerged(Friend)[293220->1536x2],E4=2x2fixed,Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMergedEffectBucket,
            ),
            (
                "Features=HalfKaHmMerged(Friend)[293220->1536x2],E4=4xfixed,Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-30](SqrClippedReLU[30](AffineTransform[16<-3072](InputSlice[3072(0:3072)]))))),fv_scale=28",
                Fs::HalfKaHmMergedEffectBucket,
            ),
        ];

        for (arch_str, expected) in cases {
            let got = detect_layer_stacks_feature_set(arch_str).unwrap();
            assert_eq!(
                got, *expected,
                "arch_str={arch_str:?} → expected {expected:?}, got {got:?}"
            );
        }
    }

    /// FT を特定できない旧 header との互換性のため `LayerStacks` fallback を維持する。
    #[cfg(feature = "layerstack-arch")]
    #[test]
    fn test_detect_feature_set_fallback() {
        use crate::nnue::spec::FeatureSet as Fs;
        // FT 未指定の旧 header を HalfKaHmMerged 互換で読むため fallback を維持する。
        let got = detect_layer_stacks_feature_set("LayerStacks(...)").unwrap();
        assert_eq!(got, Fs::LayerStacks);
        // FT を特定できない旧 header も同じ互換経路で読む。
        let got = detect_layer_stacks_feature_set("unknown-arch-string").unwrap();
        assert_eq!(got, Fs::LayerStacks);
        // dynamic reader と同じ substring 判定にし、旧 header でも dispatch を一致させる。
        let got = detect_layer_stacks_feature_set("legacy-HalfKP").unwrap();
        assert_eq!(got, Fs::HalfKP);
        let err = detect_layer_stacks_feature_set(
            "Features=UnknownHalfKaHmMerged(Friend)[73305->1536x2]",
        )
        .unwrap_err();
        assert!(err.contains("Unknown feature set keyword"));
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-512x15x32",
        feature = "ft-halfka_hm_merged",
        not(feature = "nnue-effect-bucket")
    ))]
    #[test]
    fn read_with_feature_set_rejects_effect_bucket_alias_without_feature() {
        use crate::nnue::spec::FeatureSet;

        fn read_error(effect_bucket_token: &str) -> io::Error {
            let arch = format!(
                "Features=HalfKaHmMerged(Friend)[293220->512x2],{effect_bucket_token},l2=16,l3=32"
            );
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&NNUE_VERSION_HALFKA.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
            bytes.extend_from_slice(arch.as_bytes());
            let mut reader = Cursor::new(bytes);

            // 強制された FT dispatch でも effect-bucket の互換性検査を素通りさせない。
            match LayerStacksNetwork::read_with_feature_set(
                &mut reader,
                FeatureSet::HalfKaHmMerged,
                512,
                16,
                32,
                None,
            ) {
                Ok(_) => panic!("effect bucket model must be rejected"),
                Err(err) => err,
            }
        }

        let canonical = read_error("EffectBucket=2x2fixed");
        let alias = read_error("E4=4xfixed");
        assert_eq!(canonical.kind(), io::ErrorKind::Unsupported);
        assert_eq!(alias.kind(), canonical.kind());
        assert_eq!(alias.to_string(), canonical.to_string());
    }
}
