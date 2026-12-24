//! FeatureTransformerLayerStacks - LayerStacksアーキテクチャ用のL1次元Feature Transformer
//!
//! 5 種類の FT (HalfKp / HalfKaSplit / HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged)
//! から、片側 L1 次元×両視点の中間表現を生成する。
//! FT 軸は `LsFeatureSpec` trait + `PhantomData<FT>` で type level に表現し、
//! monomorphization で既存 HalfKaHmMerged 専用実装と bit-identical な機械語を得る。

use super::accumulator::{Aligned, AlignedBox, WeightBox};
use super::accumulator::{DirtyPiece, IndexList, MAX_ACTIVE_FEATURES, MAX_CHANGED_FEATURES};
use super::accumulator_layer_stacks::{
    AccumulatorCacheLayerStacks, AccumulatorLayerStacks, AccumulatorStackLayerStacks,
};
use super::bona_piece::BonaPiece;
#[cfg(feature = "nnue-psqt")]
use super::constants::MAX_LAYER_STACK_PSQT_BUCKETS;
#[cfg(not(feature = "nnue-effect-bucket"))]
use super::features::Feature;
use super::features::FeatureSet;
use super::leb128::read_layer_stacks_ft_i16;
use super::ls_feature_spec::LsFeatureSpec;
use super::piece_list::PieceNumber;
use super::piece_weights::{self, PieceWeight, PieceWeights, with_piece_weights};
#[cfg(feature = "nnue-threat")]
use super::stats::count_threat_multiply;
use super::stats::{count_refresh, count_update};
#[cfg(feature = "nnue-threat")]
use super::threat_features::{self, MAX_CHANGED_THREAT_FEATURES, THREAT_DIMENSIONS};
#[cfg(feature = "nnue-threat")]
use super::threat_width::{ThreatAccumulation, width as threat_width};
#[cfg(feature = "nnue-effect-bucket")]
use super::{EFFECT_BUCKET_CONFIG, append_active_effect_bucket};
use crate::position::Position;
use crate::types::Color;
use std::io::{self, Read};
use std::marker::PhantomData;

#[cfg(all(test, not(feature = "nnue-effect-bucket")))]
#[path = "ls_finny_tests.rs"]
mod ls_finny_tests;

#[cfg(feature = "nnue-threat")]
struct ThreatRefreshBatch {
    indices: [std::mem::MaybeUninit<usize>; 192],
    len: usize,
    first: bool,
}

#[cfg(feature = "nnue-threat")]
impl ThreatRefreshBatch {
    fn new() -> Self {
        Self {
            indices: [std::mem::MaybeUninit::uninit(); 192],
            len: 0,
            first: true,
        }
    }

    #[inline]
    fn push<const N: usize, FT: LsFeatureSpec>(
        &mut self,
        ft: &FeatureTransformerLayerStacks<N, FT>,
        accumulation: &mut ThreatAccumulation<N>,
        index: usize,
    ) {
        self.indices[self.len].write(index);
        self.len += 1;
        if self.len == self.indices.len() {
            self.flush(ft, accumulation);
        }
    }

    #[inline]
    fn flush<const N: usize, FT: LsFeatureSpec>(
        &mut self,
        ft: &FeatureTransformerLayerStacks<N, FT>,
        accumulation: &mut ThreatAccumulation<N>,
    ) {
        // SAFETY: len を変えるのは push (1 つ書いて 1 増やし、満杯なら flush する) と flush (0 に戻す)
        // だけなので、len は配列の長さ以下で、先頭 len 個は書き込み済み。
        // MaybeUninit<usize> と usize は同じ配置。
        let indices =
            unsafe { std::slice::from_raw_parts(self.indices.as_ptr().cast::<usize>(), self.len) };
        if self.first {
            ft.apply_threat_refresh_batch::<true>(accumulation, indices);
        } else if self.len != 0 {
            ft.apply_threat_refresh_batch::<false>(accumulation, indices);
        }
        self.first = false;
        self.len = 0;
    }
}

/// 特徴インデックスの範囲外アクセス時のパニック
#[cold]
#[inline(never)]
fn feature_index_oob(index: usize, max: usize) -> ! {
    panic!("Feature index out of range: {index} (max: {max})")
}

#[inline]
fn append_changed_indices<FT: LsFeatureSpec>(
    dirty_piece: &DirtyPiece,
    perspective: Color,
    king_sq: crate::types::Square,
    removed: &mut IndexList<MAX_CHANGED_FEATURES>,
    added: &mut IndexList<MAX_CHANGED_FEATURES>,
) {
    let indexer = FT::feature_indexer(perspective, king_sq);
    let index = |bp: BonaPiece| {
        (bp != BonaPiece::ZERO
            && (FT::INCLUDE_KING_IN_PIECE_LIST
                || (bp.value() as usize) < super::bona_piece::FE_END))
            .then(|| indexer(bp))
    };
    removed.extend_pairs(
        added,
        (0..dirty_piece.dirty_num as usize).map(|i| {
            let cp = &dirty_piece.changed_piece[i];
            if perspective == Color::Black {
                (index(cp.old_piece.fb), index(cp.new_piece.fb))
            } else {
                (index(cp.old_piece.fw), index(cp.new_piece.fw))
            }
        }),
    );
}

#[inline]
fn append_active_indices<FT: LsFeatureSpec>(
    pos: &Position,
    perspective: Color,
    active: &mut IndexList<MAX_ACTIVE_FEATURES>,
) {
    #[cfg(feature = "nnue-effect-bucket")]
    {
        append_active_effect_bucket(pos, EFFECT_BUCKET_CONFIG, perspective, active);
        // effect bucket の列挙は FT weight 行数の範囲内が前提 (add_weights の境界条件)。
        debug_assert!(active.iter().all(|i| i < FT::DIMENSIONS));
    }
    #[cfg(not(feature = "nnue-effect-bucket"))]
    <FT::Feature as Feature>::append_active_indices(pos, perspective, active);
}

#[inline]
#[cfg(all(test, not(feature = "nnue-effect-bucket")))]
fn feature_index_from_bona_piece<FT: LsFeatureSpec>(
    bp: BonaPiece,
    perspective: Color,
    king_sq: crate::types::Square,
) -> usize {
    FT::feature_index(bp, perspective, king_sq)
}

/// nnue-pytorch用のFeatureTransformer（L1次元出力）
///
/// `FT` は LS の Feature Transformer 軸 (5 種類のうち 1 つ) を表す marker type。
/// 駒 FT 係数は [`Self::piece_weights`] で列挙し、[`Self::piece_weight`] で個別に取得できる。
#[repr(C, align(64))]
#[derive(Clone)]
pub struct FeatureTransformerLayerStacks<const L1: usize, FT: LsFeatureSpec> {
    /// バイアス `[L1]`
    pub biases: Aligned<[i16; L1]>,

    /// 重み `[FT::DIMENSIONS][L1]`
    /// 64バイトアラインメントで確保
    pub(super) weights: PieceWeights,

    /// PSQT バイアス（先頭 `num_buckets` 個のみ有効、それ以降はゼロ）
    ///
    /// 配列のサイズは hot-path 固定 (`MAX_LAYER_STACK_PSQT_BUCKETS`) だが、有効範囲は
    /// `num_buckets` で動的に決まる。未使用エリアは load 時に 0 で初期化され、
    /// `psqt_add_or_sub` が `n` 引数で範囲を絞るため副作用無し。
    #[cfg(feature = "nnue-psqt")]
    pub(crate) psqt_biases: [i32; MAX_LAYER_STACK_PSQT_BUCKETS],

    /// PSQT 重み (長さ = `FT::DIMENSIONS × num_buckets`、layout
    /// `psqt_weights[feature_idx * num_buckets + bucket]`)
    #[cfg(feature = "nnue-psqt")]
    pub(crate) psqt_weights: WeightBox<i32>,

    /// PSQT 重みの bucket 数 (= net file の `num_buckets`)。
    ///
    /// `has_psqt == false` のとき `0`。このとき `add/sub_psqt_weights` は
    /// `has_psqt` ガード (`refresh_psqt` / 各 caller) により呼ばれないため、
    /// `0` が伝播して `index * 0 = 0` で誤動作する経路は無い。
    #[cfg(feature = "nnue-psqt")]
    pub(crate) psqt_num_buckets: usize,

    /// PSQT が有効か（アーキテクチャ文字列で判定）
    #[cfg(feature = "nnue-psqt")]
    pub(crate) has_psqt: bool,

    /// Threat 重み [THREAT_DIMENSIONS × T]
    #[cfg(feature = "nnue-threat")]
    pub(crate) threat_weights: WeightBox<i8>,
    #[cfg(feature = "king-features")]
    has_pins: bool,

    /// Threat が有効か（アーキテクチャ文字列で判定）
    #[cfg(feature = "nnue-threat")]
    pub(crate) has_threat: bool,

    #[cfg(feature = "threat-refresh")]
    pub(super) threat_defended: bool,

    #[cfg(feature = "threat-refresh")]
    pub(super) refresh_threat: bool,

    _ft: PhantomData<FT>,
}

/// PSQT アキュムレータ (`[i32; MAX_LAYER_STACK_PSQT_BUCKETS]`) の先頭 `n` 要素に
/// `weights[0..n]` を加算 (`ADD = true`) または減算する。
///
/// `n` はネットに格納された bucket 数。`[n..MAX]` は更新しない。
/// 呼び出し元は `weights` が少なくとも `n` 個の連続した i32 を指すことを保証する。
#[cfg(feature = "nnue-psqt")]
#[inline(always)]
fn psqt_add_or_sub<const ADD: bool>(
    psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS],
    weights: *const i32,
    n: usize,
) {
    debug_assert!(n <= MAX_LAYER_STACK_PSQT_BUCKETS);

    #[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
    {
        // SAFETY: 各 offset は n 未満。mask は両配列の [offset..n] 内のレーンだけを有効にし、
        // AVX-512 の masked load/store は無効レーンのメモリにアクセスしない。
        unsafe {
            use std::arch::x86_64::*;
            let acc_ptr = psqt_acc.as_mut_ptr();
            for offset in (0..n).step_by(16) {
                let remaining = (n - offset).min(16);
                let mask = ((1u32 << remaining) - 1) as __mmask16;
                let a = _mm512_maskz_loadu_epi32(mask, acc_ptr.add(offset));
                let w = _mm512_maskz_loadu_epi32(mask, weights.add(offset));
                let result = if ADD {
                    _mm512_add_epi32(a, w)
                } else {
                    _mm512_sub_epi32(a, w)
                };
                _mm512_mask_storeu_epi32(acc_ptr.add(offset), mask, result);
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        not(target_feature = "avx512f")
    ))]
    {
        // SAFETY: covered は n 未満。mask は両配列の [covered..n] 内のレーンだけを有効にし、
        // AVX2 の masked load/store は無効レーンのメモリにアクセスしない。
        unsafe {
            use std::arch::x86_64::*;
            let acc_ptr = psqt_acc.as_mut_ptr();
            let indices = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
            let mut covered = 0usize;
            while covered < n {
                let remaining = (n - covered).min(8) as i32;
                let r = _mm256_set1_epi32(remaining);
                let mask = _mm256_cmpgt_epi32(r, indices);
                let a = _mm256_maskload_epi32(acc_ptr.add(covered), mask);
                let w = _mm256_maskload_epi32(weights.add(covered), mask);
                let result = if ADD {
                    _mm256_add_epi32(a, w)
                } else {
                    _mm256_sub_epi32(a, w)
                };
                _mm256_maskstore_epi32(acc_ptr.add(covered), mask, result);
                covered += 8;
            }
        }
    }

    // 上記のいずれの SIMD path にも該当しない build (SSE2 のみ / NEON / WASM /
    // その他) は、有効な PSQT bucket 数だけを更新する scalar fallback。
    #[cfg(not(any(
        all(target_arch = "x86_64", target_feature = "avx512f"),
        all(target_arch = "x86_64", target_feature = "avx2"),
    )))]
    {
        // SAFETY: 呼び出し元は `weights` が n 個 i32 連続して読めることを保証する。
        let w_slice: &[i32] = unsafe { std::slice::from_raw_parts(weights, n) };
        for (acc, &w) in psqt_acc[..n].iter_mut().zip(w_slice) {
            if ADD {
                *acc = acc.wrapping_add(w);
            } else {
                *acc = acc.wrapping_sub(w);
            }
        }
    }
}

impl<const L1: usize, FT: LsFeatureSpec> FeatureTransformerLayerStacks<L1, FT> {
    /// 入力済み accumulator の出力変換テスト用。refresh / update 用の重みは持たない。
    #[cfg(test)]
    pub(crate) fn for_output_transform_tests() -> Self {
        Self {
            biases: Aligned([0; L1]),
            weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_accumulator_tests() -> Self {
        Self {
            biases: Aligned([0; L1]),
            weights: AlignedBox::new_zeroed(FT::DIMENSIONS * L1).into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 1,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(FT::DIMENSIONS).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(THREAT_DIMENSIONS * threat_width(L1)).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        }
    }

    /// PSQT と Threat の重みをプロセス間共有メモリへ移行する。
    #[cfg(any(feature = "nnue-psqt", feature = "nnue-threat"))]
    pub(crate) fn share_auxiliary_weights(&mut self) {
        #[cfg(feature = "nnue-psqt")]
        self.psqt_weights.share("FT psqt");
        #[cfg(feature = "nnue-threat")]
        self.threat_weights.share("FT threat");
    }

    /// ファイル上の駒 FT 係数をフラットなインデックスで取得する。
    ///
    /// `index` が [`Self::piece_weights`] の長さ以上の場合はパニックする。
    pub fn piece_weight(&self, index: usize) -> i16 {
        piece_weights::coefficient(&self.weights, index)
    }

    /// 駒 FT 係数をファイルと同じ順序（特徴インデックス、出力次元の順）で返す。
    ///
    /// 圧縮格納時は元の i16 配列を解放するため、係数は非公開の格納領域からイテレータで返す。
    /// イテレータの `len()` で係数の総数を取得できる。
    pub fn piece_weights(&self) -> impl ExactSizeIterator<Item = i16> + '_ {
        piece_weights::coefficients(&self.weights)
    }

    /// 駒 FT のメモリ上の格納形式を返す。
    pub fn piece_ft_storage(&self) -> &'static str {
        piece_weights::storage(&self.weights)
    }

    #[cfg(test)]
    fn unpacked_for_tests(&self) -> PieceTransformer<'_, L1, FT, i16> {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        let weights = match &self.weights {
            PieceWeights::I16(weights) => weights,
            PieceWeights::I8(_) => panic!("test requires unpacked FT weights"),
        };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        let weights = &self.weights;
        PieceTransformer {
            ft: self,
            rows: weights,
        }
    }

    fn validate_width() -> io::Result<()> {
        // 固定幅の駒 FT 更新は SIMD ベクトル単位で処理する。
        let lanes = if cfg!(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        )) {
            32
        } else if cfg!(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        )) {
            16
        } else if cfg!(any(
            all(target_arch = "x86_64", target_feature = "sse2", not(target_feature = "avx2")),
            all(target_arch = "wasm32", target_feature = "simd128")
        )) {
            8
        } else {
            return Ok(());
        };
        if L1 == 0 || !L1.is_multiple_of(lanes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Fixed-width LayerStacks FT width must be a positive multiple of {lanes}, got {L1}"
                ),
            ));
        }
        Ok(())
    }

    /// ファイルから読み込み（非圧縮形式）
    pub fn read<R: Read>(reader: &mut R) -> io::Result<Self> {
        Self::validate_width()?;
        // バイアスを読み込み
        let mut biases = [0i16; L1];
        let mut buf = [0u8; 2];
        for bias in biases.iter_mut() {
            reader.read_exact(&mut buf)?;
            *bias = i16::from_le_bytes(buf);
        }

        // 重みを読み込み
        let weight_size = FT::DIMENSIONS * L1;
        let mut weights = AlignedBox::new_zeroed(weight_size);
        for weight in weights.iter_mut() {
            reader.read_exact(&mut buf)?;
            *weight = i16::from_le_bytes(buf);
        }

        Ok(Self {
            biases: Aligned(biases),
            weights: piece_weights::select(weights.into(), None),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        })
    }

    /// LEB128圧縮形式から読み込み（自動検出）
    ///
    /// 圧縮ブロックは実際に読めたバイト数に応じて確保し、重みの確保前に要素数を検証する。
    /// 要素数で形式を判別する:
    /// - 要素数 == biases のみ → YO形式（2ブロック）: 続けて weights ブロックを読む
    /// - 要素数 == biases + weights → 旧bullet-shogi形式（1ブロック）
    pub fn read_leb128<R: Read>(reader: &mut R) -> io::Result<Self> {
        Self::read_with_source(
            reader,
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }

    pub(super) fn read_with_source<R: Read>(
        reader: &mut R,
        share_label: Option<&str>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        Self::validate_width()?;
        let weight_size = FT::DIMENSIONS * L1;
        let mut biases = [0i16; L1];
        #[cfg(feature = "prepacked-nnue")]
        let weights: WeightBox<i16> = if let Some(packed) = packed {
            for bias in &mut biases {
                let mut bytes = [0; 2];
                reader.read_exact(&mut bytes)?;
                *bias = i16::from_le_bytes(bytes);
            }
            packed.ft(weight_size)?
        } else {
            read_layer_stacks_ft_i16(reader, &mut biases, weight_size, AlignedBox::try_new_zeroed)?
                .into()
        };
        #[cfg(not(feature = "prepacked-nnue"))]
        let weights: WeightBox<i16> =
            read_layer_stacks_ft_i16(reader, &mut biases, weight_size, AlignedBox::try_new_zeroed)?
                .into();
        Ok(Self {
            biases: Aligned(biases),
            weights: piece_weights::select(weights, share_label),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        })
    }

    /// PSQT 重み/バイアスをファイルから読み込み
    ///
    /// `num_buckets` は net file の `num_buckets` field (legacy `.bin` は
    /// `DEFAULT_NUM_BUCKETS = 9`)。有効範囲外の値には `InvalidData` を返す。
    ///
    /// ## 不変条件: `psqt_biases[num_buckets..MAX]` は常にゼロ
    ///
    /// `psqt_biases` は固定長 `[i32; MAX_LAYER_STACK_PSQT_BUCKETS]` だが、有効範囲は
    /// 先頭 `num_buckets` 要素のみ。本関数は冒頭で `[0; MAX]` で zero 化してから
    /// 先頭 N 要素を file から読む。`[N..MAX]` 領域は不変条件としてゼロを保つ:
    ///
    /// - `read_psqt` は 1 回のみ呼ばれる (`network_layer_stacks::read_with_options`
    ///   が PSQT block ごとに 1 回 dispatch する構造)
    /// - 評価パスの `psqt_add_or_sub` は引数 `n` で `[..n]` のみ操作し
    ///   `[n..MAX]` を触らない
    /// - `refresh_or_cache_with_psqt` の `*psqt_acc = *psqt_biases` は
    ///   `[i32; MAX]` の Copy で `[N..MAX]` のゼロ部分も伝播する
    ///   (副作用なしで PSQT acc の `[N..MAX]` も 0 のままになる)
    ///
    /// 上記により評価時に `[N..MAX]` 要素が undefined / non-zero 値で読まれることが無い。
    #[cfg(feature = "nnue-psqt")]
    pub fn read_psqt<R: Read>(&mut self, reader: &mut R, num_buckets: usize) -> io::Result<()> {
        self.read_psqt_with_source(
            reader,
            num_buckets,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    #[cfg(feature = "nnue-psqt")]
    pub(super) fn read_psqt_with_source<R: Read>(
        &mut self,
        reader: &mut R,
        num_buckets: usize,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<()> {
        super::net_bin_layout::validate_psqt_bucket_count(num_buckets)?;
        if num_buckets == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PSQT requires at least one bucket",
            ));
        }
        let mut buf4 = [0u8; 4];

        // Biases: i32 × num_buckets (固定長配列の先頭 num_buckets 要素にのみ書き、
        // それ以降はゼロのまま残す)。
        self.psqt_biases = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        for bias in self.psqt_biases[..num_buckets].iter_mut() {
            reader.read_exact(&mut buf4)?;
            *bias = i32::from_le_bytes(buf4);
        }

        // Weights: i32 × FT::DIMENSIONS × num_buckets
        // layout: `psqt_weights[feature_idx * num_buckets + bucket]` (feature-major、
        // 各 feature 内で bucket 連番)。学習済みモデルの格納順を保って読み込む。
        let weight_count = FT::DIMENSIONS * num_buckets;
        #[cfg(feature = "prepacked-nnue")]
        if let Some(packed) = packed {
            self.psqt_weights = packed.psqt(weight_count)?;
            self.psqt_num_buckets = num_buckets;
            self.has_psqt = true;
            return Ok(());
        }
        let mut psqt_weights = AlignedBox::new_zeroed(weight_count);
        for w in psqt_weights.iter_mut() {
            reader.read_exact(&mut buf4)?;
            *w = i32::from_le_bytes(buf4);
        }
        self.psqt_weights = psqt_weights.into();

        self.psqt_num_buckets = num_buckets;
        // 注意: 読み込みが途中で失敗した場合、psqt_biases だけが更新された
        // 中途半端な状態になるが、呼び出し元でエラーが伝播し Self は破棄されるため問題ない。
        self.has_psqt = true;
        Ok(())
    }

    /// PSQT が有効かを返す。
    #[cfg(feature = "nnue-psqt")]
    pub fn has_psqt(&self) -> bool {
        self.has_psqt
    }

    /// PSQT バイアスを参照（外部の解析ツール向け、固定長配列の先頭 `psqt_num_buckets` 要素のみ有効）。
    #[cfg(feature = "nnue-psqt")]
    pub fn psqt_biases(&self) -> &[i32; MAX_LAYER_STACK_PSQT_BUCKETS] {
        &self.psqt_biases
    }

    /// PSQT 重みを参照（外部の解析ツール向け）。
    /// レイアウト: `psqt_weights[feature_idx * psqt_num_buckets + bucket]`
    #[cfg(feature = "nnue-psqt")]
    pub fn psqt_weights(&self) -> &[i32] {
        &self.psqt_weights
    }

    /// PSQT bucket 数 (= net file の `num_buckets`)。PSQT が無効なら 0。
    #[cfg(feature = "nnue-psqt")]
    pub fn psqt_num_buckets(&self) -> usize {
        self.psqt_num_buckets
    }

    /// Threat 重みをファイルから読み込み (i8, raw)
    #[cfg(feature = "nnue-threat")]
    pub fn read_threat_weights<R: Read>(&mut self, reader: &mut R) -> io::Result<()> {
        self.read_threat_with_source(
            reader,
            false,
            #[cfg(feature = "king-features")]
            0,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
    }
    #[cfg(feature = "nnue-threat")]
    pub(super) fn read_threat_with_source<R: Read>(
        &mut self,
        reader: &mut R,
        defended: bool,
        #[cfg(feature = "king-features")] extra: usize,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<()> {
        let weight_count = THREAT_DIMENSIONS * (1 + usize::from(defended)) * threat_width(L1);
        #[cfg(feature = "king-features")]
        let weight_count = weight_count + extra * threat_width(L1);
        #[cfg(feature = "prepacked-nnue")]
        let weights = if let Some(packed) = packed {
            packed.threat(weight_count)?
        } else {
            Self::read_threat_rows(reader, weight_count)?
        };
        #[cfg(not(feature = "prepacked-nnue"))]
        let weights = Self::read_threat_rows(reader, weight_count)?;
        self.threat_weights = weights;
        #[cfg(feature = "king-features")]
        {
            self.has_pins = extra != 0;
        }
        self.has_threat = true;
        #[cfg(feature = "threat-refresh")]
        {
            self.threat_defended = defended;
            self.refresh_threat = true;
        }
        Ok(())
    }

    #[cfg(feature = "nnue-threat")]
    fn read_threat_rows<R: Read>(reader: &mut R, weight_count: usize) -> io::Result<WeightBox<i8>> {
        let mut threat_weights: AlignedBox<i8> = AlignedBox::try_new_zeroed(weight_count)?;
        // SAFETY:
        // - `AlignedBox::try_new_zeroed(weight_count)` は `weight_count` 個の `i8`
        //   を保持する領域をゼロ初期化で確保している。
        // - `i8` と `u8` はサイズ (1 バイト) もアラインメントも同一で、任意の
        //   バイトパターンが両者とも valid（Rust reference: "Numeric types").
        //   よって `*mut i8 → *mut u8` のキャストは valid で、同じメモリ領域を
        //   バイト列として参照するスライスを作るのは安全。
        // - 作ったスライスは `read_exact` 呼び出しの内側でしか使わず、
        //   関数リターン前にドロップされる。ローカル変数 `threat_weights` への
        //   排他可変参照はこのスコープだけが持ち、重複参照は発生しない。
        let slice = unsafe {
            std::slice::from_raw_parts_mut(threat_weights.as_mut_ptr() as *mut u8, weight_count)
        };
        reader.read_exact(slice)?;
        Ok(threat_weights.into())
    }

    /// Threat 重みの行を取得（i8[T]）
    #[cfg(feature = "nnue-threat")]
    #[inline]
    pub(super) fn threat_weight_row(&self, index: usize) -> &[i8] {
        let offset = index * threat_width(L1);
        let end = offset + threat_width(L1);
        debug_assert!(end <= self.threat_weights.len(), "threat index out of range: {index}");
        &self.threat_weights[offset..end]
    }

    /// Threat 重み (i8) を i16 アキュムレータに加算（SIMD 最適化）
    ///
    /// i8 重みを i16 に sign-extend してから加算。
    /// AVX-512BW は32要素、AVX2 は16要素ずつ符号拡張して加算する。
    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn add_threat_weights(&self, accumulation: &mut ThreatAccumulation<L1>, index: usize) {
        // AVX2 ループは `T / 16` 回で全要素を処理する前提のため、
        // T が 16 の倍数でない場合は monomorphization 時に弾く。
        const {
            assert!(threat_width(L1).is_multiple_of(16), "Threat width must be a multiple of 16");
        }
        let weights = self.threat_weight_row(index);

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY: 行と accumulator の長さは T。32要素単位の読み書きと
            // prefetch はその範囲内で、非整列ロード・ストアを使う。
            // cfg は AVX-512F/BW を保証する。
            unsafe {
                use std::arch::x86_64::*;
                let a = accumulation.as_mut_ptr();
                let w = weights.as_ptr();
                for offset in [512, 768, 1024, 1280] {
                    if threat_width(L1) > offset {
                        _mm_prefetch(w.add(offset), _MM_HINT_T0);
                    }
                }
                for i in 0..threat_width(L1) / 32 {
                    let offset = i * 32;
                    let x = _mm512_loadu_si512(a.add(offset).cast());
                    let b = _mm256_loadu_si256(w.add(offset).cast());
                    let y = _mm512_cvtepi8_epi16(b);
                    _mm512_storeu_si512(a.add(offset).cast(), _mm512_add_epi16(x, y));
                }
            }
            for i in threat_width(L1) / 32 * 32..threat_width(L1) {
                accumulation[i] = accumulation[i].wrapping_add(i16::from(weights[i]));
            }
        }

        // AVX2: 128bit i8 → 256bit i16 sign-extend + add, T/16 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(all(target_feature = "avx512f", target_feature = "avx512bw"))
        ))]
        {
            // SAFETY:
            // - `acc_ptr`: 呼び出し元が `AccumulatorLayerStacks::get_threat_mut()`
            //   等から取得する `&mut ThreatAccumulation<L1>` (親構造体 `AccumulatorLayerStacks`
            //   が `#[repr(C, align(64))]` で 64 バイトアライン）→
            //   `_mm256_load_si256` / `_mm256_store_si256` の 32 バイトアライン
            //   要件を満たす
            // - `w_ptr`: `AlignedBox<i8>` のポインタ。`_mm_loadu_si128`
            //   （非アラインロード）を使っているためアライメント要件は無い
            // - プリフェッチは hint のみで safety に影響しない
            // - const assert が T は 16 の倍数であることを保証する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let w_ptr = weights.as_ptr();

                // 行内プリフェッチ: 後半の cache lines を先読み
                // T bytes = T/64 cache lines (64B), 先頭は触れた時点で fetch される
                if threat_width(L1) > 512 {
                    _mm_prefetch(w_ptr.add(512), _MM_HINT_T0);
                }
                if threat_width(L1) > 768 {
                    _mm_prefetch(w_ptr.add(768), _MM_HINT_T0);
                }
                if threat_width(L1) > 1024 {
                    _mm_prefetch(w_ptr.add(1024), _MM_HINT_T0);
                }
                if threat_width(L1) > 1280 {
                    _mm_prefetch(w_ptr.add(1280), _MM_HINT_T0);
                }

                for i in 0..(threat_width(L1) / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let w8 = _mm_loadu_si128(w_ptr.add(i * 16) as *const __m128i);
                    let w16 = _mm256_cvtepi8_epi16(w8);
                    let result = _mm256_add_epi16(acc_vec, w16);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
        }

        // スカラーフォールバック（AVX2 非対応環境のみコンパイル）
        #[cfg(not(any(
            all(target_arch = "x86_64", target_feature = "avx2"),
            all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw"
            )
        )))]
        for (a, &w) in accumulation.iter_mut().zip(weights) {
            *a = a.wrapping_add(w as i16);
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn refresh_threat_accumulator(
        &self,
        pos: &Position,
        perspective: Color,
        king_sq: crate::types::Square,
        accumulation: &mut ThreatAccumulation<L1>,
    ) {
        let mut batch = ThreatRefreshBatch::new();
        threat_features::for_each_active_threat_index(pos, perspective, king_sq, |index| {
            batch.push(self, accumulation, index);
        });
        batch.flush(self, accumulation);
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn apply_threat_refresh_batch<const FIRST: bool>(
        &self,
        accumulation: &mut ThreatAccumulation<L1>,
        indices: &[usize],
    ) {
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY: 完全な tile だけを SIMD で処理し、各行と accumulator の範囲内を
            // 非整列 load/store する。cfg が使用する SIMD 命令を保証する。
            unsafe {
                use std::arch::x86_64::*;
                for offset in (0..threat_width(L1) / 256 * 256).step_by(256) {
                    let mut tile = [_mm512_setzero_si512(); 8];
                    if !FIRST {
                        for (k, v) in tile.iter_mut().enumerate() {
                            *v = _mm512_loadu_si512(
                                accumulation.as_ptr().add(offset + k * 32).cast(),
                            );
                        }
                    }
                    for &index in indices {
                        let row = self.threat_weight_row(index);
                        for (k, v) in tile.iter_mut().enumerate() {
                            let w = _mm256_loadu_si256(row.as_ptr().add(offset + k * 32).cast());
                            *v = _mm512_add_epi16(*v, _mm512_cvtepi8_epi16(w));
                        }
                    }
                    for (k, v) in tile.iter().enumerate() {
                        _mm512_storeu_si512(
                            accumulation.as_mut_ptr().add(offset + k * 32).cast(),
                            *v,
                        );
                    }
                }
            }
            self.apply_threat_refresh_tail::<FIRST>(
                accumulation,
                indices,
                threat_width(L1) / 256 * 256,
            );
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(all(target_feature = "avx512f", target_feature = "avx512bw"))
        ))]
        {
            // SAFETY: 完全な tile だけを SIMD で処理し、各行と accumulator の範囲内を
            // 非整列 load/store する。cfg が使用する SIMD 命令を保証する。
            unsafe {
                use std::arch::x86_64::*;
                for offset in (0..threat_width(L1) / 128 * 128).step_by(128) {
                    let mut tile = [_mm256_setzero_si256(); 8];
                    if !FIRST {
                        for (k, v) in tile.iter_mut().enumerate() {
                            *v = _mm256_loadu_si256(
                                accumulation.as_ptr().add(offset + k * 16).cast(),
                            );
                        }
                    }
                    for &index in indices {
                        let row = self.threat_weight_row(index);
                        for (k, v) in tile.iter_mut().enumerate() {
                            let w = _mm_loadu_si128(row.as_ptr().add(offset + k * 16).cast());
                            *v = _mm256_add_epi16(*v, _mm256_cvtepi8_epi16(w));
                        }
                    }
                    for (k, v) in tile.iter().enumerate() {
                        _mm256_storeu_si256(
                            accumulation.as_mut_ptr().add(offset + k * 16).cast(),
                            *v,
                        );
                    }
                }
            }
            self.apply_threat_refresh_tail::<FIRST>(
                accumulation,
                indices,
                threat_width(L1) / 128 * 128,
            );
        }
        #[cfg(not(any(
            all(target_arch = "x86_64", target_feature = "avx2"),
            all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw"
            )
        )))]
        self.apply_threat_refresh_tail::<FIRST>(accumulation, indices, 0);
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn apply_threat_refresh_tail<const FIRST: bool>(
        &self,
        accumulation: &mut ThreatAccumulation<L1>,
        indices: &[usize],
        start: usize,
    ) {
        if start == threat_width(L1) {
            return;
        }
        if FIRST {
            accumulation[start..].fill(0);
        }
        for &index in indices {
            for (a, &w) in
                accumulation[start..].iter_mut().zip(&self.threat_weight_row(index)[start..])
            {
                *a = a.wrapping_add(i16::from(w));
            }
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn refresh_threat_perspectives(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        refresh: [bool; 2],
    ) {
        self.refresh_threat_base(pos, acc, refresh);
        #[cfg(feature = "king-features")]
        if self.has_pins {
            self.update_pin_rows(pos, acc, refresh);
        }
    }

    #[cfg(feature = "nnue-threat")]
    fn refresh_threat_base(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        refresh: [bool; 2],
    ) {
        if refresh == [true; 2] {
            let mut batches = [ThreatRefreshBatch::new(), ThreatRefreshBatch::new()];
            threat_features::for_each_active_threat_index_both(pos, |perspective, index| {
                let p = perspective.index();
                batches[p].push(self, acc.get_threat_mut(p), index);
            });
            for (p, batch) in batches.iter_mut().enumerate() {
                batch.flush(self, acc.get_threat_mut(p));
            }
        } else {
            for perspective in [Color::Black, Color::White] {
                let p = perspective.index();
                if refresh[p] {
                    self.refresh_threat_accumulator(
                        pos,
                        perspective,
                        pos.king_square(perspective),
                        acc.get_threat_mut(p),
                    );
                }
            }
        }
    }

    #[cfg(feature = "king-features")]
    fn update_pin_rows(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        refresh: [bool; 2],
    ) {
        let next = threat_features::PinRows::collect(pos);
        let prev = std::mem::replace(&mut acc.pin_rows, next);
        if !refresh[0] && !refresh[1] && prev == next {
            return;
        }
        for side in [Color::Black, Color::White] {
            let p = side.index();
            let mut add = IndexList::new();
            let mut sub = IndexList::new();
            next.changes(&prev, pos, side, refresh[p], &mut add, &mut sub);
            let dest = acc.get_threat_mut(p);
            self.apply_threat_rows::<false>(dest, &sub);
            self.apply_threat_rows::<true>(dest, &add);
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn apply_threat_rows<const ADD: bool>(
        &self,
        accumulation: &mut ThreatAccumulation<L1>,
        indices: &IndexList<MAX_CHANGED_THREAT_FEATURES>,
    ) {
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        if threat_width(L1).is_multiple_of(256) && !indices.is_empty() {
            // SAFETY: T は tile 幅の倍数で、各行と accumulator の長さは T。
            // 非整列 load/store を使い、cfg は AVX-512F/BW を保証する。
            unsafe {
                use std::arch::x86_64::*;
                for offset in (0..threat_width(L1)).step_by(256) {
                    let mut tile = [_mm512_setzero_si512(); 8];
                    for (k, v) in tile.iter_mut().enumerate() {
                        *v = _mm512_loadu_si512(accumulation.as_ptr().add(offset + k * 32).cast());
                    }
                    for index in indices.iter() {
                        let row = self.threat_weight_row(index);
                        for (k, v) in tile.iter_mut().enumerate() {
                            let w = _mm256_loadu_si256(row.as_ptr().add(offset + k * 32).cast());
                            let w = _mm512_cvtepi8_epi16(w);
                            *v = if ADD {
                                _mm512_add_epi16(*v, w)
                            } else {
                                _mm512_sub_epi16(*v, w)
                            };
                        }
                    }
                    for (k, v) in tile.iter().enumerate() {
                        _mm512_storeu_si512(
                            accumulation.as_mut_ptr().add(offset + k * 32).cast(),
                            *v,
                        );
                    }
                }
            }
            return;
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(all(target_feature = "avx512f", target_feature = "avx512bw"))
        ))]
        if threat_width(L1).is_multiple_of(128) && !indices.is_empty() {
            // SAFETY: accumulator の長さは threat_width(L1) で、`threat_weight_row` も同じ長さの
            // スライスを返す。threat_width(L1) は 128 (tile 幅) の倍数なので、offset + k * 16 + 16
            // は両者の長さを超えない。非整列 load/store を使い、cfg は AVX2 を保証する。
            unsafe {
                use std::arch::x86_64::*;
                for offset in (0..threat_width(L1)).step_by(128) {
                    let mut tile = [_mm256_setzero_si256(); 8];
                    for (k, v) in tile.iter_mut().enumerate() {
                        *v = _mm256_loadu_si256(accumulation.as_ptr().add(offset + k * 16).cast());
                    }
                    for index in indices.iter() {
                        let row = self.threat_weight_row(index);
                        for (k, v) in tile.iter_mut().enumerate() {
                            let w = _mm_loadu_si128(row.as_ptr().add(offset + k * 16).cast());
                            let w = _mm256_cvtepi8_epi16(w);
                            *v = if ADD {
                                _mm256_add_epi16(*v, w)
                            } else {
                                _mm256_sub_epi16(*v, w)
                            };
                        }
                    }
                    for (k, v) in tile.iter().enumerate() {
                        _mm256_storeu_si256(
                            accumulation.as_mut_ptr().add(offset + k * 16).cast(),
                            *v,
                        );
                    }
                }
            }
            return;
        }
        for index in indices.iter() {
            if ADD {
                self.add_threat_weights(accumulation, index);
            } else {
                self.sub_threat_weights(accumulation, index);
            }
        }
    }

    /// `source` から `removed` の行を引き、`added` の行を足した値を `accumulation` に書く。
    ///
    /// 写し・減算・加算を tile ごとに register 上で済ませ、accumulator の往復を 1 回にする。
    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn apply_threat_rows_from_source(
        &self,
        source: &ThreatAccumulation<L1>,
        accumulation: &mut ThreatAccumulation<L1>,
        removed: &IndexList<MAX_CHANGED_THREAT_FEATURES>,
        added: &IndexList<MAX_CHANGED_THREAT_FEATURES>,
    ) {
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            const TILE_REGS: usize = 16;
            const TILE: usize = TILE_REGS * 32;
            if threat_width(L1).is_multiple_of(TILE) {
                // SAFETY: source・accumulation・各行の長さは threat_width(L1) で、TILE の倍数。
                // 非整列 load/store を使い、cfg は AVX-512F/BW を保証する。
                unsafe {
                    use std::arch::x86_64::*;
                    for offset in (0..threat_width(L1)).step_by(TILE) {
                        let mut tile = [_mm512_setzero_si512(); TILE_REGS];
                        for (k, v) in tile.iter_mut().enumerate() {
                            *v = _mm512_loadu_si512(source.as_ptr().add(offset + k * 32).cast());
                        }
                        for index in removed.iter() {
                            let row = self.threat_weight_row(index).as_ptr().add(offset);
                            for (k, v) in tile.iter_mut().enumerate() {
                                let w = _mm256_loadu_si256(row.add(k * 32).cast());
                                *v = _mm512_sub_epi16(*v, _mm512_cvtepi8_epi16(w));
                            }
                        }
                        for index in added.iter() {
                            let row = self.threat_weight_row(index).as_ptr().add(offset);
                            for (k, v) in tile.iter_mut().enumerate() {
                                let w = _mm256_loadu_si256(row.add(k * 32).cast());
                                *v = _mm512_add_epi16(*v, _mm512_cvtepi8_epi16(w));
                            }
                        }
                        for (k, v) in tile.iter().enumerate() {
                            _mm512_storeu_si512(
                                accumulation.as_mut_ptr().add(offset + k * 32).cast(),
                                *v,
                            );
                        }
                    }
                }
                return;
            }
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(all(target_feature = "avx512f", target_feature = "avx512bw"))
        ))]
        {
            // 変更がない場合はコピーだけで済む。差分がある場合は再読込を避ける。
            if removed.is_empty() && added.is_empty() {
                accumulation.copy_from_slice(source);
                return;
            }
            const TILE_REGS: usize = 8;
            const TILE: usize = TILE_REGS * 16;
            if threat_width(L1).is_multiple_of(TILE) {
                // SAFETY: source・accumulation・各行の長さは threat_width(L1) で、TILE の倍数。
                // 非整列 load/store を使い、cfg は AVX2 を保証する。
                unsafe {
                    use std::arch::x86_64::*;
                    for offset in (0..threat_width(L1)).step_by(TILE) {
                        let mut tile = [_mm256_setzero_si256(); TILE_REGS];
                        for (k, v) in tile.iter_mut().enumerate() {
                            *v = _mm256_loadu_si256(source.as_ptr().add(offset + k * 16).cast());
                        }
                        for index in removed.iter() {
                            let row = self.threat_weight_row(index).as_ptr().add(offset);
                            for (k, v) in tile.iter_mut().enumerate() {
                                let w = _mm_loadu_si128(row.add(k * 16).cast());
                                *v = _mm256_sub_epi16(*v, _mm256_cvtepi8_epi16(w));
                            }
                        }
                        for index in added.iter() {
                            let row = self.threat_weight_row(index).as_ptr().add(offset);
                            for (k, v) in tile.iter_mut().enumerate() {
                                let w = _mm_loadu_si128(row.add(k * 16).cast());
                                *v = _mm256_add_epi16(*v, _mm256_cvtepi8_epi16(w));
                            }
                        }
                        for (k, v) in tile.iter().enumerate() {
                            _mm256_storeu_si256(
                                accumulation.as_mut_ptr().add(offset + k * 16).cast(),
                                *v,
                            );
                        }
                    }
                }
                return;
            }
        }
        accumulation.copy_from_slice(source);
        self.apply_threat_rows::<false>(accumulation, removed);
        self.apply_threat_rows::<true>(accumulation, added);
    }

    /// Threat 重み (i8) を i16 アキュムレータから減算（SIMD 最適化）
    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn sub_threat_weights(&self, accumulation: &mut ThreatAccumulation<L1>, index: usize) {
        const {
            assert!(threat_width(L1).is_multiple_of(16), "Threat width must be a multiple of 16");
        }
        let weights = self.threat_weight_row(index);

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY: 行と accumulator の長さは T。32要素単位の読み書きと
            // prefetch はその範囲内で、非整列ロード・ストアを使う。
            // cfg は AVX-512F/BW を保証する。
            unsafe {
                use std::arch::x86_64::*;
                let a = accumulation.as_mut_ptr();
                let w = weights.as_ptr();
                for offset in [512, 768, 1024, 1280] {
                    if threat_width(L1) > offset {
                        _mm_prefetch(w.add(offset), _MM_HINT_T0);
                    }
                }
                for i in 0..threat_width(L1) / 32 {
                    let offset = i * 32;
                    let x = _mm512_loadu_si512(a.add(offset).cast());
                    let b = _mm256_loadu_si256(w.add(offset).cast());
                    let y = _mm512_cvtepi8_epi16(b);
                    _mm512_storeu_si512(a.add(offset).cast(), _mm512_sub_epi16(x, y));
                }
            }
            for i in threat_width(L1) / 32 * 32..threat_width(L1) {
                accumulation[i] = accumulation[i].wrapping_sub(i16::from(weights[i]));
            }
        }

        // AVX2: 128bit i8 → 256bit i16 sign-extend + sub
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(all(target_feature = "avx512f", target_feature = "avx512bw"))
        ))]
        {
            // SAFETY: `add_threat_weights` と同じ契約。
            // - `acc_ptr`: `accumulation: &mut ThreatAccumulation<L1>` の親は
            //   `AccumulatorLayerStacks<T>` (`#[repr(C, align(64))]`) → 32 バイト
            //   アラインが保証され `_mm256_load/store_si256` の要件を満たす
            // - `w_ptr`: `AlignedBox<i8>` だが `_mm_loadu_si128` 非アラインロード
            //   を使うためアライメント要件は無い
            // - const assert が T は 16 の倍数であることを保証する。
            unsafe {
                use std::arch::x86_64::*;

                // 行内プリフェッチ
                let w_ptr = weights.as_ptr();
                if threat_width(L1) > 512 {
                    _mm_prefetch(w_ptr.add(512), _MM_HINT_T0);
                }
                if threat_width(L1) > 768 {
                    _mm_prefetch(w_ptr.add(768), _MM_HINT_T0);
                }
                if threat_width(L1) > 1024 {
                    _mm_prefetch(w_ptr.add(1024), _MM_HINT_T0);
                }
                if threat_width(L1) > 1280 {
                    _mm_prefetch(w_ptr.add(1280), _MM_HINT_T0);
                }
                let acc_ptr = accumulation.as_mut_ptr();
                let w_ptr = weights.as_ptr();
                for i in 0..(threat_width(L1) / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let w8 = _mm_loadu_si128(w_ptr.add(i * 16) as *const __m128i);
                    let w16 = _mm256_cvtepi8_epi16(w8);
                    let result = _mm256_sub_epi16(acc_vec, w16);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
        }

        // スカラーフォールバック（AVX2 非対応環境のみコンパイル）
        #[cfg(not(any(
            all(target_arch = "x86_64", target_feature = "avx2"),
            all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw"
            )
        )))]
        for (a, &w) in accumulation.iter_mut().zip(weights) {
            *a = a.wrapping_sub(w as i16);
        }
    }

    /// PSQT アキュムレータのフル計算
    #[cfg(feature = "nnue-psqt")]
    fn refresh_psqt(
        &self,
        active_indices: &IndexList<MAX_ACTIVE_FEATURES>,
        psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS],
    ) {
        *psqt_acc = self.psqt_biases;
        for index in active_indices.iter() {
            self.add_psqt_weights(psqt_acc, index);
        }
    }

    /// PSQT 重みを加算
    ///
    /// `psqt_acc[bucket] += psqt_weights[index * n + bucket]` を `n` (=
    /// `self.psqt_num_buckets`) bucket 分まとめて実行する。配列の `[n..MAX]` は
    /// 触らない (load 時に 0 のまま)。
    #[cfg(feature = "nnue-psqt")]
    #[inline]
    fn add_psqt_weights(&self, psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], index: usize) {
        let n = self.psqt_num_buckets;
        let offset = index * n;
        debug_assert!(
            offset + n <= self.psqt_weights.len(),
            "psqt_weights index out of bounds: offset={offset}, n={n}, len={}",
            self.psqt_weights.len()
        );
        // SAFETY: debug_assert で境界確認済み。release では呼び出し元 (refresh / diff) が
        // active_indices を経由しており、index は features の有効範囲内。weights ポインタは
        // n i32 連続を指す。
        let weights_ptr = unsafe { self.psqt_weights.as_ptr().add(offset) };
        psqt_add_or_sub::<true>(psqt_acc, weights_ptr, n);
    }

    /// PSQT 重みを減算
    #[cfg(feature = "nnue-psqt")]
    #[inline]
    fn sub_psqt_weights(&self, psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], index: usize) {
        let n = self.psqt_num_buckets;
        let offset = index * n;
        debug_assert!(
            offset + n <= self.psqt_weights.len(),
            "psqt_weights index out of bounds: offset={offset}, n={n}, len={}",
            self.psqt_weights.len()
        );
        // SAFETY: debug_assert で境界確認済み。release では呼び出し元 (refresh / diff) が
        // active_indices を経由しており、index は features の有効範囲内。weights ポインタは
        // n i32 連続を指す。
        let weights_ptr = unsafe { self.psqt_weights.as_ptr().add(offset) };
        psqt_add_or_sub::<false>(psqt_acc, weights_ptr, n);
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    fn refreshes_threat(&self) -> bool {
        #[cfg(feature = "threat-refresh")]
        return self.refresh_threat;
        #[cfg(not(feature = "threat-refresh"))]
        false
    }

    #[cfg(feature = "threat-refresh")]
    pub(super) fn materialize_threat(&self, pos: &Position, acc: &mut AccumulatorLayerStacks<L1>) {
        if !self.refresh_threat {
            return;
        }
        for perspective in 0..2 {
            acc.get_threat_mut(perspective).fill(0);
        }
        threat_features::for_each_cross_threat(pos, self.threat_defended, |indices| {
            for (perspective, index) in indices.into_iter().enumerate() {
                self.add_threat_weights(acc.get_threat_mut(perspective), index);
            }
        });
    }

    /// アキュムレータを局面から作り直す。
    #[inline]
    pub fn refresh_accumulator(&self, pos: &Position, acc: &mut AccumulatorLayerStacks<L1>) {
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .refresh_accumulator(pos, acc));
        #[cfg(feature = "threat-refresh")]
        self.materialize_threat(pos, acc);
    }

    /// 前局面のアキュムレータを差分で更新する。
    #[inline]
    pub fn update_accumulator(
        &self,
        pos: &Position,
        dirty_piece: &DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
    ) {
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .update_accumulator(pos, dirty_piece, acc, prev_acc));
        #[cfg(feature = "threat-refresh")]
        self.materialize_threat(pos, acc);
    }

    /// 前局面から差分更新し、作り直しには Finny キャッシュを使う。
    #[inline]
    pub fn update_accumulator_with_cache(
        &self,
        pos: &Position,
        dirty_piece: &DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .update_accumulator_with_cache(pos, dirty_piece, acc, prev_acc, cache));
        #[cfg(feature = "threat-refresh")]
        self.materialize_threat(pos, acc);
    }

    /// 両視点のアキュムレータを Finny キャッシュで作り直す。
    #[inline]
    pub fn refresh_accumulator_with_cache(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .refresh_accumulator_with_cache(pos, acc, cache));
        #[cfg(feature = "threat-refresh")]
        self.materialize_threat(pos, acc);
    }

    #[cfg(any(
        feature = "layerstack-arch",
        all(test, not(feature = "nnue-effect-bucket"))
    ))]
    #[inline]
    pub(super) fn ensure_accumulator(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        if stack.current().accumulator.computed_accumulation {
            return;
        }
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .ensure_accumulator(pos, stack, cache))
    }

    #[cfg(all(test, feature = "nnue-threat"))]
    fn update_with_threat_ancestor(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .update_with_threat_ancestor(pos, stack, cache))
    }

    /// 複数手分の差分を適用してアキュムレータを更新する。
    #[inline]
    pub fn forward_update_incremental(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        source_idx: usize,
    ) -> bool {
        let updated = with_piece_weights!(self.weights, |rows| PieceTransformer { ft: self, rows }
            .forward_update_incremental(pos, stack, source_idx));
        #[cfg(feature = "threat-refresh")]
        if updated {
            self.materialize_threat(pos, &mut stack.current_mut().accumulator);
        }
        updated
    }
}

// 格納形式の分岐を accumulator 操作の入口に置き、行の処理を型ごとに特殊化する。
struct PieceTransformer<'a, const L1: usize, FT: LsFeatureSpec, W: PieceWeight> {
    ft: &'a FeatureTransformerLayerStacks<L1, FT>,
    rows: &'a [W],
}

impl<const L1: usize, FT: LsFeatureSpec, W: PieceWeight> std::ops::Deref
    for PieceTransformer<'_, L1, FT, W>
{
    type Target = FeatureTransformerLayerStacks<L1, FT>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.ft
    }
}

impl<'a, const L1: usize, FT: LsFeatureSpec, W: PieceWeight> PieceTransformer<'a, L1, FT, W> {
    fn refresh_accumulator(&self, pos: &Position, acc: &mut AccumulatorLayerStacks<L1>) {
        for perspective in [Color::Black, Color::White] {
            let p = perspective as usize;
            let accumulation = acc.get_mut(p);

            // バイアスで初期化
            accumulation.copy_from_slice(&self.biases.0);

            // アクティブな特徴量の重みを加算
            let mut active_indices = IndexList::new();
            append_active_indices::<FT>(pos, perspective, &mut active_indices);
            for index in active_indices.iter() {
                self.add_weights(accumulation, index);
            }

            // PSQT アキュムレータ
            #[cfg(feature = "nnue-psqt")]
            if self.has_psqt {
                self.refresh_psqt(&active_indices, &mut acc.psqt_accumulation[p]);
            }
        }

        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            self.refresh_threat_perspectives(pos, acc, [true; 2]);
        }

        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    fn update_accumulator(
        &self,
        pos: &Position,
        dirty_piece: &DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
    ) {
        if cfg!(feature = "nnue-effect-bucket") {
            self.refresh_accumulator(pos, acc);
            return;
        }

        #[cfg(feature = "nnue-threat")]
        let mut threat_refresh = [false; 2];

        for perspective in [Color::Black, Color::White] {
            let p = perspective as usize;
            let reset = <FT::Set as FeatureSet>::needs_refresh(dirty_piece, perspective);

            if reset {
                // 玉が移動した場合は全計算
                let accumulation = acc.get_mut(p);
                accumulation.copy_from_slice(&self.biases.0);

                let mut active_indices = IndexList::new();
                append_active_indices::<FT>(pos, perspective, &mut active_indices);
                for index in active_indices.iter() {
                    self.add_weights(accumulation, index);
                }

                #[cfg(feature = "nnue-psqt")]
                if self.has_psqt {
                    self.refresh_psqt(&active_indices, &mut acc.psqt_accumulation[p]);
                }
            } else {
                // 差分更新
                let mut removed = IndexList::new();
                let mut added = IndexList::new();
                let prev = prev_acc.get(p);
                let curr = acc.get_mut(p);
                let fast_applied = self.try_apply_dirty_piece_fast_from_source(
                    prev,
                    curr,
                    dirty_piece,
                    perspective,
                    pos.king_square(perspective),
                );
                // PSQT は main accumulator の fast path 成功時も changed indices を使う。
                // PSQT なしでは slow path に落ちた場合だけ生成すればよい。
                if !fast_applied || cfg!(feature = "nnue-psqt") {
                    append_changed_indices::<FT>(
                        dirty_piece,
                        perspective,
                        pos.king_square(perspective),
                        &mut removed,
                        &mut added,
                    );
                }
                if !fast_applied {
                    curr.copy_from_slice(prev);
                    for index in removed.iter() {
                        self.sub_weights(curr, index);
                    }

                    for index in added.iter() {
                        self.add_weights(curr, index);
                    }
                }

                // PSQT 差分更新
                #[cfg(feature = "nnue-psqt")]
                if self.has_psqt {
                    acc.psqt_accumulation[p] = prev_acc.psqt_accumulation[p];
                    for index in removed.iter() {
                        self.sub_psqt_weights(&mut acc.psqt_accumulation[p], index);
                    }
                    for index in added.iter() {
                        self.add_psqt_weights(&mut acc.psqt_accumulation[p], index);
                    }
                }
            }

            // Threat 更新
            //
            // Threat は HalfKaSplit とは独立な index 空間を持ち、king_sq に依存するのは
            // `is_hm_mirror` のみ。玉移動があっても HM mirror 境界を跨がなければ
            // 差分更新で正しく計算できる。HalfKaSplit 用の `reset = king_moved` を流用
            // せず、Threat 専用の `needs_threat_refresh` を使う。
            #[cfg(feature = "nnue-threat")]
            if self.has_threat && !self.refreshes_threat() {
                let king_sq = pos.king_square(perspective);
                let reset_threat =
                    threat_features::needs_threat_refresh(dirty_piece, king_sq, perspective);
                if reset_threat {
                    // HM mirror 境界を跨いだ場合のみ全計算
                    threat_refresh[p] = true;
                } else {
                    // Threat 差分更新
                    let prev_threat = prev_acc.get_threat(p);
                    let curr_threat = acc.get_threat_mut(p);

                    let mut t_removed = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let mut t_added = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let ok = threat_features::append_changed_threat_indices(
                        pos,
                        dirty_piece,
                        perspective,
                        king_sq,
                        &mut t_removed,
                        &mut t_added,
                    );
                    if ok {
                        self.apply_threat_rows_from_source(
                            prev_threat,
                            curr_threat,
                            &t_removed,
                            &t_added,
                        );
                    } else {
                        // overflow → full refresh
                        threat_refresh[p] = true;
                    }
                }
            }
        }

        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            #[cfg(feature = "king-features")]
            {
                acc.pin_rows = prev_acc.pin_rows;
            }
            self.refresh_threat_perspectives(pos, acc, threat_refresh);
        }

        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    fn update_accumulator_with_cache(
        &self,
        pos: &Position,
        dirty_piece: &DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        prev_acc: &AccumulatorLayerStacks<L1>,
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        if cfg!(feature = "nnue-effect-bucket") {
            self.refresh_accumulator(pos, acc);
            return;
        }

        #[cfg(feature = "nnue-threat")]
        let mut threat_refresh = [false; 2];

        for perspective in [Color::Black, Color::White] {
            let p = perspective as usize;
            let reset = <FT::Set as FeatureSet>::needs_refresh(dirty_piece, perspective);

            if reset {
                count_refresh!();
                // 玉が移動した場合はキャッシュ経由で refresh。
                // PSQT も Finny Tables (AccCacheEntry) 経由で差分更新する。
                #[cfg(feature = "nnue-psqt")]
                {
                    // 同一 struct の異なるフィールドへの可変参照を同時に渡す。
                    // accumulation: [..; 2] と psqt_accumulation: [..; 2] は別フィールドなので
                    // 可変借用は競合しない。
                    let main_acc = &mut acc.accumulation[p];
                    let psqt_acc_slot = &mut acc.psqt_accumulation[p];
                    self.refresh_perspective_with_cache(
                        pos,
                        perspective,
                        main_acc,
                        psqt_acc_slot,
                        cache,
                    );
                }
                #[cfg(not(feature = "nnue-psqt"))]
                {
                    self.refresh_perspective_with_cache(pos, perspective, acc.get_mut(p), cache);
                }
            } else {
                count_update!();
                // 差分更新（キャッシュ不使用）
                let mut removed = IndexList::new();
                let mut added = IndexList::new();
                let prev = prev_acc.get(p);
                let curr = acc.get_mut(p);
                let fast_applied = self.try_apply_dirty_piece_fast_from_source(
                    prev,
                    curr,
                    dirty_piece,
                    perspective,
                    pos.king_square(perspective),
                );
                // PSQT は main accumulator の fast path 成功時も changed indices を使う。
                // PSQT なしでは slow path に落ちた場合だけ生成すればよい。
                if !fast_applied || cfg!(feature = "nnue-psqt") {
                    append_changed_indices::<FT>(
                        dirty_piece,
                        perspective,
                        pos.king_square(perspective),
                        &mut removed,
                        &mut added,
                    );
                }
                if !fast_applied {
                    curr.copy_from_slice(prev);
                    for index in removed.iter() {
                        self.sub_weights(curr, index);
                    }

                    for index in added.iter() {
                        self.add_weights(curr, index);
                    }
                }

                // PSQT 差分更新
                #[cfg(feature = "nnue-psqt")]
                if self.has_psqt {
                    acc.psqt_accumulation[p] = prev_acc.psqt_accumulation[p];
                    for index in removed.iter() {
                        self.sub_psqt_weights(&mut acc.psqt_accumulation[p], index);
                    }
                    for index in added.iter() {
                        self.add_psqt_weights(&mut acc.psqt_accumulation[p], index);
                    }
                }
            }

            // Threat 更新（キャッシュ版も非キャッシュ版と同じロジック）
            //
            // HalfKaSplit 用の `reset = king_moved` ではなく、Threat 専用の
            // `needs_threat_refresh` (is_hm_mirror 境界跨ぎのみ true) を使う。
            // 詳細: `threat_features::needs_threat_refresh` doc 参照。
            #[cfg(feature = "nnue-threat")]
            if self.has_threat && !self.refreshes_threat() {
                let king_sq = pos.king_square(perspective);
                let reset_threat =
                    threat_features::needs_threat_refresh(dirty_piece, king_sq, perspective);
                if reset_threat {
                    threat_refresh[p] = true;
                } else {
                    let prev_threat = prev_acc.get_threat(p);
                    let curr_threat = acc.get_threat_mut(p);

                    let mut t_removed = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let mut t_added = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let ok = threat_features::append_changed_threat_indices(
                        pos,
                        dirty_piece,
                        perspective,
                        king_sq,
                        &mut t_removed,
                        &mut t_added,
                    );
                    if ok {
                        self.apply_threat_rows_from_source(
                            prev_threat,
                            curr_threat,
                            &t_removed,
                            &t_added,
                        );
                    } else {
                        threat_refresh[p] = true;
                    }
                }
            }
        }

        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            #[cfg(feature = "king-features")]
            {
                acc.pin_rows = prev_acc.pin_rows;
            }
            self.refresh_threat_perspectives(pos, acc, threat_refresh);
        }

        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    fn refresh_accumulator_with_cache(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        if cfg!(feature = "nnue-effect-bucket") {
            self.refresh_accumulator(pos, acc);
            return;
        }

        for perspective in [Color::Black, Color::White] {
            count_refresh!();
            let p = perspective as usize;
            // PSQT も Finny Tables (AccCacheEntry) 経由で差分更新する。
            #[cfg(feature = "nnue-psqt")]
            {
                let main_acc = &mut acc.accumulation[p];
                let psqt_acc_slot = &mut acc.psqt_accumulation[p];
                self.refresh_perspective_with_cache(
                    pos,
                    perspective,
                    main_acc,
                    psqt_acc_slot,
                    cache,
                );
            }
            #[cfg(not(feature = "nnue-psqt"))]
            {
                self.refresh_perspective_with_cache(pos, perspective, acc.get_mut(p), cache);
            }
        }

        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            self.refresh_threat_perspectives(pos, acc, [true; 2]);
        }

        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    /// 単一視点のキャッシュ経由 refresh (piece_list 差分方式)
    ///
    /// 現在の `PieceList` を直接 cache に渡し、cache 内で slot-wise 差分
    /// を取って add/sub を適用する。`append_active_indices` + `sort_unstable`
    /// のオーバーヘッドを回避する。
    ///
    /// `nnue-psqt` 有効かつ `has_psqt == true` の場合は PSQT acc も
    /// 同時に cache 経由で差分更新する（Finny Tables に PSQT を載せる経路）。
    /// `has_psqt == false` のときは `psqt_acc` 引数は渡されるが参照されず、
    /// 既存の `cache.refresh_or_cache()` パスにフォールスルーする。
    ///
    /// **シグネチャ注記**: `nnue-psqt` feature 有効時のみ `psqt_acc` 引数が
    /// 追加される（`#[cfg(feature = "nnue-psqt")]` 付き）。Rust の有効な
    /// cfg-gated parameter パターンだが、呼び出し側も同様の cfg ブロックで
    /// 括る必要がある。
    #[allow(clippy::too_many_arguments)]
    fn refresh_perspective_with_cache(
        &self,
        pos: &Position,
        perspective: Color,
        accumulation: &mut [i16; L1],
        #[cfg(feature = "nnue-psqt")] psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS],
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        if cfg!(feature = "nnue-effect-bucket") {
            accumulation.copy_from_slice(&self.biases.0);
            let mut active_indices = IndexList::new();
            append_active_indices::<FT>(pos, perspective, &mut active_indices);
            for index in active_indices.iter() {
                self.add_weights(accumulation, index);
            }
            #[cfg(feature = "nnue-psqt")]
            if self.has_psqt {
                self.refresh_psqt(&active_indices, psqt_acc);
            }
            return;
        }

        let king_sq = pos.king_square(perspective);

        let raw_piece_list = if perspective == Color::Black {
            pos.piece_list().piece_list_fb()
        } else {
            pos.piece_list().piece_list_fw()
        };

        // HalfKp は玉 BonaPiece を特徴量に含めないため、`refresh_or_cache` の
        // `if bp != ZERO` で skip されるよう玉スロット (KING / KING+1) を ZERO に
        // マスクして cache に渡す。`INCLUDE_KING_IN_PIECE_LIST = const` なので
        // HalfKa* 系では本分岐ごと DCE される。
        let piece_list_owned;
        let piece_list: &[BonaPiece; PieceNumber::NB] = if FT::INCLUDE_KING_IN_PIECE_LIST {
            raw_piece_list
        } else {
            piece_list_owned = {
                let mut pl = *raw_piece_list;
                pl[PieceNumber::KING as usize] = BonaPiece::ZERO;
                pl[(PieceNumber::KING + 1) as usize] = BonaPiece::ZERO;
                pl
            };
            &piece_list_owned
        };

        let idx_fn = FT::feature_indexer(perspective, king_sq);

        #[cfg(feature = "nnue-psqt")]
        if self.has_psqt {
            cache.refresh_or_cache_with_psqt(
                (king_sq, perspective),
                piece_list,
                &self.biases.0,
                &self.psqt_biases,
                accumulation,
                psqt_acc,
                self.rows,
                idx_fn,
                |pacc, idx| self.add_psqt_weights(pacc, idx),
                |pacc, idx| self.sub_psqt_weights(pacc, idx),
            );
            return;
        }

        cache.refresh_or_cache(
            (king_sq, perspective),
            piece_list,
            &self.biases.0,
            accumulation,
            self.rows,
            idx_fn,
        );
    }

    #[cfg(any(
        feature = "layerstack-arch",
        all(test, not(feature = "nnue-effect-bucket"))
    ))]
    fn ensure_accumulator(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            self.update_with_threat_ancestor(pos, stack, cache);
            return;
        }

        if let Some(previous) = stack.current().previous
            && stack.entry_at(previous).accumulator.computed_accumulation
        {
            let dirty = stack.current().dirty_piece;
            let (prev, curr) = stack.get_prev_and_current_accumulators(previous);
            if let Some(cache) = cache {
                self.update_accumulator_with_cache(pos, &dirty, curr, prev, cache);
            } else {
                self.update_accumulator(pos, &dirty, curr, prev);
            }
            return;
        }

        // 広い FT では複数手の差分より Finny refresh の方が安い。
        let max_depth = if cfg!(feature = "nnue-effect-bucket") {
            0
        } else if L1 >= 1536 {
            1
        } else {
            4
        };
        if let Some((source, _)) = stack.find_usable_accumulator(max_depth)
            && self.forward_update_incremental(pos, stack, source)
        {
            return;
        }

        let current = &mut stack.current_mut().accumulator;
        if let Some(cache) = cache {
            self.refresh_accumulator_with_cache(pos, current, cache);
        } else {
            self.refresh_accumulator(pos, current);
        }
    }

    #[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
    fn update_with_threat_ancestor(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        mut cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        let dirty = stack.current().dirty_piece;
        let parent = stack.current().previous.filter(|&i| {
            i < stack.current_index() && stack.entry_at(i).accumulator.computed_accumulation
        });
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let reset = <FT::Set as FeatureSet>::needs_refresh(&dirty, perspective);
            if let Some(parent) = parent.filter(|_| !reset && !cfg!(feature = "nnue-effect-bucket"))
            {
                count_update!();
                let (prev, current) = stack.get_prev_and_current_accumulators(parent);
                if !self.try_apply_dirty_piece_fast_from_source(
                    prev.get(p),
                    current.get_mut(p),
                    &dirty,
                    perspective,
                    pos.king_square(perspective),
                ) {
                    let mut removed = IndexList::new();
                    let mut added = IndexList::new();
                    append_changed_indices::<FT>(
                        &dirty,
                        perspective,
                        pos.king_square(perspective),
                        &mut removed,
                        &mut added,
                    );
                    current.get_mut(p).copy_from_slice(prev.get(p));
                    for index in removed.iter() {
                        self.sub_weights(current.get_mut(p), index);
                    }
                    for index in added.iter() {
                        self.add_weights(current.get_mut(p), index);
                    }
                }
                #[cfg(feature = "nnue-psqt")]
                if self.has_psqt {
                    let mut removed = IndexList::new();
                    let mut added = IndexList::new();
                    append_changed_indices::<FT>(
                        &dirty,
                        perspective,
                        pos.king_square(perspective),
                        &mut removed,
                        &mut added,
                    );
                    current.psqt_accumulation[p] = prev.psqt_accumulation[p];
                    for index in removed.iter() {
                        self.sub_psqt_weights(&mut current.psqt_accumulation[p], index);
                    }
                    for index in added.iter() {
                        self.add_psqt_weights(&mut current.psqt_accumulation[p], index);
                    }
                }
            } else {
                count_refresh!();
                let acc = &mut stack.current_mut().accumulator;
                if let Some(cache) = cache.as_deref_mut() {
                    self.refresh_perspective_with_cache(
                        pos,
                        perspective,
                        &mut acc.accumulation[p],
                        #[cfg(feature = "nnue-psqt")]
                        &mut acc.psqt_accumulation[p],
                        cache,
                    );
                } else {
                    acc.get_mut(p).copy_from_slice(&self.biases.0);
                    let mut active = IndexList::new();
                    append_active_indices::<FT>(pos, perspective, &mut active);
                    for index in active.iter() {
                        self.add_weights(acc.get_mut(p), index);
                    }
                    #[cfg(feature = "nnue-psqt")]
                    if self.has_psqt {
                        self.refresh_psqt(&active, &mut acc.psqt_accumulation[p]);
                    }
                }
            }
        }

        // 長い鎖の復元費用を制限し、駒側の Finny 選択とは切り離す。
        // 計算済みの祖先が無いことが多いので、先に鎖だけを辿り、見つかったときだけ盤面を復元する。
        let mut index = stack.current_index();
        let mut source = None;
        let mut steps = 0;
        for step in 1..=4 {
            let Some(previous) =
                stack.entry_at(index).previous.filter(|&previous| previous < index)
            else {
                break;
            };
            index = previous;
            if stack.entry_at(index).accumulator.computed_accumulation {
                source = Some(index);
                steps = step;
                break;
            }
        }
        let mut ancestor = threat_features::ThreatAncestor::new(pos);
        let mut index = stack.current_index();
        for _ in 0..steps {
            let entry = stack.entry_at(index);
            ancestor.undo(&entry.dirty_piece);
            index = entry.previous.expect("chain was walked above");
        }
        let mut removed = std::array::from_fn(|_| IndexList::<MAX_CHANGED_THREAT_FEATURES>::new());
        let mut added = std::array::from_fn(|_| IndexList::<MAX_CHANGED_THREAT_FEATURES>::new());
        let diff_ok = source.is_some()
            && threat_features::append_threat_endpoint_diff(&ancestor, &mut removed, &mut added);
        let refresh = [Color::Black, Color::White].map(|p| !diff_ok || !ancestor.same_mirror(p));
        #[cfg(feature = "king-features")]
        let fused = self.has_pins
            && refresh == [false; 2]
            && removed
                .iter()
                .chain(&added)
                .all(|rows| rows.len() <= MAX_CHANGED_THREAT_FEATURES - 16);
        #[cfg(feature = "king-features")]
        if fused {
            let (prev, current) = stack.get_prev_and_current_accumulators(source.unwrap());
            let old = &prev.pin_rows;
            let next = threat_features::PinRows::collect(pos);
            if next != *old {
                for side in [Color::Black, Color::White] {
                    let p = side.index();
                    next.changes(old, pos, side, false, &mut added[p], &mut removed[p]);
                }
            }
            current.pin_rows = next;
        }
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            if !refresh[p] {
                let (prev, current) = stack.get_prev_and_current_accumulators(source.unwrap());
                #[cfg(feature = "king-features")]
                if !fused {
                    current.pin_rows = prev.pin_rows;
                }
                let threat = current.get_threat_mut(p);
                self.apply_threat_rows_from_source(
                    prev.get_threat(p),
                    threat,
                    &removed[p],
                    &added[p],
                );
            }
        }
        let acc = &mut stack.current_mut().accumulator;
        self.refresh_threat_base(pos, acc, refresh);
        #[cfg(feature = "king-features")]
        if self.has_pins && !fused {
            self.update_pin_rows(pos, acc, refresh);
        }
        let acc = &mut stack.current_mut().accumulator;
        acc.computed_accumulation = true;
        acc.computed_score = false;
        if parent.is_none() {
            self.backfill_parent(pos, stack);
        }
    }

    /// 計算済みの親を持たない局面を計算した後、逆向きの差分で親の accumulator を書く。
    ///
    /// 親が評価されない局面 (王手、置換表から静的評価を得た局面) の子は、どれも計算済みの親を
    /// 持たず、1 つずつ作り直しになる。親に書いておくと、後に評価される兄弟が 1 手の差分で済む。
    /// Threat の無い net では Finny の作り直しと差が出ないので、Threat の経路だけで使う。
    #[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
    fn backfill_parent(&self, pos: &Position, stack: &mut AccumulatorStackLayerStacks<L1>) {
        let current = stack.current_index();
        let Some(parent) = stack.entry_at(current).previous.filter(|&parent| parent < current)
        else {
            return;
        };
        // 評価される子が 1 つだけの親では書いても使われないので、2 つ目の子から書く。
        if !stack.entry_at(parent).accumulator.child_refreshed {
            stack.entry_at_mut(parent).accumulator.child_refreshed = true;
            return;
        }
        let dirty = stack.entry_at(current).dirty_piece;
        if cfg!(feature = "nnue-effect-bucket")
            || <FT::Set as FeatureSet>::needs_refresh(&dirty, Color::Black)
            || <FT::Set as FeatureSet>::needs_refresh(&dirty, Color::White)
        {
            return;
        }
        let mut threat_removed =
            std::array::from_fn(|_| IndexList::<MAX_CHANGED_THREAT_FEATURES>::new());
        let mut threat_added =
            std::array::from_fn(|_| IndexList::<MAX_CHANGED_THREAT_FEATURES>::new());
        let mut ancestor = threat_features::ThreatAncestor::new(pos);
        ancestor.undo(&dirty);
        if !(ancestor.same_mirror(Color::Black) && ancestor.same_mirror(Color::White))
            || !threat_features::append_threat_endpoint_diff(
                &ancestor,
                &mut threat_removed,
                &mut threat_added,
            )
        {
            return;
        }
        #[cfg(feature = "king-features")]
        let parent_pins = self.has_pins.then(|| threat_features::PinRows::parent(&ancestor));
        let (target, source) = stack.get_prev_mut_and_current_accumulators(parent);
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let mut removed = IndexList::new();
            let mut added = IndexList::new();
            append_changed_indices::<FT>(
                &dirty,
                perspective,
                pos.king_square(perspective),
                &mut removed,
                &mut added,
            );
            target.get_mut(p).copy_from_slice(source.get(p));
            for index in added.iter() {
                self.sub_weights(target.get_mut(p), index);
            }
            for index in removed.iter() {
                self.add_weights(target.get_mut(p), index);
            }
            #[cfg(feature = "nnue-psqt")]
            if self.has_psqt {
                target.psqt_accumulation[p] = source.psqt_accumulation[p];
                for index in added.iter() {
                    self.sub_psqt_weights(&mut target.psqt_accumulation[p], index);
                }
                for index in removed.iter() {
                    self.add_psqt_weights(&mut target.psqt_accumulation[p], index);
                }
            }
            let threat = target.get_threat_mut(p);
            self.apply_threat_rows_from_source(
                source.get_threat(p),
                threat,
                &threat_added[p],
                &threat_removed[p],
            );
            #[cfg(feature = "king-features")]
            if let Some(pins) = parent_pins {
                let mut add = IndexList::new();
                let mut sub = IndexList::new();
                pins.changes(&source.pin_rows, pos, perspective, false, &mut add, &mut sub);
                self.apply_threat_rows::<false>(threat, &sub);
                self.apply_threat_rows::<true>(threat, &add);
            }
        }
        #[cfg(feature = "king-features")]
        if let Some(pins) = parent_pins {
            target.pin_rows = pins;
        }
        target.computed_accumulation = true;
        target.computed_score = false;
    }

    fn forward_update_incremental(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        source_idx: usize,
    ) -> bool {
        if cfg!(feature = "nnue-effect-bucket") {
            return false;
        }

        let Some(path) = stack.collect_path(source_idx) else {
            // パスが途切れた場合、または MAX_PATH_LENGTH を超えた場合
            return false;
        };

        // source_acc から main + psqt + threat をコピー。
        let source_acc = stack.entry_at(source_idx).accumulator.clone();
        {
            let current_acc = &mut stack.current_mut().accumulator;
            for perspective in [Color::Black, Color::White] {
                let p = perspective as usize;
                current_acc.get_mut(p).copy_from_slice(source_acc.get(p));
                #[cfg(feature = "nnue-psqt")]
                {
                    current_acc.psqt_accumulation[p] = source_acc.psqt_accumulation[p];
                }
                #[cfg(feature = "nnue-threat")]
                if self.has_threat && !self.refreshes_threat() {
                    #[cfg(feature = "king-features")]
                    {
                        current_acc.pin_rows = source_acc.pin_rows;
                    }
                    current_acc.get_threat_mut(p).copy_from_slice(source_acc.get_threat(p));
                }
            }
        }

        for entry_idx in path.iter() {
            let dirty_piece = stack.entry_at(entry_idx).dirty_piece;

            for perspective in [Color::Black, Color::White] {
                debug_assert!(
                    !dirty_piece.king_moved[perspective.index()],
                    "King moved between source and current"
                );

                let king_sq = pos.king_square(perspective);
                let mut removed = IndexList::new();
                let mut added = IndexList::new();
                append_changed_indices::<FT>(
                    &dirty_piece,
                    perspective,
                    king_sq,
                    &mut removed,
                    &mut added,
                );

                let p = perspective as usize;
                let accumulation = stack.current_mut().accumulator.get_mut(p);
                if !self.try_apply_dirty_piece_fast(
                    accumulation,
                    &dirty_piece,
                    perspective,
                    king_sq,
                ) {
                    for index in removed.iter() {
                        self.sub_weights(accumulation, index);
                    }
                    for index in added.iter() {
                        self.add_weights(accumulation, index);
                    }
                }

                // PSQT 差分更新
                // try_apply_dirty_piece_fast は main path 専用なので、
                // PSQT は removed/added を必ず明示的に適用する。
                #[cfg(feature = "nnue-psqt")]
                if self.has_psqt {
                    let psqt_acc = &mut stack.current_mut().accumulator.psqt_accumulation[p];
                    for index in removed.iter() {
                        self.sub_psqt_weights(psqt_acc, index);
                    }
                    for index in added.iter() {
                        self.add_psqt_weights(psqt_acc, index);
                    }
                }
            }
        }

        // Threat: パス長 1 なら pos が正しい after-state なので差分更新可能。
        // パス長 2+ では中間局面を再構成できないため full refresh。
        #[cfg(feature = "nnue-threat")]
        if self.has_threat && !self.refreshes_threat() {
            if path.len() == 1 {
                // 1 ply: pos が正しい after-state なので差分更新可能
                let entry_idx = path.iter().next().unwrap();
                let dirty_piece = stack.entry_at(entry_idx).dirty_piece;
                let mut threat_refresh = [false; 2];
                for perspective in [Color::Black, Color::White] {
                    let p = perspective as usize;
                    let king_sq = pos.king_square(perspective);
                    let mut t_removed = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let mut t_added = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                    let ok = threat_features::append_changed_threat_indices(
                        pos,
                        &dirty_piece,
                        perspective,
                        king_sq,
                        &mut t_removed,
                        &mut t_added,
                    );
                    let threat_acc = stack.current_mut().accumulator.get_threat_mut(p);
                    if ok {
                        self.apply_threat_rows::<false>(threat_acc, &t_removed);
                        self.apply_threat_rows::<true>(threat_acc, &t_added);
                    } else {
                        // overflow → full refresh
                        threat_refresh[p] = true;
                    }
                }
                self.refresh_threat_perspectives(
                    pos,
                    &mut stack.current_mut().accumulator,
                    threat_refresh,
                );
            } else {
                count_threat_multiply!();
                count_threat_multiply!();
                self.refresh_threat_perspectives(
                    pos,
                    &mut stack.current_mut().accumulator,
                    [true; 2],
                );
            }
        }

        stack.current_mut().accumulator.computed_accumulation = true;
        stack.current_mut().accumulator.computed_score = false;
        true
    }

    /// 重みを累積値に加算（SIMD最適化版）
    ///
    /// x86 の i16 経路は整列ロード・ストアを使う。i8 経路は非整列ロードで重みを符号拡張する。
    #[inline]
    fn add_weights(&self, accumulation: &mut [i16; L1], index: usize) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(weights, None, accumulation, [], [index]);
            return;
        }
        let weights = self.weight_row(index);

        // AVX-512 BW: 512bit = 32 x i16, L1/32 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY:
            // - weights: 先頭は 64 バイトアラインで、行幅は L1 * 2 バイト（64 の倍数）
            // - accumulation: Aligned<[i16; L1]> で 64 バイトアライン
            // - L1 要素 = 32 要素 × L1/32 回のループで完全にカバー
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 32) {
                    let acc_vec = _mm512_load_si512(acc_ptr.add(i * 32) as *const __m512i);
                    let weight_vec = _mm512_load_si512(weight_ptr.add(i * 32) as *const __m512i);
                    let result = _mm512_add_epi16(acc_vec, weight_vec);
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        // AVX2: 256bit = 16 x i16, L1/16 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            // SAFETY:
            // - weights: 先頭は 64 バイトアラインで、行幅は L1 * 2 バイト（32 の倍数）
            // - accumulation: Aligned<[i16; L1]> で 64 バイトアライン
            // - L1 要素 = 16 要素 × L1/16 回のループで完全にカバー
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let weight_vec = _mm256_load_si256(weight_ptr.add(i * 16) as *const __m256i);
                    let result = _mm256_add_epi16(acc_vec, weight_vec);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        // SSE2: 128bit = 8 x i16, L1/8 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            // SAFETY: 同上（16バイトアライン）
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = _mm_load_si128(acc_ptr.add(i * 8) as *const __m128i);
                    let weight_vec = _mm_load_si128(weight_ptr.add(i * 8) as *const __m128i);
                    let result = _mm_add_epi16(acc_vec, weight_vec);
                    _mm_store_si128(acc_ptr.add(i * 8) as *mut __m128i, result);
                }
            }
            return;
        }

        // WASM SIMD128: 128bit = 8 x i16, L1/8 iterations
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // SAFETY: WASM SIMD128 はアライメント不要
            unsafe {
                use std::arch::wasm32::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = v128_load(acc_ptr.add(i * 8) as *const v128);
                    let weight_vec = v128_load(weight_ptr.add(i * 8) as *const v128);
                    let result = i16x8_add(acc_vec, weight_vec);
                    v128_store(acc_ptr.add(i * 8) as *mut v128, result);
                }
            }
            return;
        }

        // スカラーフォールバック（非飽和演算）
        #[allow(unreachable_code)]
        for (acc, &weight) in accumulation.iter_mut().zip(weights) {
            *acc = acc.wrapping_add(weight);
        }
    }

    #[inline]
    fn weight_row(&self, index: usize) -> &'a [i16] {
        let weights = W::unpacked(self.rows);
        let Some(offset) = index.checked_mul(L1) else {
            feature_index_oob(index, weights.len() / L1);
        };
        let Some(end) = offset.checked_add(L1) else {
            feature_index_oob(index, weights.len() / L1);
        };
        if end > weights.len() {
            feature_index_oob(index, weights.len() / L1);
        }
        &weights[offset..end]
    }

    #[inline]
    fn try_apply_dirty_piece_fast(
        &self,
        accumulation: &mut [i16; L1],
        dirty_piece: &DirtyPiece,
        perspective: Color,
        king_sq: crate::types::Square,
    ) -> bool {
        self.try_apply_dirty_piece_fast_impl::<false>(
            perspective,
            king_sq,
            None,
            accumulation,
            dirty_piece,
        )
    }

    /// `source` のコピーと通常差分更新を1回の走査で行う。
    #[inline]
    fn try_apply_dirty_piece_fast_from_source(
        &self,
        source: &[i16; L1],
        accumulation: &mut [i16; L1],
        dirty_piece: &DirtyPiece,
        perspective: Color,
        king_sq: crate::types::Square,
    ) -> bool {
        self.try_apply_dirty_piece_fast_impl::<true>(
            perspective,
            king_sq,
            Some(source),
            accumulation,
            dirty_piece,
        )
    }

    // 1 byte 型の引数を先頭に置き、register 渡し (Windows x64 は self を含む先頭 4 引数) にする。
    // stack 渡しにすると、呼び出し側の 1 byte store を呼ばれた側が 4 byte で読み、store-to-load forwarding が効かない。
    #[inline]
    fn try_apply_dirty_piece_fast_impl<const FROM_SOURCE: bool>(
        &self,
        perspective: Color,
        king_sq: crate::types::Square,
        source: Option<&[i16; L1]>,
        accumulation: &mut [i16; L1],
        dirty_piece: &DirtyPiece,
    ) -> bool {
        if cfg!(feature = "nnue-effect-bucket") {
            return false;
        }

        let indexer = FT::feature_indexer(perspective, king_sq);
        let changed = &dirty_piece.changed_piece;
        let old_new = |idx: usize| {
            let entry = &changed[idx];
            let old_bp = if perspective == Color::Black {
                entry.old_piece.fb
            } else {
                entry.old_piece.fw
            };
            let new_bp = if perspective == Color::Black {
                entry.new_piece.fb
            } else {
                entry.new_piece.fw
            };
            (old_bp, new_bp)
        };

        // HalfKp で相手玉移動は `needs_refresh` で拾えず fast path に流れる。
        // 玉 BonaPiece (`>= FE_END`) を `FT::feature_index` に渡すと OOR になるため
        // slow path (`append_changed_indices` が玉 BP を除外) にフォールバックする。
        if !FT::INCLUDE_KING_IN_PIECE_LIST {
            use super::bona_piece::FE_END;
            let dn = dirty_piece.dirty_num as usize;
            for entry in changed.iter().take(dn) {
                let (old_bp, new_bp) = if perspective == Color::Black {
                    (entry.old_piece.fb, entry.new_piece.fb)
                } else {
                    (entry.old_piece.fw, entry.new_piece.fw)
                };
                if (old_bp.value() as usize) >= FE_END || (new_bp.value() as usize) >= FE_END {
                    return false;
                }
            }
        }

        // dirty_num==1: 駒の移動（非捕獲）。打ち駒は old_bp==ZERO のためフォールバック。
        // dirty_num==2: 駒を取る指し手のみ。全 BonaPiece は非 ZERO のはずだが、
        //               ZERO チェックでフォールバックを保証する。
        // dirty_num==0: パス手（盤面変化なし）。_ => false でフォールバック。
        match dirty_piece.dirty_num as usize {
            1 => {
                let (old_bp, new_bp) = old_new(0);
                if old_bp != BonaPiece::ZERO && new_bp != BonaPiece::ZERO {
                    let sub_index = indexer(old_bp);
                    let add_index = indexer(new_bp);
                    if FROM_SOURCE {
                        self.apply_sub_add_fused_from_source(
                            source.expect("source is present when FROM_SOURCE is true"),
                            accumulation,
                            sub_index,
                            add_index,
                        );
                    } else {
                        self.apply_sub_add_fused(accumulation, sub_index, add_index);
                    }
                    true
                } else {
                    false
                }
            }
            2 => {
                let (old_bp0, new_bp0) = old_new(0);
                let (old_bp1, new_bp1) = old_new(1);
                if old_bp0 != BonaPiece::ZERO
                    && new_bp0 != BonaPiece::ZERO
                    && old_bp1 != BonaPiece::ZERO
                    && new_bp1 != BonaPiece::ZERO
                {
                    let sub_index0 = indexer(old_bp0);
                    let add_index0 = indexer(new_bp0);
                    let sub_index1 = indexer(old_bp1);
                    let add_index1 = indexer(new_bp1);
                    if FROM_SOURCE {
                        self.apply_double_sub_add_fused_from_source(
                            source.expect("source is present when FROM_SOURCE is true"),
                            accumulation,
                            sub_index0,
                            add_index0,
                            sub_index1,
                            add_index1,
                        );
                    } else {
                        self.apply_double_sub_add_fused(
                            accumulation,
                            sub_index0,
                            add_index0,
                            sub_index1,
                            add_index1,
                        );
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    #[inline]
    fn apply_sub_add_fused_from_source(
        &self,
        source: &[i16; L1],
        accumulation: &mut [i16; L1],
        sub_index: usize,
        add_index: usize,
    ) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(
                weights,
                Some(source),
                accumulation,
                [sub_index],
                [add_index],
            );
            return;
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            const { assert!(L1.is_multiple_of(32)) };
            let sub_weights = self.weight_row(sub_index);
            let add_weights = self.weight_row(add_index);

            // SAFETY:
            // - source / accumulation は別の AccumulatorLayerStacks の先頭フィールド
            //   accumulation の各視点（テストでは Aligned）由来。repr(C, align(64)) と
            //   L1 が 32 の倍数であることから、両視点とも 64 バイトアライン。
            // - WeightBox の AlignedBox は 64 バイト境界に確保される。共有重みも
            //   Linux はページ先頭 + 64 バイト、Windows は 64 バイト整列を検証する。
            //   行幅 L1 * 2 も 64 の倍数で、weight_row が L1 要素の範囲を検証する。
            // - 32 要素ずつ L1/32 回で範囲内を走査し、読み取り元と書き込み先は重ならない。
            unsafe {
                use std::arch::x86_64::*;
                let source_ptr = source.as_ptr();
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 32) {
                    let source_vec = _mm512_load_si512(source_ptr.add(i * 32) as *const __m512i);
                    let sub_vec = _mm512_load_si512(sub_ptr.add(i * 32) as *const __m512i);
                    let add_vec = _mm512_load_si512(add_ptr.add(i * 32) as *const __m512i);
                    let result = _mm512_add_epi16(_mm512_sub_epi16(source_vec, sub_vec), add_vec);
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            let sub_weights = self.weight_row(sub_index);
            let add_weights = self.weight_row(add_index);

            // SAFETY:
            // - source / accumulation は別の AccumulatorLayerStacks 内
            //   Aligned<[i16; L1]> で、ともに32バイトアライン。
            // - weight rowも64バイトアラインかつ各行長L1は16の倍数。
            // - L1要素を16要素ずつ完全に走査し、sourceとweightを読んでから
            //   対応するaccumulation chunkへstoreする。
            unsafe {
                use std::arch::x86_64::*;
                let source_ptr = source.as_ptr();
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 16) {
                    let source_vec = _mm256_load_si256(source_ptr.add(i * 16) as *const __m256i);
                    let sub_vec = _mm256_load_si256(sub_ptr.add(i * 16) as *const __m256i);
                    let add_vec = _mm256_load_si256(add_ptr.add(i * 16) as *const __m256i);
                    let result = _mm256_add_epi16(_mm256_sub_epi16(source_vec, sub_vec), add_vec);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        #[allow(unreachable_code)]
        {
            accumulation.copy_from_slice(source);
            self.apply_sub_add_fused(accumulation, sub_index, add_index);
        }
    }

    #[inline]
    fn apply_double_sub_add_fused_from_source(
        &self,
        source: &[i16; L1],
        accumulation: &mut [i16; L1],
        sub_index0: usize,
        add_index0: usize,
        sub_index1: usize,
        add_index1: usize,
    ) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(
                weights,
                Some(source),
                accumulation,
                [sub_index0, sub_index1],
                [add_index0, add_index1],
            );
            return;
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            const { assert!(L1.is_multiple_of(32)) };
            let sub_weights0 = self.weight_row(sub_index0);
            let add_weights0 = self.weight_row(add_index0);
            let sub_weights1 = self.weight_row(sub_index1);
            let add_weights1 = self.weight_row(add_index1);

            // SAFETY: apply_sub_add_fused_from_source の AVX-512 経路と同じく、
            // source / accumulation は AccumulatorLayerStacks の先頭フィールドの各視点
            // （テストでは Aligned）由来で 64 バイトアライン。WeightBox の確保元も
            // ヒープ・共有 mapping ともに 64 バイトアラインで、L1 が 32 の倍数なので
            // 4 本の weight row の先頭も整列する。weight_row が各行の L1 要素を検証し、
            // 32 要素ずつ L1/32 回で範囲内を走査する。読み取り元と書き込み先は重ならない。
            unsafe {
                use std::arch::x86_64::*;
                let source_ptr = source.as_ptr();
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 32) {
                    let source_vec = _mm512_load_si512(source_ptr.add(i * 32) as *const __m512i);
                    let sub_vec0 = _mm512_load_si512(sub_ptr0.add(i * 32) as *const __m512i);
                    let add_vec0 = _mm512_load_si512(add_ptr0.add(i * 32) as *const __m512i);
                    let sub_vec1 = _mm512_load_si512(sub_ptr1.add(i * 32) as *const __m512i);
                    let add_vec1 = _mm512_load_si512(add_ptr1.add(i * 32) as *const __m512i);
                    let result = _mm512_add_epi16(
                        _mm512_add_epi16(_mm512_sub_epi16(source_vec, sub_vec0), add_vec0),
                        _mm512_sub_epi16(add_vec1, sub_vec1),
                    );
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            let sub_weights0 = self.weight_row(sub_index0);
            let add_weights0 = self.weight_row(add_index0);
            let sub_weights1 = self.weight_row(sub_index1);
            let add_weights1 = self.weight_row(add_index1);

            // SAFETY: apply_sub_add_fused_from_sourceと同じ。4本のweight rowも
            // すべてL1要素あり、16要素単位で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let source_ptr = source.as_ptr();
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 16) {
                    let source_vec = _mm256_load_si256(source_ptr.add(i * 16) as *const __m256i);
                    let sub_vec0 = _mm256_load_si256(sub_ptr0.add(i * 16) as *const __m256i);
                    let add_vec0 = _mm256_load_si256(add_ptr0.add(i * 16) as *const __m256i);
                    let sub_vec1 = _mm256_load_si256(sub_ptr1.add(i * 16) as *const __m256i);
                    let add_vec1 = _mm256_load_si256(add_ptr1.add(i * 16) as *const __m256i);
                    let result = _mm256_add_epi16(
                        _mm256_add_epi16(_mm256_sub_epi16(source_vec, sub_vec0), add_vec0),
                        _mm256_sub_epi16(add_vec1, sub_vec1),
                    );
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        #[allow(unreachable_code)]
        {
            accumulation.copy_from_slice(source);
            self.apply_double_sub_add_fused(
                accumulation,
                sub_index0,
                add_index0,
                sub_index1,
                add_index1,
            );
        }
    }

    #[inline]
    fn apply_sub_add_fused(
        &self,
        accumulation: &mut [i16; L1],
        sub_index: usize,
        add_index: usize,
    ) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(weights, None, accumulation, [sub_index], [add_index]);
            return;
        }
        let sub_weights = self.weight_row(sub_index);
        let add_weights = self.weight_row(add_index);

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY:
            // - accumulation は Aligned<[i16; L1]> 由来で 64 バイトアライン。
            // - weight row: AlignedBox の先頭が 64 バイトアライン、各行は
            //   L1 × sizeof(i16)(2) バイトなので
            //   全行の先頭も 64 バイト境界に揃う。
            // - L1 要素を 32 要素ずつ L1/32 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 32) {
                    let acc_vec = _mm512_load_si512(acc_ptr.add(i * 32) as *const __m512i);
                    let sub_vec = _mm512_load_si512(sub_ptr.add(i * 32) as *const __m512i);
                    let add_vec = _mm512_load_si512(add_ptr.add(i * 32) as *const __m512i);
                    let result = _mm512_add_epi16(_mm512_sub_epi16(acc_vec, sub_vec), add_vec);
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            // SAFETY:
            // - accumulation と各重み行は 32 バイトアライン。行幅 L1 * 2 は 32 の倍数。
            // - L1 要素を 16 要素ずつ L1/16 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let sub_vec = _mm256_load_si256(sub_ptr.add(i * 16) as *const __m256i);
                    let add_vec = _mm256_load_si256(add_ptr.add(i * 16) as *const __m256i);
                    let result = _mm256_add_epi16(_mm256_sub_epi16(acc_vec, sub_vec), add_vec);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            // SAFETY:
            // - accumulation / weight row は 16 バイト境界にある。
            // - L1 要素を 8 要素ずつ L1/8 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = _mm_load_si128(acc_ptr.add(i * 8) as *const __m128i);
                    let sub_vec = _mm_load_si128(sub_ptr.add(i * 8) as *const __m128i);
                    let add_vec = _mm_load_si128(add_ptr.add(i * 8) as *const __m128i);
                    let result = _mm_add_epi16(_mm_sub_epi16(acc_vec, sub_vec), add_vec);
                    _mm_store_si128(acc_ptr.add(i * 8) as *mut __m128i, result);
                }
            }
            return;
        }

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // SAFETY:
            // - WASM SIMD は unaligned load/store を許容する。
            // - L1 要素を 8 要素ずつ L1/8 回で完全に走査する。
            unsafe {
                use std::arch::wasm32::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr = sub_weights.as_ptr();
                let add_ptr = add_weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = v128_load(acc_ptr.add(i * 8) as *const v128);
                    let sub_vec = v128_load(sub_ptr.add(i * 8) as *const v128);
                    let add_vec = v128_load(add_ptr.add(i * 8) as *const v128);
                    let result = i16x8_add(i16x8_sub(acc_vec, sub_vec), add_vec);
                    v128_store(acc_ptr.add(i * 8) as *mut v128, result);
                }
            }
            return;
        }

        #[allow(unreachable_code)]
        for ((acc, &sub_weight), &add_weight) in
            accumulation.iter_mut().zip(sub_weights.iter()).zip(add_weights.iter())
        {
            *acc = acc.wrapping_sub(sub_weight).wrapping_add(add_weight);
        }
    }

    #[inline]
    fn apply_double_sub_add_fused(
        &self,
        accumulation: &mut [i16; L1],
        sub_index0: usize,
        add_index0: usize,
        sub_index1: usize,
        add_index1: usize,
    ) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(
                weights,
                None,
                accumulation,
                [sub_index0, sub_index1],
                [add_index0, add_index1],
            );
            return;
        }
        let sub_weights0 = self.weight_row(sub_index0);
        let add_weights0 = self.weight_row(add_index0);
        let sub_weights1 = self.weight_row(sub_index1);
        let add_weights1 = self.weight_row(add_index1);

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY:
            // - accumulation は Aligned<[i16; L1]> 由来で 64 バイトアライン。
            // - weight row: AlignedBox の先頭が 64 バイトアライン、各行は
            //   L1 × sizeof(i16)(2) バイトなので
            //   全行の先頭も 64 バイト境界に揃う。
            // - L1 要素を 32 要素ずつ L1/32 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 32) {
                    let acc_vec = _mm512_load_si512(acc_ptr.add(i * 32) as *const __m512i);
                    let sub_vec0 = _mm512_load_si512(sub_ptr0.add(i * 32) as *const __m512i);
                    let add_vec0 = _mm512_load_si512(add_ptr0.add(i * 32) as *const __m512i);
                    let sub_vec1 = _mm512_load_si512(sub_ptr1.add(i * 32) as *const __m512i);
                    let add_vec1 = _mm512_load_si512(add_ptr1.add(i * 32) as *const __m512i);
                    let result = _mm512_add_epi16(
                        _mm512_add_epi16(_mm512_sub_epi16(acc_vec, sub_vec0), add_vec0),
                        _mm512_sub_epi16(add_vec1, sub_vec1),
                    );
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            // SAFETY:
            // - accumulation と各重み行は 32 バイトアライン。行幅 L1 * 2 は 32 の倍数。
            // - L1 要素を 16 要素ずつ L1/16 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let sub_vec0 = _mm256_load_si256(sub_ptr0.add(i * 16) as *const __m256i);
                    let add_vec0 = _mm256_load_si256(add_ptr0.add(i * 16) as *const __m256i);
                    let sub_vec1 = _mm256_load_si256(sub_ptr1.add(i * 16) as *const __m256i);
                    let add_vec1 = _mm256_load_si256(add_ptr1.add(i * 16) as *const __m256i);
                    let result = _mm256_add_epi16(
                        _mm256_add_epi16(_mm256_sub_epi16(acc_vec, sub_vec0), add_vec0),
                        _mm256_sub_epi16(add_vec1, sub_vec1),
                    );
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            // SAFETY:
            // - accumulation / 4 本の weight row は 16 バイト境界にある。
            // - L1 要素を 8 要素ずつ L1/8 回で完全に走査する。
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = _mm_load_si128(acc_ptr.add(i * 8) as *const __m128i);
                    let sub_vec0 = _mm_load_si128(sub_ptr0.add(i * 8) as *const __m128i);
                    let add_vec0 = _mm_load_si128(add_ptr0.add(i * 8) as *const __m128i);
                    let sub_vec1 = _mm_load_si128(sub_ptr1.add(i * 8) as *const __m128i);
                    let add_vec1 = _mm_load_si128(add_ptr1.add(i * 8) as *const __m128i);
                    let result = _mm_add_epi16(
                        _mm_add_epi16(_mm_sub_epi16(acc_vec, sub_vec0), add_vec0),
                        _mm_sub_epi16(add_vec1, sub_vec1),
                    );
                    _mm_store_si128(acc_ptr.add(i * 8) as *mut __m128i, result);
                }
            }
            return;
        }

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // SAFETY:
            // - WASM SIMD は unaligned load/store を許容する。
            // - L1 要素を 8 要素ずつ L1/8 回で完全に走査する。
            unsafe {
                use std::arch::wasm32::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let sub_ptr0 = sub_weights0.as_ptr();
                let add_ptr0 = add_weights0.as_ptr();
                let sub_ptr1 = sub_weights1.as_ptr();
                let add_ptr1 = add_weights1.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = v128_load(acc_ptr.add(i * 8) as *const v128);
                    let sub_vec0 = v128_load(sub_ptr0.add(i * 8) as *const v128);
                    let add_vec0 = v128_load(add_ptr0.add(i * 8) as *const v128);
                    let sub_vec1 = v128_load(sub_ptr1.add(i * 8) as *const v128);
                    let add_vec1 = v128_load(add_ptr1.add(i * 8) as *const v128);
                    let result = i16x8_add(
                        i16x8_add(i16x8_sub(acc_vec, sub_vec0), add_vec0),
                        i16x8_sub(add_vec1, sub_vec1),
                    );
                    v128_store(acc_ptr.add(i * 8) as *mut v128, result);
                }
            }
            return;
        }

        #[allow(unreachable_code)]
        for ((((acc, &sub_weight0), &add_weight0), &sub_weight1), &add_weight1) in accumulation
            .iter_mut()
            .zip(sub_weights0.iter())
            .zip(add_weights0.iter())
            .zip(sub_weights1.iter())
            .zip(add_weights1.iter())
        {
            *acc = acc
                .wrapping_sub(sub_weight0)
                .wrapping_add(add_weight0)
                .wrapping_sub(sub_weight1)
                .wrapping_add(add_weight1);
        }
    }

    /// 重みを累積値から減算（SIMD最適化版）
    ///
    /// x86 の i16 経路は整列ロード・ストアを使う。i8 経路は非整列ロードで重みを符号拡張する。
    #[inline]
    fn sub_weights(&self, accumulation: &mut [i16; L1], index: usize) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(weights) = W::packed(self.rows) {
            super::ft_packed8::update(weights, None, accumulation, [index], []);
            return;
        }
        let weights = self.weight_row(index);

        // AVX-512 BW: 512bit = 32 x i16, L1/32 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))]
        {
            // SAFETY: add_weights と同様
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 32) {
                    let acc_vec = _mm512_load_si512(acc_ptr.add(i * 32) as *const __m512i);
                    let weight_vec = _mm512_load_si512(weight_ptr.add(i * 32) as *const __m512i);
                    let result = _mm512_sub_epi16(acc_vec, weight_vec);
                    _mm512_store_si512(acc_ptr.add(i * 32) as *mut __m512i, result);
                }
            }
            return;
        }

        // AVX2: 256bit = 16 x i16, L1/16 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512bw")
        ))]
        {
            // SAFETY: add_weights と同様
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 16) {
                    let acc_vec = _mm256_load_si256(acc_ptr.add(i * 16) as *const __m256i);
                    let weight_vec = _mm256_load_si256(weight_ptr.add(i * 16) as *const __m256i);
                    let result = _mm256_sub_epi16(acc_vec, weight_vec);
                    _mm256_store_si256(acc_ptr.add(i * 16) as *mut __m256i, result);
                }
            }
            return;
        }

        // SSE2: 128bit = 8 x i16, L1/8 iterations
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            // SAFETY: 同上（16バイトアライン）
            unsafe {
                use std::arch::x86_64::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = _mm_load_si128(acc_ptr.add(i * 8) as *const __m128i);
                    let weight_vec = _mm_load_si128(weight_ptr.add(i * 8) as *const __m128i);
                    let result = _mm_sub_epi16(acc_vec, weight_vec);
                    _mm_store_si128(acc_ptr.add(i * 8) as *mut __m128i, result);
                }
            }
            return;
        }

        // WASM SIMD128: 128bit = 8 x i16, L1/8 iterations
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // SAFETY: WASM SIMD128 はアライメント不要
            unsafe {
                use std::arch::wasm32::*;
                let acc_ptr = accumulation.as_mut_ptr();
                let weight_ptr = weights.as_ptr();

                for i in 0..(L1 / 8) {
                    let acc_vec = v128_load(acc_ptr.add(i * 8) as *const v128);
                    let weight_vec = v128_load(weight_ptr.add(i * 8) as *const v128);
                    let result = i16x8_sub(acc_vec, weight_vec);
                    v128_store(acc_ptr.add(i * 8) as *mut v128, result);
                }
            }
            return;
        }

        // スカラーフォールバック（非飽和演算）
        #[allow(unreachable_code)]
        for (acc, &weight) in accumulation.iter_mut().zip(weights) {
            *acc = acc.wrapping_sub(weight);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nnue::accumulator::ChangedBonaPiece;
    use crate::nnue::bona_piece::ExtBonaPiece;
    #[cfg(feature = "nnue-psqt")]
    use crate::nnue::constants::DEFAULT_NUM_BUCKETS;

    use crate::nnue::constants::NNUE_PYTORCH_L1;
    use crate::nnue::ls_feature_spec::HalfKaHmMergedSpec;
    use crate::nnue::piece_list::PieceNumber;
    #[cfg(not(feature = "nnue-effect-bucket"))]
    use crate::types::Piece;
    use crate::types::{File, PieceType, Rank, Square};

    const TEST_L1: usize = NNUE_PYTORCH_L1;

    type TestSpec = HalfKaHmMergedSpec;
    type TestFt = FeatureTransformerLayerStacks<TEST_L1, TestSpec>;

    #[cfg(all(
        feature = "nnue-threat",
        any(feature = "layerstack-arch", not(feature = "nnue-effect-bucket"))
    ))]
    #[test]
    fn threat_walk_matches_full_refresh_after_undo_and_redo() {
        use crate::movegen::{MoveList, generate_legal_all};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const L1: usize = 1536;
        let mut ft = FeatureTransformerLayerStacks::<L1, TestSpec>::for_accumulator_tests();
        ft.has_threat = true;
        #[cfg(feature = "king-features")]
        {
            ft.has_pins = true;
            ft.threat_weights = AlignedBox::new_zeroed(
                (THREAT_DIMENSIONS + threat_features::PIN_DIMENSIONS) * threat_width(L1),
            )
            .into();
        }
        let width = threat_width(L1);
        for (row, weights) in ft.threat_weights.make_mut().chunks_exact_mut(width).enumerate() {
            let seed = (row as u32).wrapping_mul(0x9e37_79b9);
            for (lane, weight) in weights.iter_mut().enumerate() {
                *weight = (seed.rotate_left((lane % 32) as u32) >> 24) as i8;
            }
        }
        let check = |pos: &Position, stack: &AccumulatorStackLayerStacks<L1>| {
            let mut fresh = AccumulatorLayerStacks::new();
            ft.refresh_accumulator(pos, &mut fresh);
            let actual = &stack.current().accumulator;
            assert!(actual.computed_accumulation);
            for p in 0..2 {
                assert_eq!(actual.get_threat(p), fresh.get_threat(p), "{} p={p}", pos.to_sfen());
            }
        };
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x1536_7aee);
        let mut covered = [false; 4];
        let mut batch_lengths = [false; 5];
        for _ in 0..4 {
            let mut pos = Position::new();
            pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
            let mut stack = AccumulatorStackLayerStacks::new();
            let mut cache = AccumulatorCacheLayerStacks::new();
            ft.refresh_accumulator(&pos, &mut stack.current_mut().accumulator);
            for batch in 0..40 {
                // 5 手の batch は祖先を遡る上限 (4 手) を超えて全部の作り直しになるので、手の種類は数えない
                let via_diff = batch % 5 != 4;
                let mut played = Vec::new();
                for _ in 0..=batch % 5 {
                    let mut legal = MoveList::new();
                    generate_legal_all(&pos, &mut legal);
                    if legal.is_empty() {
                        break;
                    }
                    let mv = legal[rng.random_range(0..legal.len())];
                    if via_diff {
                        covered[0] |= !pos.piece_on(mv.to()).is_none();
                        covered[1] |= mv.is_promote();
                        covered[2] |= mv.is_drop();
                        covered[3] |= !mv.is_drop()
                            && pos.piece_on(mv.from()).piece_type() == PieceType::King;
                    }
                    stack.push();
                    stack.current_mut().dirty_piece = pos.do_move(mv, pos.gives_check(mv));
                    played.push(mv);
                }
                if played.is_empty() {
                    break;
                }
                batch_lengths[played.len() - 1] = true;
                ft.ensure_accumulator(&pos, &mut stack, Some(&mut cache));
                check(&pos, &stack);

                for &mv in played.iter().rev() {
                    pos.undo_move(mv);
                    stack.pop();
                }
                check(&pos, &stack);
                for mv in played {
                    stack.push();
                    stack.current_mut().dirty_piece = pos.do_move(mv, pos.gives_check(mv));
                }
                ft.ensure_accumulator(&pos, &mut stack, Some(&mut cache));
                check(&pos, &stack);
            }
        }
        assert_eq!(covered, [true; 4], "捕獲・成り・駒打ち・玉移動");
        assert_eq!(batch_lengths, [true; 5]);
    }

    #[cfg(all(
        feature = "nnue-threat",
        any(feature = "layerstack-arch", not(feature = "nnue-effect-bucket"))
    ))]
    #[test]
    fn siblings_under_unevaluated_parent_match_full_refresh() {
        use crate::movegen::{MoveList, generate_legal_all};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const L1: usize = 1536;
        for pack in [false, true] {
            let mut ft = FeatureTransformerLayerStacks::<L1, TestSpec>::for_accumulator_tests();
            ft.has_threat = true;
            #[cfg(feature = "king-features")]
            {
                ft.has_pins = true;
                ft.threat_weights = AlignedBox::new_zeroed(
                    (THREAT_DIMENSIONS + threat_features::PIN_DIMENSIONS) * threat_width(L1),
                )
                .into();
            }
            let width = threat_width(L1);
            for (row, weights) in ft.threat_weights.make_mut().chunks_exact_mut(width).enumerate() {
                let seed = (row as u32).wrapping_mul(0x9e37_79b9);
                for (lane, weight) in weights.iter_mut().enumerate() {
                    *weight = (seed.rotate_left((lane % 32) as u32) >> 24) as i8;
                }
            }
            fill_piece_weights_for_tests(&mut ft, pack);
            #[cfg(feature = "nnue-psqt")]
            {
                let buckets = DEFAULT_NUM_BUCKETS;
                let mut psqt = AlignedBox::new_zeroed(TestSpec::DIMENSIONS * buckets);
                for (i, weight) in psqt.iter_mut().enumerate() {
                    *weight = (i as i32 * 7) % 1000 - 500;
                }
                ft.psqt_weights = psqt.into();
                ft.psqt_num_buckets = buckets;
                ft.has_psqt = true;
            }
            let check = |pos: &Position, acc: &AccumulatorLayerStacks<L1>| {
                let mut fresh = AccumulatorLayerStacks::new();
                ft.refresh_accumulator(pos, &mut fresh);
                assert!(acc.computed_accumulation);
                assert_eq!(acc.accumulation, fresh.accumulation, "{}", pos.to_sfen());
                assert_ne!(acc.accumulation, [[0; L1]; 2]);
                #[cfg(feature = "nnue-psqt")]
                {
                    assert_eq!(acc.psqt_accumulation, fresh.psqt_accumulation, "{}", pos.to_sfen());
                    assert_ne!(acc.psqt_accumulation[0][0], 0);
                }
                assert_eq!(acc.threat_accumulation, fresh.threat_accumulation, "{}", pos.to_sfen());
            };
            let evaluate_child = |pos: &mut Position,
                                  stack: &mut AccumulatorStackLayerStacks<L1>,
                                  cache: &mut AccumulatorCacheLayerStacks<L1>,
                                  mv| {
                stack.push();
                stack.current_mut().dirty_piece = pos.do_move(mv, pos.gives_check(mv));
                ft.ensure_accumulator(pos, stack, Some(cache));
                check(pos, &stack.current().accumulator);
                pos.undo_move(mv);
                stack.pop();
            };
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x51b1_1465);
            let mut filled = [0; 2];
            for _ in 0..6 {
                let mut pos = Position::new();
                pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
                let mut stack = AccumulatorStackLayerStacks::new();
                let mut cache = AccumulatorCacheLayerStacks::new();
                'game: for round in 0..12 {
                    // 評価しない局面を 5 手続けると、子は計算済みの祖先を持たない。
                    // 2 手なら、子の Threat は 3 手前の祖先からの差分になる。
                    for _ in 0..[5, 2][round % 2] {
                        let mut legal = MoveList::new();
                        generate_legal_all(&pos, &mut legal);
                        if legal.is_empty() {
                            break 'game;
                        }
                        let mv = legal[rng.random_range(0..legal.len())];
                        stack.push();
                        stack.current_mut().dirty_piece = pos.do_move(mv, pos.gives_check(mv));
                    }
                    let mut legal = MoveList::new();
                    generate_legal_all(&pos, &mut legal);
                    for &mv in legal.iter() {
                        evaluate_child(&mut pos, &mut stack, &mut cache, mv);
                    }
                    if stack.current().accumulator.computed_accumulation {
                        filled[round % 2] += 1;
                        check(&pos, &stack.current().accumulator);
                    }
                    ft.ensure_accumulator(&pos, &mut stack, Some(&mut cache));
                    check(&pos, &stack.current().accumulator);
                }
            }
            assert!(
                filled.iter().all(|&n| n >= 10),
                "親に書いた回数 {filled:?} (祖先なし, 3 手前に祖先)"
            );

            // 2 つ目の子が玉の手なら親には書かず、その次の子で書く (先手番・後手番の両方)。
            for sfen in [
                crate::position::SFEN_HIRATE,
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
            ] {
                let mut pos = Position::new();
                pos.set_sfen(sfen).unwrap();
                let mut stack = AccumulatorStackLayerStacks::new();
                let mut cache = AccumulatorCacheLayerStacks::new();
                let mut legal = MoveList::new();
                generate_legal_all(&pos, &mut legal);
                let from = pos.king_square(pos.side_to_move());
                let others: Vec<_> = legal.iter().copied().filter(|mv| mv.from() != from).collect();
                let king_move = *legal.iter().find(|mv| mv.from() == from).unwrap();
                for mv in [others[0], king_move] {
                    evaluate_child(&mut pos, &mut stack, &mut cache, mv);
                }
                let parent = &stack.current().accumulator;
                assert!(parent.child_refreshed && !parent.computed_accumulation);
                evaluate_child(&mut pos, &mut stack, &mut cache, others[1]);
                assert!(stack.current().accumulator.computed_accumulation);
                check(&pos, &stack.current().accumulator);
            }
        }
    }

    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn read_psqt_rejects_out_of_range_bucket_counts() {
        let mut ft = make_test_transformer();
        for n in [0, 33, 64] {
            let err = ft.read_psqt(&mut io::empty(), n).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            if n > 0 {
                assert_eq!(
                    err.to_string(),
                    "LayerStacks nets with PSQT support at most 32 buckets"
                );
            }
        }
    }

    #[test]
    fn fixed_width_loaders_handle_width_48_for_compiled_simd() {
        const WIDTH: usize = 48;
        type Ft = FeatureTransformerLayerStacks<WIDTH, TestSpec>;
        let element_count = (1 + TestSpec::DIMENSIONS) * WIDTH;
        let raw = vec![0; 2 * element_count];
        let mut compressed = crate::nnue::leb128::LEB128_MAGIC.to_vec();
        compressed.extend_from_slice(&(element_count as u32).to_le_bytes());
        compressed.resize(compressed.len() + element_count, 0);

        for result in [
            Ft::read(&mut raw.as_slice()),
            Ft::read_leb128(&mut compressed.as_slice()),
        ] {
            if cfg!(all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw"
            )) {
                let error = result.err().expect("width 48 must be rejected");
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("multiple of 32, got 48"));
            } else {
                let ft = result.unwrap();
                let expected = if cfg!(all(target_arch = "x86_64", target_feature = "avx2")) {
                    "int8"
                } else {
                    "i16"
                };
                assert_eq!(ft.piece_ft_storage(), expected);
                assert_eq!(ft.piece_weights().len(), TestSpec::DIMENSIONS * WIDTH);
            }
        }
    }

    /// 駒の重みを行・列ごとに違う値で埋める。`pack` なら i8 に詰められる構成では i8 の経路を通る。
    #[cfg(all(
        feature = "nnue-threat",
        any(feature = "layerstack-arch", not(feature = "nnue-effect-bucket"))
    ))]
    fn fill_piece_weights_for_tests<const L1: usize>(
        ft: &mut FeatureTransformerLayerStacks<L1, TestSpec>,
        pack: bool,
    ) {
        let mut weights = AlignedBox::<i16>::new_zeroed(TestSpec::DIMENSIONS * L1);
        for (i, weight) in weights.iter_mut().enumerate() {
            *weight = ((i as u32).wrapping_mul(0x9e37_79b9) >> 26) as i16 - 32;
        }
        ft.weights = if pack {
            crate::nnue::piece_weights::select(weights.into(), None)
        } else {
            weights.into()
        };
    }

    fn make_test_transformer() -> TestFt {
        FeatureTransformerLayerStacks::<TEST_L1, TestSpec> {
            biases: Aligned([0; TEST_L1]),
            weights: AlignedBox::new_zeroed(TestSpec::DIMENSIONS * TEST_L1).into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn shared_threat_full_refresh_matches_per_perspective_raw_accumulator() {
        fn check<const N: usize>() {
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_accumulator_tests();
            ft.has_threat = true;
            for (i, w) in ft.threat_weights.make_mut().iter_mut().enumerate() {
                *w = (i as u8).wrapping_mul(73).wrapping_add((i / threat_width(N)) as u8) as i8;
            }
            threat_features::for_each_full_refresh_test_position(|pos| {
                let mut expected = [super::super::threat_width::zero::<N>(); 2];
                for perspective in [Color::Black, Color::White] {
                    threat_features::for_each_active_threat_index(
                        pos,
                        perspective,
                        pos.king_square(perspective),
                        |index| {
                            for (a, &w) in expected[perspective.index()]
                                .iter_mut()
                                .zip(ft.threat_weight_row(index))
                            {
                                *a = a.wrapping_add(i16::from(w));
                            }
                        },
                    );
                }
                let mut actual = AccumulatorLayerStacks::<N>::new();
                for refresh in [[true, true], [true, false], [false, true], [false, false]] {
                    let mut sentinel = super::super::threat_width::zero::<N>();
                    sentinel.fill(i16::MAX);
                    actual.threat_accumulation.fill(sentinel);
                    ft.refresh_threat_perspectives(pos, &mut actual, refresh);
                    for p in 0..2 {
                        assert_eq!(
                            actual.get_threat(p),
                            if refresh[p] { &expected[p] } else { &sentinel }
                        );
                    }
                }
                ft.refresh_accumulator(pos, &mut actual);
                assert_eq!(actual.threat_accumulation, expected);
                let mut cache = AccumulatorCacheLayerStacks::<N>::new();
                ft.refresh_accumulator_with_cache(pos, &mut actual, &mut cache);
                assert_eq!(actual.threat_accumulation, expected);
                let mut stack = AccumulatorStackLayerStacks::<N>::new();
                ft.update_with_threat_ancestor(pos, &mut stack, Some(&mut cache));
                assert_eq!(stack.current().accumulator.threat_accumulation, expected);
            });
        }
        check::<32>();
        check::<288>();
        check::<1536>();
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn threat_ancestor_matches_full_refresh() {
        use crate::movegen::{MoveList, generate_legal};
        const N: usize = if cfg!(feature = "layerstacks-dense-concat-768x16x64") {
            768
        } else if cfg!(feature = "layerstacks-1024x15x64") {
            1024
        } else if cfg!(feature = "layerstacks-2304x15x64") {
            2304
        } else if cfg!(any(
            feature = "threat-width-256",
            feature = "threat-width-512",
            feature = "threat-width-768"
        )) {
            1536
        } else {
            64
        };
        let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_accumulator_tests();
        ft.has_threat = true;
        #[cfg(feature = "king-features")]
        {
            ft.has_pins = true;
            ft.threat_weights = AlignedBox::new_zeroed(
                (THREAT_DIMENSIONS + threat_features::PIN_DIMENSIONS) * threat_width(N),
            )
            .into();
        }
        let width = super::super::expected_threat_width(N);
        let dims = THREAT_DIMENSIONS;
        #[cfg(feature = "king-features")]
        let dims = dims + threat_features::PIN_DIMENSIONS;
        assert_eq!(ft.threat_weights.len(), dims * width);
        assert_eq!(AccumulatorLayerStacks::<N>::new().get_threat(0).len(), width);
        for (i, w) in ft.threat_weights.make_mut().iter_mut().enumerate() {
            *w = ((i * 73 + i / width * 19) % 255) as i8;
        }
        for (i, w) in ft.weights.make_mut().iter_mut().enumerate() {
            *w = ((i * 17 + i / N * 23) % 511) as i16 - 255;
        }
        ft.biases.0.fill(i16::MAX - 100);
        #[cfg(feature = "nnue-psqt")]
        {
            ft.has_psqt = true;
            ft.psqt_num_buckets = MAX_LAYER_STACK_PSQT_BUCKETS;
            ft.psqt_weights =
                AlignedBox::new_zeroed(TestSpec::DIMENSIONS * MAX_LAYER_STACK_PSQT_BUCKETS).into();
            for (i, w) in ft.psqt_weights.make_mut().iter_mut().enumerate() {
                *w = ((i * 37 + i / MAX_LAYER_STACK_PSQT_BUCKETS * 13) % 1023) as i32 - 511;
            }
            for (bucket, bias) in ft.psqt_biases.iter_mut().enumerate() {
                *bias = bucket as i32 * 101 - 353;
            }
        }
        let sfens = [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "+Bn1g2s1l/2skg2r1/ppppp1n1p/5bpp1/5p1P1/2P6/PP1PP1P1P/1SK2S1R1/LN1G1G1NL w Lp 24",
            "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1",
            "l6nl/5+P1gk/2np1S3/p1p4Pp/3P2Sp1/1PPb2P1P/P5GS1/R8/LN4bKL w RGgsn5p 1",
            "4k4/9/9/9/9/9/9/4K4/9 b RBGSNLP 1",
        ];
        for sfen in sfens {
            for cached in [false, true] {
                for stride in [1, 2, 4, 6] {
                    let mut pos = Position::new();
                    pos.set_sfen(sfen).unwrap();
                    let mut stack = AccumulatorStackLayerStacks::<N>::new();
                    let mut cache = AccumulatorCacheLayerStacks::<N>::new();
                    ft.refresh_accumulator(&pos, &mut stack.current_mut().accumulator);
                    let mut direct = stack.current().accumulator.clone();
                    let mut moves = Vec::new();
                    for ply in 0..24 {
                        let mut list = MoveList::new();
                        generate_legal(&pos, &mut list);
                        if list.is_empty() {
                            break;
                        }
                        let mv = list[(ply * 137 + stride * 31) % list.len()];
                        let dirty = pos.do_move(mv, pos.gives_check(mv));
                        stack.push();
                        stack.current_mut().dirty_piece = dirty;
                        moves.push(mv);
                        let mut next_direct = AccumulatorLayerStacks::<N>::new();
                        if cached {
                            ft.update_accumulator_with_cache(
                                &pos,
                                &dirty,
                                &mut next_direct,
                                &direct,
                                &mut cache,
                            );
                        } else {
                            ft.update_accumulator(&pos, &dirty, &mut next_direct, &direct);
                        }
                        direct = next_direct;
                        if (ply + 1) % stride == 0 {
                            ft.update_with_threat_ancestor(
                                &pos,
                                &mut stack,
                                cached.then_some(&mut cache),
                            );
                            let mut expected = AccumulatorLayerStacks::<N>::new();
                            ft.refresh_accumulator(&pos, &mut expected);
                            assert_eq!(direct.accumulation, expected.accumulation);
                            assert_eq!(direct.threat_accumulation, expected.threat_accumulation);
                            #[cfg(feature = "nnue-psqt")]
                            assert_eq!(direct.psqt_accumulation, expected.psqt_accumulation);
                            assert_eq!(
                                stack.current().accumulator.accumulation,
                                expected.accumulation,
                                "piece {sfen}, ply {ply}, stride {stride}"
                            );
                            assert_eq!(
                                stack.current().accumulator.threat_accumulation,
                                expected.threat_accumulation,
                                "threat {sfen}, ply {ply}, stride {stride}"
                            );
                            #[cfg(feature = "nnue-psqt")]
                            assert_eq!(
                                stack.current().accumulator.psqt_accumulation,
                                expected.psqt_accumulation,
                                "psqt {sfen}, ply {ply}, stride {stride}, cached {cached}"
                            );
                            if !pos.in_check() {
                                pos.do_null_move();
                                stack.push();
                                ft.update_with_threat_ancestor(
                                    &pos,
                                    &mut stack,
                                    cached.then_some(&mut cache),
                                );
                                assert_eq!(
                                    stack.current().accumulator.threat_accumulation,
                                    expected.threat_accumulation
                                );
                                assert_eq!(
                                    stack.current().accumulator.accumulation,
                                    expected.accumulation
                                );
                                #[cfg(feature = "nnue-psqt")]
                                assert_eq!(
                                    stack.current().accumulator.psqt_accumulation,
                                    expected.psqt_accumulation
                                );
                                stack.pop();
                                pos.undo_null_move();
                            }
                        }
                    }
                    while let Some(mv) = moves.pop() {
                        stack.pop();
                        pos.undo_move(mv);
                        ft.update_with_threat_ancestor(
                            &pos,
                            &mut stack,
                            cached.then_some(&mut cache),
                        );
                        let mut expected = AccumulatorLayerStacks::<N>::new();
                        ft.refresh_accumulator(&pos, &mut expected);
                        assert_eq!(
                            stack.current().accumulator.threat_accumulation,
                            expected.threat_accumulation
                        );
                        assert_eq!(stack.current().accumulator.accumulation, expected.accumulation);
                        #[cfg(feature = "nnue-psqt")]
                        assert_eq!(
                            stack.current().accumulator.psqt_accumulation,
                            expected.psqt_accumulation
                        );
                    }
                    stack.reset();
                    ft.threat_weights.make_mut()[0] = ft.threat_weights[0].wrapping_add(1);
                    ft.update_with_threat_ancestor(&pos, &mut stack, cached.then_some(&mut cache));
                    let mut expected = AccumulatorLayerStacks::<N>::new();
                    ft.refresh_accumulator(&pos, &mut expected);
                    #[cfg(feature = "nnue-psqt")]
                    assert_eq!(
                        stack.current().accumulator.psqt_accumulation,
                        expected.psqt_accumulation
                    );
                    assert_eq!(
                        stack.current().accumulator.threat_accumulation,
                        expected.threat_accumulation
                    );
                }
            }
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn full_threat_batches_match_wrapping_scalar() {
        fn check<const N: usize>() {
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_output_transform_tests();
            let mut weights = AlignedBox::<i8>::new_zeroed(threat_width(N) * 3);
            for (i, w) in weights.iter_mut().enumerate() {
                *w = match i % 7 {
                    0 => i8::MIN,
                    1 => i8::MAX,
                    _ => (i as u8).wrapping_mul(73) as i8,
                };
            }
            ft.threat_weights = weights.into();
            for count in [0, 1, 3, 133, 173, 191, 192, 193, 385, 769] {
                for repeated in [false, true] {
                    let mut actual = super::super::threat_width::zero::<N>();
                    actual.fill(i16::MAX);
                    let mut expected = super::super::threat_width::zero::<N>();
                    let mut batch = ThreatRefreshBatch::new();
                    for i in 0..count {
                        let index = if repeated { 0 } else { i % 3 };
                        batch.push(&ft, &mut actual, index);
                        for (a, &w) in expected.iter_mut().zip(ft.threat_weight_row(index)) {
                            *a = a.wrapping_add(i16::from(w));
                        }
                    }
                    batch.flush(&ft, &mut actual);
                    assert_eq!(actual, expected, "width {N}, count {count}, repeated {repeated}");
                }
            }
            for count in [0, 1, 3, 192] {
                let indices = vec![0; count];
                let mut actual = super::super::threat_width::zero::<N>();
                for (i, a) in actual.iter_mut().enumerate() {
                    *a = if i % 2 == 0 { i16::MAX } else { i16::MIN };
                }
                let mut expected = actual;
                for &index in &indices {
                    for (a, &w) in expected.iter_mut().zip(ft.threat_weight_row(index)) {
                        *a = a.wrapping_add(i16::from(w));
                    }
                }
                ft.apply_threat_refresh_batch::<false>(&mut actual, &indices);
                assert_eq!(actual, expected, "continuation width {N}, count {count}");
            }
        }
        check::<96>();
        check::<128>();
        check::<256>();
        check::<288>();
        check::<512>();
        check::<768>();
        check::<1536>();
        #[cfg(ls_dense_concat_large)]
        check::<{ super::super::dense_concat::DENSE_CONCAT_FT }>();
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn full_threat_refresh_matches_scalar_raw_accumulator() {
        const N: usize = if cfg!(feature = "layerstacks-dense-concat-768x16x64") {
            768
        } else if cfg!(feature = "layerstacks-1024x15x64") {
            1024
        } else if cfg!(feature = "layerstacks-2304x15x64") {
            2304
        } else if cfg!(any(
            feature = "threat-width-256",
            feature = "threat-width-512",
            feature = "threat-width-768"
        )) {
            1536
        } else {
            256
        };
        let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_accumulator_tests();
        ft.has_threat = true;
        let width = super::super::expected_threat_width(N);
        assert_eq!(ft.threat_weights.len(), THREAT_DIMENSIONS * width);
        for (i, w) in ft.threat_weights.make_mut().iter_mut().enumerate() {
            *w = (i as u8).wrapping_mul(73).wrapping_add((i / width) as u8) as i8;
        }
        for sfen in [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "+Bn1g2s1l/2skg2r1/ppppp1n1p/5bpp1/5p1P1/2P6/PP1PP1P1P/1SK2S1R1/LN1G1G1NL w Lp 24",
            "4k4/9/9/9/9/9/9/4K4/9 b RBGSNLP 1",
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut expected = [vec![0i16; width], vec![0i16; width]];
            for perspective in [Color::Black, Color::White] {
                threat_features::for_each_active_threat_index(
                    &pos,
                    perspective,
                    pos.king_square(perspective),
                    |index| {
                        for (a, &w) in expected[perspective.index()]
                            .iter_mut()
                            .zip(&ft.threat_weights[index * width..(index + 1) * width])
                        {
                            *a = a.wrapping_add(i16::from(w));
                        }
                    },
                );
            }
            let mut actual = AccumulatorLayerStacks::<N>::new();
            ft.refresh_accumulator(&pos, &mut actual);
            assert_eq!(actual.threat_accumulation.each_ref().map(|v| v.as_slice()), expected);
            let mut cache = AccumulatorCacheLayerStacks::<N>::new();
            ft.refresh_accumulator_with_cache(&pos, &mut actual, &mut cache);
            assert_eq!(actual.threat_accumulation.each_ref().map(|v| v.as_slice()), expected);
            let mut stack = AccumulatorStackLayerStacks::<N>::new();
            ft.update_with_threat_ancestor(&pos, &mut stack, Some(&mut cache));
            assert_eq!(
                stack.current().accumulator.threat_accumulation.each_ref().map(|v| v.as_slice()),
                expected
            );
        }
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn batched_threat_rows_match_scalar() {
        fn check<const N: usize>() {
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_output_transform_tests();
            let mut weights =
                AlignedBox::<i8>::new_zeroed(super::super::threat_width::width(N) * 3);
            for (i, w) in weights.iter_mut().enumerate() {
                *w = ((i as u32).wrapping_mul(0x9e37_79b9) >> 24) as i8;
            }
            ft.threat_weights = weights.into();
            for count in 0..=MAX_CHANGED_THREAT_FEATURES {
                let mut indices = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                for i in 0..count {
                    assert!(indices.push(i % 3));
                }
                let mut actual = Aligned(super::super::threat_width::zero::<N>());
                for (i, x) in actual.0.iter_mut().enumerate() {
                    *x = if i % 2 == 0 {
                        i16::MAX - (i % 7) as i16
                    } else {
                        i16::MIN + (i % 7) as i16
                    };
                }
                let initial = actual.0;
                let mut expected = initial;
                for row in indices.iter() {
                    for (i, x) in expected.iter_mut().enumerate() {
                        *x = x.wrapping_add(i16::from(
                            ft.threat_weights[row * super::super::threat_width::width(N) + i],
                        ));
                    }
                }
                ft.apply_threat_rows::<true>(&mut actual.0, &indices);
                assert_eq!(actual.0, expected);
                ft.apply_threat_rows::<false>(&mut actual.0, &indices);
                assert_eq!(actual.0, initial);
            }
        }
        check::<96>();
        check::<64>();
        check::<256>();
        check::<512>();
        check::<768>();
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn threat_rows_from_source_match_copy_and_in_place_updates() {
        fn check<const N: usize>() {
            let width = super::super::threat_width::width(N);
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_output_transform_tests();
            let mut weights = AlignedBox::<i8>::new_zeroed(width * 5);
            for (i, w) in weights.iter_mut().enumerate() {
                *w = ((i as u32).wrapping_mul(0x9e37_79b9) >> 24) as i8;
            }
            ft.threat_weights = weights.into();
            let mut source = Aligned(super::super::threat_width::zero::<N>());
            for (i, x) in source.0.iter_mut().enumerate() {
                *x = if i % 2 == 0 {
                    i16::MAX - (i % 7) as i16
                } else {
                    i16::MIN + (i % 7) as i16
                };
            }
            for (removes, adds) in [
                (0, 0),
                (1, 0),
                (0, 1),
                (1, 1),
                (3, 5),
                (MAX_CHANGED_THREAT_FEATURES, 2),
            ] {
                let mut removed = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                removed.extend((0..removes).map(|i| i % 5));
                let mut added = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                added.extend((0..adds).map(|i| (i * 3 + 1) % 5));
                let mut expected = source.0;
                for (rows, sign) in [(&removed, -1i16), (&added, 1)] {
                    for row in rows.iter() {
                        for (i, x) in expected.iter_mut().enumerate() {
                            let w = i16::from(ft.threat_weights[row * width + i]);
                            *x = x.wrapping_add(w * sign);
                        }
                    }
                }
                let mut actual = Aligned(super::super::threat_width::zero::<N>());
                actual.0.fill(0x55);
                ft.apply_threat_rows_from_source(&source.0, &mut actual.0, &removed, &added);
                assert_eq!(actual.0, expected);
            }
        }
        check::<96>();
        check::<256>();
        check::<512>();
        check::<768>();
        check::<1536>();
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn threat_row_updates_match_wrapping_scalar() {
        fn check<const N: usize>() {
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_output_transform_tests();
            let mut weights =
                AlignedBox::<i8>::new_zeroed(super::super::threat_width::width(N) * 2);
            for (i, w) in weights.iter_mut().enumerate() {
                *w = (i as u8).wrapping_mul(73) as i8;
            }
            ft.threat_weights = weights.into();
            let mut actual = Aligned(super::super::threat_width::zero::<N>());
            for (i, x) in actual.0.iter_mut().enumerate() {
                *x = if i % 2 == 0 {
                    i16::MAX - (i % 7) as i16
                } else {
                    i16::MIN + (i % 7) as i16
                };
            }
            let initial = actual.0;
            for row in 0..2 {
                let mut expected = initial;
                for (i, x) in expected.iter_mut().enumerate() {
                    *x = x.wrapping_add(i16::from(
                        ft.threat_weights[row * super::super::threat_width::width(N) + i],
                    ));
                }
                actual.0 = initial;
                ft.add_threat_weights(&mut actual.0, row);
                assert_eq!(actual.0, expected);
                ft.sub_threat_weights(&mut actual.0, row);
                assert_eq!(actual.0, initial);
                for (i, x) in expected.iter_mut().enumerate() {
                    *x = initial[i].wrapping_sub(i16::from(
                        ft.threat_weights[row * super::super::threat_width::width(N) + i],
                    ));
                }
                ft.sub_threat_weights(&mut actual.0, row);
                assert_eq!(actual.0, expected);
            }
        }
        check::<96>();
        check::<64>();
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn threat_row_batches_match_wrapping_scalar() {
        fn check<const N: usize>() {
            let width = super::super::threat_width::width(N);
            let mut ft = FeatureTransformerLayerStacks::<N, TestSpec>::for_output_transform_tests();
            let mut weights = AlignedBox::<i8>::new_zeroed(width * 4);
            for (i, w) in weights.iter_mut().enumerate() {
                *w = (i as u8).wrapping_mul(73).wrapping_add(5) as i8;
            }
            ft.threat_weights = weights.into();
            let mut initial = super::super::threat_width::zero::<N>();
            for (i, x) in initial.iter_mut().enumerate() {
                *x = if i % 2 == 0 {
                    i16::MAX - (i % 7) as i16
                } else {
                    i16::MIN + (i % 7) as i16
                };
            }
            let mut indices = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
            indices.extend([3, 0, 2]);
            let mut expected = initial;
            for row in [3, 0, 2] {
                for (i, x) in expected.iter_mut().enumerate() {
                    *x = x.wrapping_add(i16::from(ft.threat_weights[row * width + i]));
                }
            }
            let mut actual = Aligned(initial);
            ft.apply_threat_rows::<true>(&mut actual.0, &indices);
            assert_eq!(actual.0, expected);
            ft.apply_threat_rows::<false>(&mut actual.0, &indices);
            assert_eq!(actual.0, initial);
        }
        check::<256>();
        check::<96>();
    }

    fn check_fused_from_source_wrapping_reference<const PAIRS: usize>() {
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x512f_7a16);
        let mut ft = make_test_transformer();
        for case in 0..16 {
            for row in 0..(PAIRS * 2) {
                let weights = &mut ft.weights.make_mut()[row * TEST_L1..(row + 1) * TEST_L1];
                for weight in weights.iter_mut() {
                    *weight = rng.random();
                }
                // 減算・加算の両方で MIN/MAX 境界を必ず跨ぐ。
                weights[0] = 1;
                weights[1] = -1;
            }
            let mut source = Aligned([0i16; TEST_L1]);
            for value in &mut source.0 {
                *value = rng.random();
            }
            source.0[0] = i16::MIN;
            source.0[1] = i16::MAX;
            let original = source;
            let mut expected = Aligned([0i16; TEST_L1]);
            expected.0.copy_from_slice(&source.0);
            for pair in 0..PAIRS {
                let sub = ft.unpacked_for_tests().weight_row(pair * 2);
                let add = ft.unpacked_for_tests().weight_row(pair * 2 + 1);
                let mut sub_wrapped = false;
                let mut add_wrapped = false;
                for (i, value) in expected.0.iter_mut().enumerate() {
                    sub_wrapped |= value.checked_sub(sub[i]).is_none();
                    *value = value.wrapping_sub(sub[i]);
                    add_wrapped |= value.checked_add(add[i]).is_none();
                    *value = value.wrapping_add(add[i]);
                }
                assert!(sub_wrapped && add_wrapped);
            }

            let mut actual = Aligned([0x5a5ai16; TEST_L1]);
            match PAIRS {
                1 => ft.unpacked_for_tests().apply_sub_add_fused_from_source(
                    &source.0,
                    &mut actual.0,
                    0,
                    1,
                ),
                2 => ft.unpacked_for_tests().apply_double_sub_add_fused_from_source(
                    &source.0,
                    &mut actual.0,
                    0,
                    1,
                    2,
                    3,
                ),
                _ => unreachable!(),
            }
            assert_eq!(actual.0, expected.0, "case={case}, pairs={PAIRS}");
            assert_eq!(source.0, original.0);
        }
    }

    #[test]
    fn test_apply_sub_add_fused_from_source_matches_wrapping_reference() {
        check_fused_from_source_wrapping_reference::<1>();
    }

    #[test]
    fn test_apply_double_sub_add_fused_from_source_matches_wrapping_reference() {
        check_fused_from_source_wrapping_reference::<2>();
    }

    #[cfg(not(feature = "nnue-effect-bucket"))]
    fn fill_weight_row(ft: &mut TestFt, index: usize, seed: i16) {
        let start = index * TEST_L1;
        for (i, slot) in ft.weights.make_mut()[start..start + TEST_L1].iter_mut().enumerate() {
            *slot = seed.wrapping_add((i % 29) as i16);
        }
    }

    #[cfg(not(feature = "nnue-effect-bucket"))]
    fn apply_generic(
        ft: &TestFt,
        accumulation: &mut [i16; TEST_L1],
        dirty_piece: &DirtyPiece,
        perspective: Color,
        king_sq: Square,
    ) {
        let mut removed = IndexList::new();
        let mut added = IndexList::new();
        append_changed_indices::<TestSpec>(
            dirty_piece,
            perspective,
            king_sq,
            &mut removed,
            &mut added,
        );
        for index in removed.iter() {
            ft.unpacked_for_tests().sub_weights(accumulation, index);
        }
        for index in added.iter() {
            ft.unpacked_for_tests().add_weights(accumulation, index);
        }
    }

    #[cfg(not(feature = "nnue-effect-bucket"))]
    impl FeatureTransformerLayerStacks<TEST_L1, TestSpec> {
        fn check_weight_changes_to_two(
            &self,
            cache: &mut [i16; TEST_L1],
            removed: &IndexList<{ PieceNumber::NB }>,
            added: &IndexList<{ PieceNumber::NB }>,
        ) {
            let mut output = [0; TEST_L1];
            super::super::finny::apply_weight_changes_to_two::<TEST_L1>(
                cache,
                None,
                &mut output,
                self.unpacked_for_tests().rows,
                removed,
                added,
            );
            assert_eq!(*cache, output);
        }
    }

    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_check_weight_changes_to_two_matches_sequential_with_wrapping() {
        let mut ft = make_test_transformer();
        for (index, seed) in [0usize, 1, 2, 3].into_iter().zip([31i16, -47, 83, -109]) {
            fill_weight_row(&mut ft, index, seed);
        }

        let mut removed = IndexList::<{ PieceNumber::NB }>::new();
        let mut added = IndexList::<{ PieceNumber::NB }>::new();
        assert!(removed.push(0));
        assert!(removed.push(1));
        assert!(added.push(2));
        assert!(added.push(3));

        let mut sequential = Aligned([0i16; TEST_L1]);
        for (i, value) in sequential.0.iter_mut().enumerate() {
            *value = if i % 2 == 0 {
                i16::MAX.wrapping_sub((i % 97) as i16)
            } else {
                i16::MIN.wrapping_add((i % 89) as i16)
            };
        }
        let mut tiled = Aligned(sequential.0);

        for index in removed.iter() {
            ft.unpacked_for_tests().sub_weights(&mut sequential.0, index);
        }
        for index in added.iter() {
            ft.unpacked_for_tests().add_weights(&mut sequential.0, index);
        }
        ft.check_weight_changes_to_two(&mut tiled.0, &removed, &added);

        assert_eq!(sequential.0, tiled.0);
    }

    /// removed のみ / added のみの片側ケースが per-index 適用と一致すること。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_check_weight_changes_to_two_one_sided_matches_sequential() {
        let mut ft = make_test_transformer();
        for (index, seed) in [0usize, 1, 2].into_iter().zip([13i16, -71, 127]) {
            fill_weight_row(&mut ft, index, seed);
        }

        let mut init = Aligned([0i16; TEST_L1]);
        for (i, value) in init.0.iter_mut().enumerate() {
            *value = ((i * 5) % 251) as i16 - 125;
        }

        // removed のみ
        {
            let mut removed = IndexList::<{ PieceNumber::NB }>::new();
            let added = IndexList::<{ PieceNumber::NB }>::new();
            assert!(removed.push(0));
            assert!(removed.push(2));

            let mut sequential = Aligned(init.0);
            let mut tiled = Aligned(init.0);
            for index in removed.iter() {
                ft.unpacked_for_tests().sub_weights(&mut sequential.0, index);
            }
            ft.check_weight_changes_to_two(&mut tiled.0, &removed, &added);
            assert_eq!(sequential.0, tiled.0);
        }

        // added のみ
        {
            let removed = IndexList::<{ PieceNumber::NB }>::new();
            let mut added = IndexList::<{ PieceNumber::NB }>::new();
            assert!(added.push(1));

            let mut sequential = Aligned(init.0);
            let mut tiled = Aligned(init.0);
            for index in added.iter() {
                ft.unpacked_for_tests().add_weights(&mut sequential.0, index);
            }
            ft.check_weight_changes_to_two(&mut tiled.0, &removed, &added);
            assert_eq!(sequential.0, tiled.0);
        }
    }

    /// removed/added を両方とも容量上限 (`PieceNumber::NB` = 40) まで詰めた
    /// 最大ケースが per-index 適用と一致すること。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_check_weight_changes_to_two_full_capacity_matches_sequential() {
        let mut ft = make_test_transformer();
        for index in 0..(2 * PieceNumber::NB) {
            fill_weight_row(&mut ft, index, (index as i16).wrapping_mul(37).wrapping_sub(61));
        }

        let mut removed = IndexList::<{ PieceNumber::NB }>::new();
        let mut added = IndexList::<{ PieceNumber::NB }>::new();
        for index in 0..PieceNumber::NB {
            assert!(removed.push(index));
            assert!(added.push(PieceNumber::NB + index));
        }
        assert_eq!(removed.iter().len(), PieceNumber::NB, "removed must be at capacity");
        assert_eq!(added.iter().len(), PieceNumber::NB, "added must be at capacity");

        let mut sequential = Aligned([0i16; TEST_L1]);
        for (i, value) in sequential.0.iter_mut().enumerate() {
            *value = ((i * 11) % 199) as i16 - 99;
        }
        let mut tiled = Aligned(sequential.0);

        for index in removed.iter() {
            ft.unpacked_for_tests().sub_weights(&mut sequential.0, index);
        }
        for index in added.iter() {
            ft.unpacked_for_tests().add_weights(&mut sequential.0, index);
        }
        ft.check_weight_changes_to_two(&mut tiled.0, &removed, &added);

        assert_eq!(sequential.0, tiled.0);
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // fast-diff test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_try_apply_dirty_piece_fast_matches_generic_single_move() {
        let king_sq = Square::new(File::File5, Rank::Rank9);
        let mut ft = make_test_transformer();
        let mut dirty_piece = DirtyPiece::new();
        dirty_piece.dirty_num = 1;
        dirty_piece.piece_no[0] = PieceNumber(0);
        dirty_piece.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File7, Rank::Rank7),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File7, Rank::Rank6),
            ),
        };

        let old_index = feature_index_from_bona_piece::<TestSpec>(
            dirty_piece.changed_piece[0].old_piece.fb,
            Color::Black,
            king_sq,
        );
        let new_index = feature_index_from_bona_piece::<TestSpec>(
            dirty_piece.changed_piece[0].new_piece.fb,
            Color::Black,
            king_sq,
        );
        fill_weight_row(&mut ft, old_index, 11);
        fill_weight_row(&mut ft, new_index, 37);

        let mut source = Aligned([0i16; TEST_L1]);
        for (i, slot) in source.0.iter_mut().enumerate() {
            *slot = match i % 3 {
                0 => i16::MIN.wrapping_add(i as i16),
                1 => i16::MAX.wrapping_sub(i as i16),
                _ => (i as i16).wrapping_mul(97),
            };
        }
        let mut generic = source;
        let mut fast = source;
        let mut from_source = Aligned([123i16; TEST_L1]);
        apply_generic(&ft, &mut generic.0, &dirty_piece, Color::Black, king_sq);
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast(
            &mut fast.0,
            &dirty_piece,
            Color::Black,
            king_sq
        ));
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast_from_source(
            &source.0,
            &mut from_source.0,
            &dirty_piece,
            Color::Black,
            king_sq,
        ));
        assert_eq!(generic.0, fast.0);
        assert_eq!(generic.0, from_source.0);
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // fast-diff test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_try_apply_dirty_piece_fast_matches_generic_capture() {
        let king_sq = Square::new(File::File5, Rank::Rank9);
        let mut ft = make_test_transformer();
        let mut dirty_piece = DirtyPiece::new();
        dirty_piece.dirty_num = 2;
        dirty_piece.piece_no[0] = PieceNumber(0);
        dirty_piece.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File2, Rank::Rank4),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File2, Rank::Rank3),
            ),
        };
        dirty_piece.piece_no[1] = PieceNumber(1);
        dirty_piece.changed_piece[1] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::W_PAWN,
                Square::new(File::File2, Rank::Rank3),
            ),
            new_piece: ExtBonaPiece::from_hand(Color::Black, PieceType::Pawn, 1),
        };

        let indices = [
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[0].old_piece.fb,
                Color::Black,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[0].new_piece.fb,
                Color::Black,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[1].old_piece.fb,
                Color::Black,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[1].new_piece.fb,
                Color::Black,
                king_sq,
            ),
        ];
        for (seed, &index) in [13i16, 29, 43, 71].iter().zip(indices.iter()) {
            fill_weight_row(&mut ft, index, *seed);
        }

        let mut source = Aligned([0i16; TEST_L1]);
        for (i, slot) in source.0.iter_mut().enumerate() {
            *slot = match i % 3 {
                0 => i16::MIN.wrapping_add((i * 3) as i16),
                1 => i16::MAX.wrapping_sub((i * 5) as i16),
                _ => (i as i16).wrapping_mul(-113),
            };
        }
        let mut generic = source;
        let mut fast = source;
        let mut from_source = Aligned([-321i16; TEST_L1]);
        apply_generic(&ft, &mut generic.0, &dirty_piece, Color::Black, king_sq);
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast(
            &mut fast.0,
            &dirty_piece,
            Color::Black,
            king_sq
        ));
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast_from_source(
            &source.0,
            &mut from_source.0,
            &dirty_piece,
            Color::Black,
            king_sq,
        ));
        assert_eq!(generic.0, fast.0);
        assert_eq!(generic.0, from_source.0);
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_try_apply_dirty_piece_fast_matches_generic_single_move_white() {
        // 後手視点: fw / king_sq.inverse() の分岐をカバー
        let king_sq = Square::new(File::File5, Rank::Rank1);
        let mut ft = make_test_transformer();
        let mut dirty_piece = DirtyPiece::new();
        dirty_piece.dirty_num = 1;
        dirty_piece.piece_no[0] = PieceNumber(0);
        dirty_piece.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::W_PAWN,
                Square::new(File::File3, Rank::Rank3),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::W_PAWN,
                Square::new(File::File3, Rank::Rank4),
            ),
        };

        let old_index = feature_index_from_bona_piece::<TestSpec>(
            dirty_piece.changed_piece[0].old_piece.fw,
            Color::White,
            king_sq,
        );
        let new_index = feature_index_from_bona_piece::<TestSpec>(
            dirty_piece.changed_piece[0].new_piece.fw,
            Color::White,
            king_sq,
        );
        fill_weight_row(&mut ft, old_index, 19);
        fill_weight_row(&mut ft, new_index, 53);

        let mut generic = Aligned([5i16; TEST_L1]);
        let mut fast = Aligned([5i16; TEST_L1]);
        apply_generic(&ft, &mut generic.0, &dirty_piece, Color::White, king_sq);
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast(
            &mut fast.0,
            &dirty_piece,
            Color::White,
            king_sq
        ));
        assert_eq!(generic.0, fast.0);
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn test_try_apply_dirty_piece_fast_matches_generic_capture_white() {
        // 後手視点: dirty_num==2 の fw 分岐をカバー
        // 後手の角が先手の歩を取る想定
        let king_sq = Square::new(File::File5, Rank::Rank1);
        let mut ft = make_test_transformer();
        let mut dirty_piece = DirtyPiece::new();
        dirty_piece.dirty_num = 2;
        dirty_piece.piece_no[0] = PieceNumber(0);
        dirty_piece.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::W_BISHOP,
                Square::new(File::File8, Rank::Rank2),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::W_BISHOP,
                Square::new(File::File3, Rank::Rank7),
            ),
        };
        dirty_piece.piece_no[1] = PieceNumber(1);
        dirty_piece.changed_piece[1] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File3, Rank::Rank7),
            ),
            new_piece: ExtBonaPiece::from_hand(Color::White, PieceType::Pawn, 1),
        };

        let indices = [
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[0].old_piece.fw,
                Color::White,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[0].new_piece.fw,
                Color::White,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[1].old_piece.fw,
                Color::White,
                king_sq,
            ),
            feature_index_from_bona_piece::<TestSpec>(
                dirty_piece.changed_piece[1].new_piece.fw,
                Color::White,
                king_sq,
            ),
        ];
        for (seed, &index) in [17i16, 31, 47, 67].iter().zip(indices.iter()) {
            fill_weight_row(&mut ft, index, *seed);
        }

        let mut generic = Aligned([7i16; TEST_L1]);
        let mut fast = Aligned([7i16; TEST_L1]);
        apply_generic(&ft, &mut generic.0, &dirty_piece, Color::White, king_sq);
        assert!(ft.unpacked_for_tests().try_apply_dirty_piece_fast(
            &mut fast.0,
            &dirty_piece,
            Color::White,
            king_sq
        ));
        assert_eq!(generic.0, fast.0);
    }

    #[test]
    fn test_try_apply_dirty_piece_fast_returns_false_for_hand_only_change() {
        let king_sq = Square::new(File::File5, Rank::Rank9);
        let ft = make_test_transformer();
        let mut dirty_piece = DirtyPiece::new();
        dirty_piece.dirty_num = 1;
        dirty_piece.piece_no[0] = PieceNumber(0);
        dirty_piece.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::ZERO,
            new_piece: ExtBonaPiece::from_hand(Color::Black, PieceType::Pawn, 1),
        };

        let mut accumulation = Aligned([0i16; TEST_L1]);
        assert!(!ft.unpacked_for_tests().try_apply_dirty_piece_fast(
            &mut accumulation.0,
            &dirty_piece,
            Color::Black,
            king_sq,
        ));
    }

    // =========================================================================
    // PSQT テスト
    // =========================================================================

    #[cfg(feature = "nnue-psqt")]
    fn make_test_transformer_with_psqt() -> TestFt {
        let n = DEFAULT_NUM_BUCKETS; // legacy デフォルトの 9 で test
        let psqt_weight_count = TestSpec::DIMENSIONS * n;
        let mut psqt_weights = AlignedBox::new_zeroed(psqt_weight_count);
        for feat in 0..TestSpec::DIMENSIONS {
            for bucket in 0..n {
                psqt_weights[feat * n + bucket] =
                    (feat as i32 * 7 + bucket as i32 * 3) % 1000 - 500;
            }
        }

        let mut psqt_biases = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        for (i, b) in psqt_biases[..n].iter_mut().enumerate() {
            *b = (i as i32 + 1) * 10; // [10, 20, ..., 90]
        }

        FeatureTransformerLayerStacks::<TEST_L1, TestSpec> {
            biases: Aligned([0; TEST_L1]),
            weights: AlignedBox::new_zeroed(TestSpec::DIMENSIONS * TEST_L1).into(),
            psqt_biases,
            psqt_num_buckets: n,
            psqt_weights: psqt_weights.into(),
            has_psqt: true,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        }
    }

    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn psqt_updates_wide_buckets_and_preserves_unused_lanes() {
        let weights: [i32; MAX_LAYER_STACK_PSQT_BUCKETS] = std::array::from_fn(|i| i as i32 + 1);
        for n in [0, 1, 8, 9, 16, 17, 24, 31, 32] {
            let mut accum = [100; MAX_LAYER_STACK_PSQT_BUCKETS];
            let input = weights[..n].to_vec().into_boxed_slice();
            psqt_add_or_sub::<true>(&mut accum, input.as_ptr(), n);
            assert_eq!(accum, std::array::from_fn(|i| 100 + if i < n { weights[i] } else { 0 }));
            psqt_add_or_sub::<false>(&mut accum, input.as_ptr(), n);
            assert_eq!(accum, [100; MAX_LAYER_STACK_PSQT_BUCKETS]);
        }
    }

    /// refresh_psqt と add/sub_psqt_weights による差分更新が一致することを確認
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_refresh_matches_incremental() {
        let ft = make_test_transformer_with_psqt();

        // 初期特徴量: [100, 200, 300]
        let mut active_initial = IndexList::new();
        let _ = active_initial.push(100);
        let _ = active_initial.push(200);
        let _ = active_initial.push(300);

        // フル計算
        let mut full_acc = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        ft.refresh_psqt(&active_initial, &mut full_acc);

        // 差分: 200 を削除、400 を追加 → [100, 300, 400]
        let mut incr_acc = full_acc;
        ft.sub_psqt_weights(&mut incr_acc, 200);
        ft.add_psqt_weights(&mut incr_acc, 400);

        // フル計算（[100, 300, 400]）
        let mut active_updated = IndexList::new();
        let _ = active_updated.push(100);
        let _ = active_updated.push(300);
        let _ = active_updated.push(400);
        let mut full_updated = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        ft.refresh_psqt(&active_updated, &mut full_updated);

        assert_eq!(incr_acc, full_updated, "差分更新とフル計算の結果が不一致");
    }

    /// PSQT 有効モデルで既知の入力に対して期待値を確認
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_known_values() {
        let ft = make_test_transformer_with_psqt();

        let mut active = IndexList::new();
        let _ = active.push(0);
        let _ = active.push(1);

        let mut acc = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        ft.refresh_psqt(&active, &mut acc);

        // feat=0: (0*7 + b*3) % 1000 - 500 = b*3 - 500
        // feat=1: (1*7 + b*3) % 1000 - 500 = 7 + b*3 - 500
        // bias + feat0 + feat1
        let n = ft.psqt_num_buckets;
        for (bucket, val) in acc[..n].iter().enumerate() {
            let b = bucket as i32;
            let bias = (b + 1) * 10; // [10, 20, ..., 90]
            let w0 = b * 3 - 500;
            let w1 = 7 + b * 3 - 500;
            let expected = bias + w0 + w1;
            assert_eq!(*val, expected, "bucket {bucket}: expected {expected}, got {val}");
        }
        // 未使用 bucket は 0 のまま
        for val in acc[n..].iter() {
            assert_eq!(*val, 0, "unused buckets should remain zero");
        }
    }

    // =========================================================================
    // 5 FT smoke tests
    // =========================================================================

    use crate::nnue::ls_feature_spec::LsFeatureSpec;
    #[cfg(not(feature = "nnue-effect-bucket"))]
    use crate::nnue::ls_feature_spec::{
        HalfKaHmSplitSpec, HalfKaMergedSpec, HalfKaSplitSpec, HalfKpSpec,
    };
    use crate::position::{Position, SFEN_HIRATE};

    fn refresh_biases_for_spec<FT: LsFeatureSpec>() {
        let weights = AlignedBox::<i16>::new_zeroed(FT::DIMENSIONS * TEST_L1);
        let ft = FeatureTransformerLayerStacks::<TEST_L1, FT> {
            biases: Aligned([7; TEST_L1]),
            weights: weights.into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        };
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut acc = AccumulatorLayerStacks::<TEST_L1>::new();
        ft.refresh_accumulator(&pos, &mut acc);
        assert!(acc.computed_accumulation);
        for v in acc.get(0).iter().chain(acc.get(1).iter()) {
            assert_eq!(*v, 7);
        }
    }

    #[test]
    fn refresh_biases_halfka_hm_merged() {
        refresh_biases_for_spec::<HalfKaHmMergedSpec>();
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn refresh_biases_halfka_hm_split() {
        refresh_biases_for_spec::<HalfKaHmSplitSpec>();
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn refresh_biases_halfka_merged() {
        refresh_biases_for_spec::<HalfKaMergedSpec>();
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn refresh_biases_halfka_split() {
        refresh_biases_for_spec::<HalfKaSplitSpec>();
    }

    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // refresh smoke test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn refresh_biases_halfkp() {
        refresh_biases_for_spec::<HalfKpSpec>();
    }

    /// HalfKp で `refresh_accumulator` (slow path) と `refresh_accumulator_with_cache`
    /// (fast cache path、玉スロット ZERO マスク経由) の accumulation が
    /// 非ゼロ weights 下で bit 一致することを保証する。
    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // cache refresh test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn refresh_with_cache_halfkp_matches_slow_path() {
        let mut weights = AlignedBox::<i16>::new_zeroed(HalfKpSpec::DIMENSIONS * TEST_L1);
        for (i, slot) in weights.iter_mut().enumerate() {
            *slot = (((i as u32).wrapping_mul(2_654_435_761) >> 16) as i16) % 127 - 63;
        }
        let mut biases = Aligned([0i16; TEST_L1]);
        for (i, b) in biases.0.iter_mut().enumerate() {
            *b = ((i as i16) % 17) - 8;
        }

        let make_ft = || FeatureTransformerLayerStacks::<TEST_L1, HalfKpSpec> {
            biases,
            weights: weights.clone().into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        };
        let ft_slow = make_ft();
        let ft_cache = make_ft();

        let sfens = [
            "+B1sg1gsnl/2+N2k1b1/pP2pp2p/2p3p2/9/2PpP4/P1+p2PP1P/7R1/LN1GKGSNL w RLs3p 32",
            "+B1sg1gsnl/2+N4b1/pP2ppk1p/2p3p2/9/2PpP4/P1+p2PP1P/7R1/LN1GKGSNL w RLs3p 32",
        ];

        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();

        for (idx, sfen) in sfens.iter().enumerate() {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();

            let mut acc_slow = AccumulatorLayerStacks::<TEST_L1>::new();
            ft_slow.refresh_accumulator(&pos, &mut acc_slow);

            let mut acc_cache = AccumulatorLayerStacks::<TEST_L1>::new();
            ft_cache.refresh_accumulator_with_cache(&pos, &mut acc_cache, &mut cache);

            for p in 0..2 {
                let slow = acc_slow.get(p);
                let fast = acc_cache.get(p);
                for (j, (s, f)) in slow.iter().zip(fast.iter()).enumerate() {
                    assert_eq!(s, f, "sfen #{idx} perspective {p} slot {j}: slow={s} cache={f}");
                }
            }
        }
    }

    /// HalfKp の `try_apply_dirty_piece_fast` が玉 BonaPiece (`>= FE_END`) を含む
    /// `DirtyPiece` を受け取ったとき `false` を返して slow path にフォールバック
    /// することを直接検証する。
    // effect bucket build は `EffectBucket=` token 付き arch を要求するため、非 EffectBucket
    // fast-diff test は対象外。
    #[cfg(not(feature = "nnue-effect-bucket"))]
    #[test]
    fn try_apply_dirty_piece_fast_halfkp_rejects_king_bp() {
        let weights = AlignedBox::<i16>::new_zeroed(HalfKpSpec::DIMENSIONS * TEST_L1);
        let ft = FeatureTransformerLayerStacks::<TEST_L1, HalfKpSpec> {
            biases: Aligned([0; TEST_L1]),
            weights: weights.into(),
            #[cfg(feature = "nnue-psqt")]
            psqt_biases: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            #[cfg(feature = "nnue-psqt")]
            psqt_num_buckets: 0,
            #[cfg(feature = "nnue-psqt")]
            psqt_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-psqt")]
            has_psqt: false,
            #[cfg(feature = "king-features")]
            has_pins: false,
            #[cfg(feature = "nnue-threat")]
            threat_weights: AlignedBox::new_zeroed(0).into(),
            #[cfg(feature = "nnue-threat")]
            has_threat: false,
            #[cfg(feature = "threat-refresh")]
            threat_defended: false,
            #[cfg(feature = "threat-refresh")]
            refresh_threat: false,
            _ft: PhantomData,
        };

        let king_sq = Square::new(File::File5, Rank::Rank9);
        let mut acc = Aligned([0i16; TEST_L1]);

        let mut dp_king_move = DirtyPiece::new();
        dp_king_move.dirty_num = 1;
        dp_king_move.piece_no[0] = PieceNumber(PieceNumber::KING + 1);
        dp_king_move.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::W_KING,
                Square::new(File::File5, Rank::Rank1),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::W_KING,
                Square::new(File::File4, Rank::Rank1),
            ),
        };
        assert!(
            !ft.unpacked_for_tests().try_apply_dirty_piece_fast(
                &mut acc.0,
                &dp_king_move,
                Color::Black,
                king_sq
            ),
            "HalfKp fast path must reject king BonaPiece move"
        );

        let mut dp_pawn = DirtyPiece::new();
        dp_pawn.dirty_num = 1;
        dp_pawn.piece_no[0] = PieceNumber(0);
        dp_pawn.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File7, Rank::Rank7),
            ),
            new_piece: ExtBonaPiece::from_board(
                Piece::B_PAWN,
                Square::new(File::File7, Rank::Rank6),
            ),
        };
        assert!(
            ft.unpacked_for_tests().try_apply_dirty_piece_fast(
                &mut acc.0,
                &dp_pawn,
                Color::Black,
                king_sq
            ),
            "HalfKp fast path must accept non-king BonaPiece move"
        );
    }
}
