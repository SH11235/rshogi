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
use super::net_delta::{NetCoefficientId, NetTensorKind, NetTensorShape, add_i32_delta};
use super::network::{
    LayerStackBucketMode, effective_fv_scale, get_layer_stack_bucket_mode,
    get_layer_stack_progress_buckets, get_layer_stack_progress_kpabs_weights,
    parse_fv_scale_from_arch,
};
#[cfg(feature = "nnue-threat")]
use super::threat_width::ThreatColumns;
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
            weights.bucket_index(pos, routing_buckets)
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
    #[cfg(feature = "nnue-threat")] threat: ThreatColumns,
    f: impl FnOnce(&[i16; L1], &[i16; L1]) -> R,
) -> R {
    let (us, them) = if side_to_move == Color::Black {
        (acc.get(0), acc.get(1))
    } else {
        (acc.get(1), acc.get(0))
    };
    #[cfg(ls_merged_threat)]
    if threat == ThreatColumns::Merged {
        let [us, them] = [us, them].map(|row| {
            let mut columns = Aligned(*row);
            super::ft_pair::unpair_columns(&mut columns.0);
            columns
        });
        return f(&us.0, &them.0);
    }
    #[cfg(feature = "nnue-threat")]
    if threat != ThreatColumns::Absent {
        let (us_threat, them_threat) = if side_to_move == Color::Black {
            (acc.get_threat(0), acc.get_threat(1))
        } else {
            (acc.get_threat(1), acc.get_threat(0))
        };
        let mut us_combined = Aligned([0i16; L1]);
        let mut them_combined = Aligned([0i16; L1]);
        add_i16_arrays(&mut us_combined.0, us, us_threat);
        add_i16_arrays(&mut them_combined.0, them, them_threat);
        #[cfg(ls_paired_columns)]
        if threat == ThreatColumns::Paired {
            super::ft_pair::unpair_columns(&mut us_combined.0);
            super::ft_pair::unpair_columns(&mut them_combined.0);
        }
        return f(&us_combined.0, &them_combined.0);
    }
    f(us, them)
}

/// 両視点の駒 (と Threat) の accumulator から、評価に使う L1 入力を作る。
///
/// FT の変換と L1 の積和を融合したカーネルを使わないときの評価経路で使う。AVX2 では Threat を合算した配列を
/// 作らず、変換の中で足す。
#[inline]
pub(super) fn transform_accumulators<const L1: usize, const QA: i16, const SHIFT: i32>(
    acc: &AccumulatorLayerStacks<L1>,
    side_to_move: Color,
    #[cfg(feature = "nnue-threat")] threat: ThreatColumns,
) -> Aligned<[u8; L1]> {
    #[cfg(all(
        feature = "nnue-threat",
        target_arch = "x86_64",
        target_feature = "avx2",
        not(all(target_feature = "avx512f", target_feature = "avx512bw"))
    ))]
    if !threat.separate_rows(acc, [0, 1])[0].is_empty()
        && super::layer_stacks::threat_transform_supported::<L1>()
    {
        let (us, them) = (side_to_move as usize, (!side_to_move) as usize);
        #[cfg(ls_paired_columns)]
        if threat == ThreatColumns::Paired {
            return super::layer_stacks::sqr_clipped_relu_new_with_threat::<L1, true, QA, SHIFT>(
                acc.get(us),
                acc.get(them),
                acc.get_threat(us),
                acc.get_threat(them),
            );
        }
        return super::layer_stacks::sqr_clipped_relu_new_with_threat::<L1, false, QA, SHIFT>(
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
        threat,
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
    /// 真なら `FV_SCALE` の上書きを受けず、`fv_scale` をそのまま使う
    pub(crate) fv_scale_fixed: bool,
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
        let mut feature_transformer = FeatureTransformerLayerStacks::read_with_source(
            reader,
            #[cfg(feature = "prepacked-nnue")]
            packed,
        )?;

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
                let header_profile_id = super::spec::parse_threat_profile(&arch_str)
                    .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
                if let Some(header_profile_id) = header_profile_id {
                    reader.read_exact(&mut buf4)?;
                    let model_profile_id = u32::from_le_bytes(buf4);
                    super::spec::check_stored_threat_profile(header_profile_id, model_profile_id)
                        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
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

        #[cfg(ls_paired_columns)]
        feature_transformer.pair_columns();
        feature_transformer.share_weights();

        Ok(Self {
            feature_transformer,
            layer_stacks,
            fv_scale,
            fv_scale_fixed: false,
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
                    .l2()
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
            NetTensorKind::FtBias => self.feature_transformer.add_bias_delta(id.index, delta),
            NetTensorKind::L2Weight => self.layer_stacks.buckets
                [id.bucket.expect("validated bucket")]
            .edit_l2(|l2| l2.apply_file_weight_delta(id.index, delta)),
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

    /// 評価値の除数を固定し、`FV_SCALE` の上書きを受けないようにする。`None` なら net 自身の値で固定する。
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn fix_fv_scale(&mut self, scale: Option<i32>) {
        self.fv_scale = scale.unwrap_or(self.fv_scale);
        self.fv_scale_fixed = true;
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
            self.feature_transformer.threat_columns(),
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
            self.feature_transformer.threat_columns(),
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
        let threat = self.feature_transformer.threat_columns();
        let evaluate_incremental = || match self.ft_quantization {
            FtQuantization::Qa127 => bucket.evaluate_accumulators_quantized::<127, 7>(
                acc,
                side_to_move,
                #[cfg(feature = "nnue-threat")]
                threat,
            ),
            FtQuantization::Qa255 => bucket.evaluate_accumulators_quantized::<255, 9>(
                acc,
                side_to_move,
                #[cfg(feature = "nnue-threat")]
                threat,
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

        let fv_scale = effective_fv_scale(self.fv_scale, self.fv_scale_fixed);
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

        #[cfg(ls_paired_columns)]
        let unpaired = {
            let mut unpaired = acc.clone();
            self.feature_transformer.unpair_accumulator(pos, &mut unpaired);
            unpaired
        };
        #[cfg(ls_paired_columns)]
        let acc = &unpaired;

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

        let fv_scale = effective_fv_scale(self.fv_scale, self.fv_scale_fixed);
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

    /// 評価値の除数を固定し、`FV_SCALE` の上書きを受けないようにする
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn fix_fv_scale(&mut self, scale: Option<i32>) {
        ls_match_size!(self, net => net.fix_fv_scale(scale))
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
            Some(stack.progress_kpabs_weights().bucket_index(pos, routing_buckets))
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

    /// 評価値の除数を固定し、`FV_SCALE` の上書きを受けないようにする
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn fix_fv_scale(&mut self, scale: Option<i32>) {
        ls_match_ft!(self, by_ft => by_ft.fix_fv_scale(scale))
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

    let (base_name, base_dims) = if cfg!(feature = "ft-halfka_merged") {
        ("HalfKaMerged", super::constants::HALFKA_MERGED_DIMENSIONS)
    } else {
        ("HalfKaHmMerged", super::constants::HALFKA_HM_DIMENSIONS)
    };
    let input_dims = if let Some(effect) = effect {
        if cfg!(feature = "ft-halfka_merged") {
            return Err(invalid());
        }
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
        base_dims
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
    if features != format!("Features={base_name}(Friend)[{input_dims}->{ft}x2]") {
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
                    let threat = ThreatColumns::separate(has_threat);
                    let expected = with_combined_accumulators(
                        &acc,
                        side,
                        threat,
                        super::super::layer_stacks::sqr_clipped_relu_new_quantized::<N, QA, SHIFT>,
                    );
                    let actual = transform_accumulators::<N, QA, SHIFT>(&acc, side, threat);
                    assert_eq!(
                        actual.0, expected.0,
                        "N={N} QA={QA} side={side:?} threat={has_threat}"
                    );
                    #[cfg(ls_paired_columns)]
                    if has_threat && super::super::ft_pair::supported::<N>() {
                        let mut paired = acc.clone();
                        for perspective in 0..2 {
                            super::super::ft_pair::pair_columns(paired.get_mut(perspective));
                            super::super::ft_pair::pair_columns(paired.get_threat_mut(perspective));
                        }
                        let actual = transform_accumulators::<N, QA, SHIFT>(
                            &paired,
                            side,
                            ThreatColumns::Paired,
                        );
                        assert_eq!(actual.0, expected.0, "paired N={N} QA={QA} side={side:?}");
                    }
                }
            }
        }
        check::<1536, 127, 7>();
        check::<1536, 255, 9>();
        check::<128, 127, 7>();
        check::<96, 127, 7>();
    }

    #[cfg(all(
        not(feature = "nnue-effect-bucket"),
        any(
            not(ls_dense_concat),
            feature = "layerstacks-dense-concat-768x16x64",
            feature = "layerstacks-dense-concat-1024x16x64",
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
        ft.weights = piece_weights::select(WeightBox::from(weights));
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
            bucket.edit_l2(|l2| l2.weights.make_mut().fill(1));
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
            fv_scale_fixed: false,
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
            feature = "layerstacks-dense-concat-1024x16x64",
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
        #[cfg(feature = "layerstacks-dense-concat-1024x16x64")]
        check_packed8_accumulators::<1024>();
        #[cfg(feature = "layerstacks-dense-concat-1536x16x64")]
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
            fv_scale_fixed: false,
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
        #[cfg(feature = "nnue-psqt")]
        let network = {
            let mut network = network;
            network.feature_transformer.has_psqt = true;
            network
        };
        let qa = i32::from(ft_quantization.max_factor());
        let divisor = match ft_quantization {
            FtQuantization::Qa127 => 128,
            FtQuantization::Qa255 => 512,
        };
        let mut acc = AccumulatorLayerStacks::<N>::new();
        #[cfg(ls_paired_columns)]
        let paired = {
            let mut paired = network.clone();
            paired.feature_transformer.pair_columns();
            assert_eq!(
                paired.feature_transformer.threat_columns() == ThreatColumns::Paired,
                use_threat && super::super::ft_pair::supported::<N>()
            );
            paired
        };
        // 駒の重みが i8 で、玉の行も駒の一覧から引く特徴量なら、駒と Threat を 1 本にまとめる。
        #[cfg(ls_merged_threat)]
        let merged = {
            let empty = super::super::accumulator::AlignedBox::<i16>::new_zeroed(0);
            let mut feature_transformer =
                FeatureTransformerLayerStacks::for_output_transform_tests();
            feature_transformer.has_threat = use_threat;
            feature_transformer.weights = super::super::piece_weights::select(empty.into());
            feature_transformer.pair_columns();
            let merged = NetworkLayerStacks::<N, FC0_OUT, 30, 32, HalfKaHmMergedSpec, L2> {
                feature_transformer,
                layer_stacks: network.layer_stacks.clone(),
                fv_scale: network.fv_scale,
                fv_scale_fixed: false,
                num_buckets: DEFAULT_NUM_BUCKETS,
                bucket_routing: BucketRouting::NONE,
                ft_quantization,
                _ft: PhantomData,
            };
            assert_eq!(
                merged.feature_transformer.threat_columns() == ThreatColumns::Merged,
                use_threat && super::super::ft_pair::supported::<N>()
            );
            merged
        };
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
            #[cfg(feature = "nnue-psqt")]
            for value in acc.psqt_accumulation.as_flattened_mut() {
                *value = rng.random_range(-100_000..100_000);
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
                    // 手番側の PSQT から相手側の PSQT を引いた値の半分を、FV_SCALE の除算前に加える。
                    #[cfg(feature = "nnue-psqt")]
                    let score = raw
                        + (acc.psqt_accumulation[side as usize][bucket]
                            - acc.psqt_accumulation[!side as usize][bucket])
                            / 2;
                    #[cfg(not(feature = "nnue-psqt"))]
                    let score = raw;
                    let expected =
                        score / crate::nnue::get_fv_scale_override().unwrap_or(network.fv_scale);
                    assert_eq!(
                        network.evaluate_with_bucket_and_raw(&pos, &acc, bucket),
                        (Value::new(expected), raw),
                        "side={side:?}, bucket={bucket}"
                    );
                }
                // 駒の累積値に Threat を足し込んだ形でも、評価が一致する。
                #[cfg(ls_merged_threat)]
                if merged.feature_transformer.threat_columns() == ThreatColumns::Merged {
                    let mut encoded = acc.clone();
                    for perspective in 0..2 {
                        let threat = *acc.get_threat(perspective);
                        let row = encoded.get_mut(perspective);
                        for (value, threat) in row.iter_mut().zip(threat) {
                            *value = value.wrapping_add(threat);
                        }
                        super::super::ft_pair::pair_columns(row);
                    }
                    merged.transform_for_l1(&encoded, side, &mut input);
                    assert_eq!(input, transformed.0, "merged, side={side:?}");
                    for bucket in 0..DEFAULT_NUM_BUCKETS {
                        assert_eq!(
                            merged.evaluate_with_bucket_and_raw(&pos, &encoded, bucket),
                            network.evaluate_with_bucket_and_raw(&pos, &acc, bucket),
                            "merged, side={side:?}, bucket={bucket}"
                        );
                    }
                }
                // 2 列ずつ組にした累積値でも、変換と評価が列ごとの形と一致する。
                #[cfg(ls_paired_columns)]
                if paired.feature_transformer.threat_columns() == ThreatColumns::Paired {
                    let mut encoded = acc.clone();
                    for perspective in 0..2 {
                        super::super::ft_pair::pair_columns(encoded.get_mut(perspective));
                        super::super::ft_pair::pair_columns(encoded.get_threat_mut(perspective));
                    }
                    paired.transform_for_l1(&encoded, side, &mut input);
                    assert_eq!(input, transformed.0, "paired, side={side:?}");
                    for bucket in 0..DEFAULT_NUM_BUCKETS {
                        assert_eq!(
                            paired.evaluate_with_bucket_and_raw(&pos, &encoded, bucket),
                            network.evaluate_with_bucket_and_raw(&pos, &acc, bucket),
                            "paired, side={side:?}, bucket={bucket}"
                        );
                    }
                    paired.feature_transformer.unpair_accumulator(&pos, &mut encoded);
                    assert_eq!(encoded.accumulation, acc.accumulation);
                    assert_eq!(encoded.threat_accumulation, acc.threat_accumulation);
                }
            }
        }
    }

    /// 1536 次元の net のファイルは生成と読み込みに時間がかかるので、構造体を直接組み立てる。
    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged",
        not(feature = "nnue-effect-bucket"),
        not(ls_dense_concat)
    ))]
    #[test]
    fn typed_layer_stacks_match_full_refresh_and_reload() {
        use super::super::accumulator_layer_stacks::LayerStacksAccStack;
        use super::super::network::NNUENetwork;
        use super::super::search_evaluator::{SearchEvaluator, tests::check_typed_evaluator};
        use std::sync::Arc;

        type Net = NetworkLayerStacks<1536, 16, 30, 32, HalfKaHmMergedSpec>;
        const NUM_BUCKETS: usize = 2;
        let mut bytes = Vec::new();
        for bucket in 0..NUM_BUCKETS {
            bytes.extend_from_slice(&0u32.to_le_bytes());
            for (input, output) in [(1536, 16), (32, 32), (32, 1)] {
                for i in 0..output {
                    bytes.extend_from_slice(&(64 * (i + bucket) as i32).to_le_bytes());
                }
                bytes.extend((0..input * output).map(|i| ((i * 7 + i / 32) % 5) as u8));
            }
        }
        let build = |bias: i16| Net {
            feature_transformer: {
                let mut ft =
                    FeatureTransformerLayerStacks::<1536, HalfKaHmMergedSpec>::for_accumulator_tests(
                    );
                ft.biases.0.fill(bias);
                ft
            },
            layer_stacks: TestLayerStacks::read(&mut &bytes[..], NUM_BUCKETS).unwrap(),
            fv_scale: 16,
            fv_scale_fixed: false,
            num_buckets: NUM_BUCKETS,
            bucket_routing: BucketRouting::from_spec(Some("ownking:5".parse().unwrap())),
            ft_quantization: FtQuantization::Qa127,
            _ft: PhantomData,
        };
        let wrap = |network: Net| {
            NNUENetwork::LayerStacks(Arc::new(LayerStacksNetwork::HalfKaHmMerged(
                LsNetByFt::L1536x16x32(Box::new(network)),
            )))
        };
        let mut network = build(40);
        for (i, weight) in network.feature_transformer.weights.make_mut().iter_mut().enumerate() {
            *weight = ((i as u32).wrapping_mul(0x9e37_79b9) >> 28) as i16 - 8;
        }
        check_typed_evaluator(wrap(network), wrap(build(50)), |evaluator| {
            let SearchEvaluator::LayerStacks {
                stack: LayerStacksAccStack::L1536x16x32(stack),
                ..
            } = evaluator
            else {
                unreachable!("LayerStacks 1536x16x32 以外の評価器")
            };
            stack.current().accumulator.accumulation.as_flattened().to_vec()
        });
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
            // FT 未指定の旧 header は HalfKaHmMerged 互換で読む。
            ("LayerStacks(...)", Fs::LayerStacks),
        ];

        for (arch_str, expected) in cases {
            let got = detect_layer_stacks_feature_set(arch_str).unwrap();
            assert_eq!(
                got, *expected,
                "arch_str={arch_str:?} → expected {expected:?}, got {got:?}"
            );
        }
    }
}
