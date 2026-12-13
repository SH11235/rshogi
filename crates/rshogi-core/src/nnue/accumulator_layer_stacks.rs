//! AccumulatorLayerStacks - LayerStacksアーキテクチャ用アキュムレータ
//!
//! LayerStacks の Feature Transformer は各視点で L1 次元を出力する。
//! L1 は const generics で 1536 / 768 等を切り替え可能。
//! 既存の Accumulator（256次元、HalfKP用）とは別に管理する。

use super::accumulator::{DirtyPiece, IndexList, MAX_PATH_LENGTH};
use super::bona_piece::BonaPiece;
#[cfg(feature = "nnue-psqt")]
use super::constants::MAX_LAYER_STACK_PSQT_BUCKETS;
#[cfg(ls_dense_concat_large)]
use super::dense_concat::DENSE_CONCAT_FT;
use super::piece_list::PieceNumber;
use crate::types::{Color, MAX_PLY, Square};

use super::finny::collect_piece_list_diff;
#[cfg(test)]
use super::finny::piece_list_diff_mask;
use super::piece_weights::{PieceWeight, refresh_with_diff};

/// LayerStacks用アキュムレータ（L1次元）
#[repr(C, align(64))]
#[derive(Clone)]
pub struct AccumulatorLayerStacks<const L1: usize> {
    /// 各視点の累積値 `[perspective][dimension]`
    /// perspective: 0 = Black, 1 = White
    pub accumulation: [[i16; L1]; 2],

    /// Threat アキュムレータ `[perspective][dimension]`
    /// Threat weights (i8) の累積値。評価時に piece accumulation と加算して SCReLU に入力する。
    #[cfg(feature = "nnue-threat")]
    pub threat_accumulation: [super::threat_width::ThreatAccumulation<L1>; 2],

    /// PSQT アキュムレータ `[perspective][bucket]`
    /// 各駒の PSQT 重みを視点ごとに累積する。
    #[cfg(feature = "nnue-psqt")]
    pub psqt_accumulation: [[i32; MAX_LAYER_STACK_PSQT_BUCKETS]; 2],

    /// 計算済みフラグ
    pub computed_accumulation: bool,

    /// 子の局面から逆向きの差分で Threat アキュムレータを埋めた (駒の側は埋めていない)。
    #[cfg(feature = "nnue-threat")]
    pub(crate) threat_only: bool,

    /// 子の局面が Threat を作り直したことがある。
    #[cfg(feature = "nnue-threat")]
    pub(crate) threat_wanted: bool,

    /// スコア計算済みフラグ（差分更新時にリセット）
    pub computed_score: bool,
}

impl<const L1: usize> AccumulatorLayerStacks<L1> {
    /// 新規作成
    pub fn new() -> Self {
        Self {
            accumulation: [[0; L1]; 2],
            #[cfg(feature = "nnue-threat")]
            threat_accumulation: [super::threat_width::zero::<L1>(); 2],
            #[cfg(feature = "nnue-psqt")]
            psqt_accumulation: [[0; MAX_LAYER_STACK_PSQT_BUCKETS]; 2],
            computed_accumulation: false,
            #[cfg(feature = "nnue-threat")]
            threat_only: false,
            #[cfg(feature = "nnue-threat")]
            threat_wanted: false,
            computed_score: false,
        }
    }

    /// 指定視点の累積値を取得。
    ///
    /// # Panics
    /// `perspective` が0（先手）・1（後手）以外の場合。
    #[inline]
    pub fn get(&self, perspective: usize) -> &[i16; L1] {
        &self.accumulation[perspective]
    }

    /// 指定視点の累積値を取得（可変）。
    ///
    /// # Panics
    /// `perspective` が0（先手）・1（後手）以外の場合。
    #[inline]
    pub fn get_mut(&mut self, perspective: usize) -> &mut [i16; L1] {
        &mut self.accumulation[perspective]
    }

    /// 指定視点の Threat 累積値を取得。
    ///
    /// # Panics
    /// `perspective` が0（先手）・1（後手）以外の場合。
    #[cfg(feature = "nnue-threat")]
    #[inline]
    pub fn get_threat(&self, perspective: usize) -> &super::threat_width::ThreatAccumulation<L1> {
        &self.threat_accumulation[perspective]
    }

    /// 指定視点の Threat 累積値を取得（可変）。
    ///
    /// # Panics
    /// `perspective` が0（先手）・1（後手）以外の場合。
    #[cfg(feature = "nnue-threat")]
    #[inline]
    pub fn get_threat_mut(
        &mut self,
        perspective: usize,
    ) -> &mut super::threat_width::ThreatAccumulation<L1> {
        &mut self.threat_accumulation[perspective]
    }
}

impl<const L1: usize> Default for AccumulatorLayerStacks<L1> {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// AccumulatorCacheLayerStacks - Finny Tables（玉位置×視点キャッシュ）
// =============================================================================

/// AccumulatorCaches のキャッシュエントリ（Finny Tables、piece_list 差分）
///
/// 各玉位置×視点ごとに、最後に計算したアキュムレータ値と、その時点の
/// `PieceList` (perspective 固有の `piece_list_fb` / `piece_list_fw`) を保持。
/// refresh 時に現在の `PieceList` との slot-wise 比較で差分駒を抽出し、
/// 差分のみ add/sub でアキュムレータを更新することで、
/// `append_active_indices` + `sort_unstable` のオーバーヘッドを回避する。
///
/// `nnue-psqt` feature 有効時は PSQT アキュムレータも同時にキャッシュし、
/// 玉移動時の PSQT フル再計算（40 駒 × num_buckets bucket = 数百 i32 加算）を
/// slot 差分（通常 0〜数 slot）に置き換える。
#[repr(C, align(64))]
struct AccCacheEntry<const L1: usize> {
    /// キャッシュされたアキュムレータ値
    accumulation: [i16; L1],
    /// キャッシュされた PSQT アキュムレータ値
    ///
    /// `refresh_or_cache_with_psqt` の `add_psqt_fn` / `sub_psqt_fn` で
    /// main acc と同じ差分リストで更新される。
    ///
    /// メモリフットプリント: `nnue-psqt` 有効時、各エントリは
    /// `accumulation (2 × L1 bytes)` + `psqt_accumulation (4 × MAX_LAYER_STACK_PSQT_BUCKETS bytes)` +
    /// `piece_list (40 × 2 bytes)` + `valid (1 byte)` で構成され、64-byte
    /// 境界にアライメントされる。
    /// エントリ数は `Square::NUM = 81` × 2 視点。
    #[cfg(feature = "nnue-psqt")]
    psqt_accumulation: [i32; MAX_LAYER_STACK_PSQT_BUCKETS],
    /// キャッシュ時点の `PieceList`（perspective 固有の fb または fw 配列）
    ///
    /// `PieceNumber::NB = 40` 固定長。BonaPiece::ZERO は slot 未使用を表す。
    piece_list: [BonaPiece; PieceNumber::NB],
    /// 有効フラグ
    valid: bool,
}

impl<const L1: usize> AccCacheEntry<L1> {
    /// 無効な初期状態で作成
    fn new_invalid() -> Self {
        Self {
            accumulation: [0; L1],
            #[cfg(feature = "nnue-psqt")]
            psqt_accumulation: [0; MAX_LAYER_STACK_PSQT_BUCKETS],
            piece_list: [BonaPiece::ZERO; PieceNumber::NB],
            valid: false,
        }
    }
}

/// 玉位置×視点ごとのアキュムレータキャッシュ（Finny Tables）
///
/// 81マス × 2視点 = 162 エントリ。
/// 玉が移動して full refresh が必要な場合に、前回同じ玉位置で計算した
/// アキュムレータとの差分のみを適用することで高速化する。
pub struct AccumulatorCacheLayerStacks<const L1: usize> {
    /// [king_sq][perspective] のキャッシュエントリ
    entries: Box<[[AccCacheEntry<L1>; 2]; Square::NUM]>,
}

impl<const L1: usize> AccumulatorCacheLayerStacks<L1> {
    /// 新規作成（全エントリ無効）
    pub fn new() -> Self {
        // Box で確保（162 × エントリサイズはスタックに収まらないため）
        let entries: Vec<[AccCacheEntry<L1>; 2]> = (0..Square::NUM)
            .map(|_| [AccCacheEntry::new_invalid(), AccCacheEntry::new_invalid()])
            .collect();
        // SAFETY: Vec の長さが Square::NUM であることを保証
        let boxed: Box<[[AccCacheEntry<L1>; 2]]> = entries.into_boxed_slice();
        // SAFETY: Square::NUM == 81 なので配列サイズと一致する
        let ptr = Box::into_raw(boxed) as *mut [[AccCacheEntry<L1>; 2]; Square::NUM];
        let entries = unsafe { Box::from_raw(ptr) };
        Self { entries }
    }

    /// 全エントリを無効化
    pub fn invalidate(&mut self) {
        for sq_entries in self.entries.iter_mut() {
            for entry in sq_entries.iter_mut() {
                entry.valid = false;
            }
        }
    }

    /// bias/cache の tile を差分更新し、cache と探索 stack へ同時に書く。
    pub(super) fn refresh_or_cache<FI: Fn(BonaPiece) -> usize, W: PieceWeight>(
        &mut self,
        key: (Square, Color),
        piece_list: &[BonaPiece; PieceNumber::NB],
        biases: &[i16; L1],
        accumulation: &mut [i16; L1],
        weights: &[W],
        idx_fn: FI,
    ) {
        let entry = &mut self.entries[key.0.raw() as usize][key.1 as usize];
        let was_valid = entry.valid;
        // panic 時は、途中まで更新された cache を再利用しない。
        entry.valid = false;
        let mut removed = IndexList::new();
        let mut added = IndexList::new();
        if was_valid {
            crate::nnue::stats::count_cache_hit!();
            collect_piece_list_diff(
                &entry.piece_list,
                piece_list,
                idx_fn,
                &mut removed,
                &mut added,
            );
            crate::nnue::stats::count_refresh_diff!(removed.len() + added.len());
        } else {
            crate::nnue::stats::count_cache_miss!();
            added.extend(
                piece_list.iter().filter(|bp| **bp != BonaPiece::ZERO).map(|&bp| idx_fn(bp)),
            );
        }
        refresh_with_diff(
            &mut entry.accumulation,
            (!was_valid).then_some(biases),
            accumulation,
            weights,
            &removed,
            &added,
        );
        entry.piece_list.copy_from_slice(piece_list);
        entry.valid = true;
    }

    /// PSQT を含む cache と accumulator を同じ駒の差分で更新する。
    #[cfg(feature = "nnue-psqt")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn refresh_or_cache_with_psqt<FI, FAP, FSP, W: PieceWeight>(
        &mut self,
        key: (Square, Color),
        piece_list: &[BonaPiece; PieceNumber::NB],
        biases: &[i16; L1],
        psqt_biases: &[i32; MAX_LAYER_STACK_PSQT_BUCKETS],
        accumulation: &mut [i16; L1],
        psqt_acc: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS],
        weights: &[W],
        idx_fn: FI,
        add_psqt_fn: FAP,
        sub_psqt_fn: FSP,
    ) where
        FI: Fn(BonaPiece) -> usize,
        FAP: Fn(&mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], usize),
        FSP: Fn(&mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], usize),
    {
        let entry = &mut self.entries[key.0.raw() as usize][key.1 as usize];
        let was_valid = entry.valid;
        // panic 時は、main / PSQT の片方だけ更新された cache を再利用しない。
        entry.valid = false;
        let mut removed = IndexList::new();
        let mut added = IndexList::new();
        if was_valid {
            crate::nnue::stats::count_cache_hit!();
            collect_piece_list_diff(
                &entry.piece_list,
                piece_list,
                idx_fn,
                &mut removed,
                &mut added,
            );
            crate::nnue::stats::count_refresh_diff!(removed.len() + added.len());
            *psqt_acc = entry.psqt_accumulation;
        } else {
            crate::nnue::stats::count_cache_miss!();
            added.extend(
                piece_list.iter().filter(|bp| **bp != BonaPiece::ZERO).map(|&bp| idx_fn(bp)),
            );
            *psqt_acc = *psqt_biases;
        }
        refresh_with_diff(
            &mut entry.accumulation,
            (!was_valid).then_some(biases),
            accumulation,
            weights,
            &removed,
            &added,
        );
        for index in removed.iter() {
            sub_psqt_fn(psqt_acc, index);
        }
        for index in added.iter() {
            add_psqt_fn(psqt_acc, index);
        }
        entry.psqt_accumulation = *psqt_acc;
        entry.piece_list.copy_from_slice(piece_list);
        entry.valid = true;
    }
}

impl<const L1: usize> Default for AccumulatorCacheLayerStacks<L1> {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// DirtyPiece - 駒の変更情報（LayerStacks用、accumulator.rsから再エクスポート）
// =============================================================================

// DirtyPiece は accumulator.rs で定義済み

// =============================================================================
// StackEntryLayerStacks - スタックエントリ
// =============================================================================

/// スタックエントリ（LayerStacks用）
pub struct StackEntryLayerStacks<const L1: usize> {
    /// アキュムレータ
    pub accumulator: AccumulatorLayerStacks<L1>,
    /// 変更された駒の情報
    pub dirty_piece: DirtyPiece,
    /// 直前のエントリインデックス（差分計算用）
    pub previous: Option<usize>,
    /// Q16 の視点別部分和。f32 の差分キャッシュとは独立。
    #[cfg(feature = "layerstack-arch")]
    pub progress_q16: [i64; Color::NUM],
    /// 計算済み視点のビットマスク（bit 0: 先手、bit 1: 後手）。
    #[cfg(feature = "layerstack-arch")]
    pub progress_q16_valid: u8,
    /// progresskpabs の重み付き和（差分更新用）
    #[cfg(feature = "nnue-progress-diff")]
    pub progress_sum: f32,
    /// progress_sum 計算済みフラグ
    #[cfg(feature = "nnue-progress-diff")]
    pub computed_progress: bool,
}

impl<const L1: usize> StackEntryLayerStacks<L1> {
    pub fn new() -> Self {
        Self {
            accumulator: AccumulatorLayerStacks::new(),
            dirty_piece: DirtyPiece::default(),
            previous: None,
            #[cfg(feature = "layerstack-arch")]
            progress_q16: [0; Color::NUM],
            #[cfg(feature = "layerstack-arch")]
            progress_q16_valid: 0,
            #[cfg(feature = "nnue-progress-diff")]
            progress_sum: 0.0,
            #[cfg(feature = "nnue-progress-diff")]
            computed_progress: false,
        }
    }
}

impl<const L1: usize> Default for StackEntryLayerStacks<L1> {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// AccumulatorStackLayerStacks - スタック管理
// =============================================================================

/// アキュムレータスタック（LayerStacks用）
pub struct AccumulatorStackLayerStacks<const L1: usize> {
    /// スタックエントリ
    entries: Box<[StackEntryLayerStacks<L1>]>,
    /// 現在のインデックス
    current: usize,
    /// 探索開始時の係数を所有し、評価中のロック取得と Arc clone を避ける。
    #[cfg(feature = "layerstack-arch")]
    progress_q16_weights: Option<std::sync::Arc<[i32]>>,
    #[cfg(feature = "layerstack-arch")]
    progress_kpabs_weights: super::network::ProgressKpAbsWeights,
}

impl<const L1: usize> AccumulatorStackLayerStacks<L1> {
    const STACK_SIZE: usize = (MAX_PLY as usize) + 16;

    /// 新規作成
    pub fn new() -> Self {
        let entries: Vec<StackEntryLayerStacks<L1>> =
            (0..Self::STACK_SIZE).map(|_| StackEntryLayerStacks::new()).collect();

        Self {
            entries: entries.into_boxed_slice(),
            current: 0,
            #[cfg(feature = "layerstack-arch")]
            progress_q16_weights: super::progress_q16::snapshot_weights(),
            #[cfg(feature = "layerstack-arch")]
            progress_kpabs_weights: super::network::get_layer_stack_progress_kpabs_weights(),
        }
    }

    /// 現在のエントリを取得。
    #[inline]
    pub fn current(&self) -> &StackEntryLayerStacks<L1> {
        debug_assert!(self.current < self.entries.len());
        // SAFETY: entries と current は非公開で、entries の長さは構築後に変わらない。
        // new/reset は有効な 0 を設定し、push/pop は境界検査の成功後だけ current を更新する。
        unsafe { self.entries.get_unchecked(self.current) }
    }

    /// 現在のエントリを取得（可変）。
    #[inline]
    pub fn current_mut(&mut self) -> &mut StackEntryLayerStacks<L1> {
        debug_assert!(self.current < self.entries.len());
        // SAFETY: entries と current は非公開で、entries の長さは構築後に変わらない。
        // new/reset と検査済みの push/pop が current < entries.len() を維持する。
        // &mut self により、このエントリへの可変参照は排他的である。
        unsafe { self.entries.get_unchecked_mut(self.current) }
    }

    /// 現在のインデックスを取得
    #[inline]
    pub fn current_index(&self) -> usize {
        self.current
    }

    /// 指定インデックスのエントリを取得
    #[inline]
    pub(crate) fn entry_at(&self, index: usize) -> &StackEntryLayerStacks<L1> {
        &self.entries[index]
    }

    #[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
    #[inline]
    pub(crate) fn entry_at_mut(&mut self, index: usize) -> &mut StackEntryLayerStacks<L1> {
        &mut self.entries[index]
    }

    /// スタックをプッシュ。
    ///
    /// # Panics
    /// 容量上限の場合。current と既存エントリは変更しない。
    #[inline]
    pub fn push(&mut self) {
        let prev = self.current;
        let next = prev + 1;
        let entry = self.entries.get_mut(next).expect("accumulator stack capacity exceeded");
        entry.previous = Some(prev);
        entry.accumulator.computed_accumulation = false;
        #[cfg(feature = "nnue-threat")]
        {
            entry.accumulator.threat_only = false;
            entry.accumulator.threat_wanted = false;
        }
        entry.accumulator.computed_score = false;
        entry.dirty_piece = DirtyPiece::default();
        #[cfg(feature = "layerstack-arch")]
        {
            entry.progress_q16_valid = 0;
        }
        #[cfg(feature = "nnue-progress-diff")]
        {
            entry.computed_progress = false;
        }
        self.current = next;
    }

    /// スタックをポップ。
    ///
    /// # Panics
    /// ルートの場合。current は変更しない。
    #[inline]
    pub fn pop(&mut self) {
        self.current = self.current.checked_sub(1).expect("cannot pop accumulator root");
    }

    /// 前回と現在のアキュムレータを同時に取得（clone不要）
    ///
    /// `split_at_mut`を使用して、prev_idx の accumulator への不変参照と
    /// 現在の accumulator への可変参照を同時に返す。
    ///
    /// # Panics
    /// `prev_idx` が現在位置より前でない場合（ルートを含む）。
    #[inline]
    pub fn get_prev_and_current_accumulators(
        &mut self,
        prev_idx: usize,
    ) -> (&AccumulatorLayerStacks<L1>, &mut AccumulatorLayerStacks<L1>) {
        let cur_idx = self.current;
        assert!(prev_idx < cur_idx, "previous index must precede current index");
        let (left, right) = self.entries.split_at_mut(cur_idx);
        (&left[prev_idx].accumulator, &mut right[0].accumulator)
    }

    /// 手前のエントリ (可変) と現在のエントリの accumulator を取得
    #[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
    #[inline]
    pub(crate) fn get_prev_mut_and_current_accumulators(
        &mut self,
        prev_idx: usize,
    ) -> (&mut AccumulatorLayerStacks<L1>, &AccumulatorLayerStacks<L1>) {
        let cur_idx = self.current;
        assert!(prev_idx < cur_idx, "previous index must precede current index");
        let (left, right) = self.entries.split_at_mut(cur_idx);
        (&mut left[prev_idx].accumulator, &right[0].accumulator)
    }

    /// スタックをリセット
    #[inline]
    pub fn reset(&mut self) {
        self.current = 0;
        self.entries[0].accumulator.computed_accumulation = false;
        #[cfg(feature = "nnue-threat")]
        {
            self.entries[0].accumulator.threat_only = false;
            self.entries[0].accumulator.threat_wanted = false;
        }
        self.entries[0].accumulator.computed_score = false;
        self.entries[0].previous = None;
        #[cfg(feature = "layerstack-arch")]
        {
            self.entries[0].progress_q16_valid = 0;
            self.progress_q16_weights = super::progress_q16::snapshot_weights();
            self.progress_kpabs_weights = super::network::get_layer_stack_progress_kpabs_weights();
        }
        #[cfg(feature = "nnue-progress-diff")]
        {
            self.entries[0].computed_progress = false;
        }
    }

    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn progress_kpabs_weights(&self) -> &[f32] {
        &self.progress_kpabs_weights
    }

    /// Q16 の部分和を視点別に遅延更新し、同じ整数閾値で bucket を選ぶ。
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn ensure_progress_q16_bucket(
        &mut self,
        pos: &crate::position::Position,
        stored_buckets: usize,
    ) -> usize {
        use super::progress_q16::{
            compute_half, half_delta, progress_q16_sum_to_bucket, routing_bucket_count, weight_row,
        };
        const MAX_Q16_PATH: usize = 8;
        let count = routing_bucket_count(stored_buckets);
        if count == 1 {
            return 0;
        }
        let weights = self
            .progress_q16_weights
            .as_deref()
            .expect("LayerStacks Q16 coefficients are not configured");
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let mask = 1 << p;
            if self.entries[self.current].progress_q16_valid & mask != 0 {
                continue;
            }
            let row = weight_row(pos, perspective, weights);
            let mut path = [0; MAX_Q16_PATH];
            let mut length = 0;
            let mut index = self.current;
            let base = loop {
                let entry = &self.entries[index];
                if entry.progress_q16_valid & mask != 0 {
                    break Some(entry.progress_q16[p]);
                }
                if length == MAX_Q16_PATH || entry.dirty_piece.king_moved[p] {
                    break None;
                }
                let Some(previous) = entry.previous else {
                    break None;
                };
                if previous >= index {
                    break None;
                }
                path[length] = index;
                length += 1;
                index = previous;
            };
            if let Some(mut sum) = base {
                // この視点の玉位置は経路全体で同じ。途中の局面も再利用可能にする。
                for &index in path[..length].iter().rev() {
                    let entry = &mut self.entries[index];
                    sum += half_delta(&entry.dirty_piece, perspective, row);
                    entry.progress_q16[p] = sum;
                    entry.progress_q16_valid |= mask;
                }
            } else {
                let entry = &mut self.entries[self.current];
                entry.progress_q16[p] = compute_half(pos, perspective, row);
                entry.progress_q16_valid |= mask;
            }
        }
        progress_q16_sum_to_bucket(self.entries[self.current].progress_q16.iter().sum(), count)
    }

    /// 祖先を辿って使用可能なアキュムレータを探す
    ///
    /// ## 実装方針
    ///
    /// アキュムレータの差分更新における祖先探索には複数のアプローチがある:
    ///
    /// - **直前局面のみの方式**: 1手前のみをチェック（`max_depth=1`。シンプルだが差分更新機会を逃す）
    /// - **祖先探索方式**: スタックを遡って計算済み祖先を探し、各ステップで玉移動をチェック
    ///
    /// 本実装は祖先探索方式。遡及上限 `max_depth` は呼び出し側がモデル種別 (`has_threat`) と
    /// FT 幅で決めて渡す（理由は呼び出し側コメント参照）。各ステップで玉移動があれば即座に打ち切る。
    ///
    /// ## 戻り値
    ///
    /// `Some((計算済みエントリのインデックス, 経由する局面数))` - 玉移動がない範囲で
    /// 計算済み祖先が見つかった場合。`None` - 使用可能な祖先が見つからない場合、
    /// または public previous が範囲外・自己参照・前方参照の場合。
    pub fn find_usable_accumulator(&self, max_depth: usize) -> Option<(usize, usize)> {
        let current = &self.entries[self.current];

        // 現局面で玉が動いていたら差分更新不可
        if current.dirty_piece.king_moved[0] || current.dirty_piece.king_moved[1] {
            return None;
        }

        // 直前局面をチェック（depth=1から開始）
        let mut prev_idx = current.previous?;
        let mut depth = 1;
        let mut child_idx = self.current;

        loop {
            // previous は公開 field。範囲外・自己参照・前方参照を辿らない。
            if prev_idx >= child_idx {
                return None;
            }
            let prev = self.entries.get(prev_idx)?;

            // 計算済みなら成功
            if prev.accumulator.computed_accumulation {
                return Some((prev_idx, depth));
            }

            // 探索上限に達した
            if depth >= max_depth {
                return None;
            }

            // さらに前の局面へ（ルートに達したらNone）
            let next_prev_idx = prev.previous?;

            // 玉が動いていたら打ち切り（早期終了による最適化）
            if prev.dirty_piece.king_moved[0] || prev.dirty_piece.king_moved[1] {
                return None;
            }

            child_idx = prev_idx;
            prev_idx = next_prev_idx;
            depth += 1;
        }
    }

    /// 指定インデックスから現在位置までのパスを収集
    ///
    /// 戻り値:
    /// - Some(path): source_idx に到達できた場合、source側から適用する順のインデックス列
    /// - None: パスが途切れた場合、MAX_PATH_LENGTH 超過、または previous が祖先を指さない場合
    pub fn collect_path(&self, source_idx: usize) -> Option<IndexList<MAX_PATH_LENGTH>> {
        self.collect_path_internal(source_idx)
    }

    fn collect_path_internal(&self, source_idx: usize) -> Option<IndexList<MAX_PATH_LENGTH>> {
        let mut path = IndexList::new();
        let mut idx = self.current;

        while idx != source_idx {
            // パス長が上限を超えたら失敗
            if !path.push(idx) {
                return None;
            }
            match self.entries[idx].previous {
                Some(prev) if prev < idx => idx = prev,
                _ => return None,
            }
        }

        path.reverse();
        Some(path)
    }
}

impl<const L1: usize> Default for AccumulatorStackLayerStacks<L1> {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// LayerStacksAccStack - L1 サイズ dispatch enum
// =============================================================================

/// LayerStacks アキュムレータスタックの L1 サイズ dispatch enum
///
/// Cargo feature `layerstacks-1536x15x32` / `layerstacks-1536x31x32`
/// / `layerstacks-768x15x32` / `layerstacks-768x7x32` / `layerstacks-512x15x32` / `layerstacks-1024x15x32`
/// / `layerstacks-3072x15x32` で
/// 有効なバリアントが制御される。
pub enum LayerStacksAccStack {
    #[cfg(feature = "layerstacks-1536x15x32")]
    L1536x16x32(AccumulatorStackLayerStacks<1536>),
    #[cfg(feature = "layerstacks-1536x31x32")]
    L1536x32x32(AccumulatorStackLayerStacks<1536>),
    #[cfg(feature = "layerstacks-1024x15x32")]
    L1024x16x32(AccumulatorStackLayerStacks<1024>),
    #[cfg(feature = "layerstacks-3072x15x32")]
    L3072x16x32(AccumulatorStackLayerStacks<3072>),
    #[cfg(feature = "layerstacks-1024x15x64")]
    L1024x16x64(AccumulatorStackLayerStacks<1024>),
    #[cfg(feature = "layerstacks-2304x15x64")]
    L2304x16x64(AccumulatorStackLayerStacks<2304>),
    #[cfg(ls_dense_concat_large)]
    LargeDenseConcat(AccumulatorStackLayerStacks<DENSE_CONCAT_FT>),
    #[cfg(feature = "layerstacks-3072x15x64")]
    L3072x16x64(AccumulatorStackLayerStacks<3072>),
    #[cfg(feature = "layerstacks-1536x15x64")]
    L1536x16x64(AccumulatorStackLayerStacks<1536>),
    #[cfg(feature = "layerstacks-768x15x32")]
    L768x16x32(AccumulatorStackLayerStacks<768>),
    #[cfg(feature = "layerstacks-768x7x32")]
    L768x8x32(AccumulatorStackLayerStacks<768>),
    #[cfg(feature = "layerstacks-512x15x32")]
    L512x16x32(AccumulatorStackLayerStacks<512>),
}

/// LayerStacks dispatch match の網羅性を確保するマクロ
///
/// 全 feature が無効の場合（WASM ビルド等）は空 enum のためインスタンスが存在しないが、
/// コンパイルを通すために wildcard arm を生成する。
macro_rules! ls_match {
    ($val:expr, $pat:ident => $body:expr) => {
        match $val {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32($pat) => $body,
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32($pat) => $body,
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32($pat) => $body,
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64($pat) => $body,
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64($pat) => $body,
            #[cfg(ls_dense_concat_large)]
            Self::LargeDenseConcat($pat) => $body,
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64($pat) => $body,
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64($pat) => $body,
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    };
}

impl LayerStacksAccStack {
    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn progress_kpabs_weights(&self) -> &[f32] {
        ls_match!(self, s => s.progress_kpabs_weights())
    }

    #[cfg(feature = "layerstack-arch")]
    pub(crate) fn ensure_progress_q16_bucket(
        &mut self,
        pos: &crate::position::Position,
        stored_buckets: usize,
    ) -> usize {
        ls_match!(self, s => s.ensure_progress_q16_bucket(pos, stored_buckets))
    }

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
            #[cfg(ls_dense_concat_large)]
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
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    }

    /// アーキテクチャ寸法 (L1, L2, L3) を返す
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
            #[cfg(ls_dense_concat_large)]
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
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    }

    /// スタックをリセット
    #[inline]
    pub fn reset(&mut self) {
        ls_match!(self, s => s.reset());
    }

    /// do_move 時にスタックをプッシュ
    #[inline]
    pub fn push(&mut self) {
        ls_match!(self, s => s.push());
    }

    /// undo_move 時にスタックをポップ
    #[inline]
    pub fn pop(&mut self) {
        ls_match!(self, s => s.pop());
    }

    /// 現在のエントリの dirty_piece を設定
    #[cfg(feature = "layerstack-arch")]
    #[inline]
    pub fn set_current_dirty_piece(&mut self, dirty: DirtyPiece) {
        ls_match!(self, s => s.current_mut().dirty_piece = dirty);
    }
}

// =============================================================================
// LayerStacksAccCache - L1 サイズ dispatch enum
// =============================================================================

/// LayerStacks アキュムレータキャッシュの L1 サイズ dispatch enum
pub enum LayerStacksAccCache {
    #[cfg(feature = "layerstacks-1536x15x32")]
    L1536x16x32(AccumulatorCacheLayerStacks<1536>),
    #[cfg(feature = "layerstacks-1536x31x32")]
    L1536x32x32(AccumulatorCacheLayerStacks<1536>),
    #[cfg(feature = "layerstacks-1024x15x32")]
    L1024x16x32(AccumulatorCacheLayerStacks<1024>),
    #[cfg(feature = "layerstacks-3072x15x32")]
    L3072x16x32(AccumulatorCacheLayerStacks<3072>),
    #[cfg(feature = "layerstacks-1024x15x64")]
    L1024x16x64(AccumulatorCacheLayerStacks<1024>),
    #[cfg(feature = "layerstacks-2304x15x64")]
    L2304x16x64(AccumulatorCacheLayerStacks<2304>),
    #[cfg(ls_dense_concat_large)]
    LargeDenseConcat(AccumulatorCacheLayerStacks<DENSE_CONCAT_FT>),
    #[cfg(feature = "layerstacks-3072x15x64")]
    L3072x16x64(AccumulatorCacheLayerStacks<3072>),
    #[cfg(feature = "layerstacks-1536x15x64")]
    L1536x16x64(AccumulatorCacheLayerStacks<1536>),
    #[cfg(feature = "layerstacks-768x15x32")]
    L768x16x32(AccumulatorCacheLayerStacks<768>),
    #[cfg(feature = "layerstacks-768x7x32")]
    L768x8x32(AccumulatorCacheLayerStacks<768>),
    #[cfg(feature = "layerstacks-512x15x32")]
    L512x16x32(AccumulatorCacheLayerStacks<512>),
}

impl LayerStacksAccCache {
    /// この cache の L1 サイズを返す
    ///
    /// ネットワーク reload で L1 バリアントが変わったときに、旧 cache を
    /// 使い回してしまう事故を防ぐため、`prepare_search` 側で
    /// `network.l1_size()` と比較するために使う。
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
            #[cfg(ls_dense_concat_large)]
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
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    }

    /// アーキテクチャ寸法 (L1, L2, L3) を返す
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
            #[cfg(ls_dense_concat_large)]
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
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    }

    /// 全エントリを無効化
    pub fn invalidate(&mut self) {
        match self {
            #[cfg(feature = "layerstacks-1536x15x32")]
            Self::L1536x16x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-1536x31x32")]
            Self::L1536x32x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-768x15x32")]
            Self::L768x16x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-768x7x32")]
            Self::L768x8x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-512x15x32")]
            Self::L512x16x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-1024x15x32")]
            Self::L1024x16x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-3072x15x32")]
            Self::L3072x16x32(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-1024x15x64")]
            Self::L1024x16x64(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-2304x15x64")]
            Self::L2304x16x64(c) => c.invalidate(),
            #[cfg(ls_dense_concat_large)]
            Self::LargeDenseConcat(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-3072x15x64")]
            Self::L3072x16x64(c) => c.invalidate(),
            #[cfg(feature = "layerstacks-1536x15x64")]
            Self::L1536x16x64(c) => c.invalidate(),
            #[cfg(not(any(
                feature = "layerstacks-1536x15x32",
                feature = "layerstacks-1536x31x32",
                feature = "layerstacks-768x15x32",
                feature = "layerstacks-768x7x32",
                feature = "layerstacks-512x15x32",
                feature = "layerstacks-1024x15x32",
                feature = "layerstacks-3072x15x32",
                feature = "layerstacks-1024x15x64",
                ls_dense_concat_large,
                feature = "layerstacks-2304x15x64",
                feature = "layerstacks-3072x15x64",
                feature = "layerstacks-1536x15x64"
            )))]
            _ => unreachable!("no LayerStacks variant enabled"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nnue::constants::NNUE_PYTORCH_L1;
    use rand::{RngCore, SeedableRng};
    use rand_xoshiro::Xoshiro256PlusPlus;

    #[cfg(feature = "layerstack-arch")]
    #[test]
    fn progress_weights_snapshot_changes_only_on_stack_reset() {
        use crate::nnue::network::{
            SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS, layer_stack_routing_test_guard,
            reset_layer_stack_progress_kpabs_weights, set_layer_stack_progress_kpabs_weights,
        };
        let _guard = layer_stack_routing_test_guard();
        set_layer_stack_progress_kpabs_weights(
            vec![0.25; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
        )
        .unwrap();
        let mut stack = AccumulatorStackLayerStacks::<32>::new();
        set_layer_stack_progress_kpabs_weights(
            vec![0.5; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
        )
        .unwrap();
        stack.push();
        assert!(stack.progress_kpabs_weights().iter().all(|&v| v == 0.25));
        stack.pop();
        stack.reset();
        assert!(stack.progress_kpabs_weights().iter().all(|&v| v == 0.5));
        reset_layer_stack_progress_kpabs_weights();
        assert!(stack.progress_kpabs_weights().iter().all(|&v| v == 0.5));
        stack.reset();
        assert!(stack.progress_kpabs_weights().iter().all(|&v| v == 0.0));
    }

    fn assert_diff_matches_scalar(
        cached: &[BonaPiece; PieceNumber::NB],
        current: &[BonaPiece; PieceNumber::NB],
        idx_fn: impl Fn(BonaPiece) -> usize,
    ) {
        let mut expected_mask = 0;
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for (slot, (&old, &new)) in cached.iter().zip(current).enumerate() {
            if old != new {
                expected_mask |= 1 << slot;
                if old != BonaPiece::ZERO {
                    removed.push(idx_fn(old));
                }
                if new != BonaPiece::ZERO {
                    added.push(idx_fn(new));
                }
            }
        }
        assert_eq!(piece_list_diff_mask(cached, current), expected_mask);
        let mut actual_removed = IndexList::new();
        let mut actual_added = IndexList::new();
        collect_piece_list_diff(cached, current, idx_fn, &mut actual_removed, &mut actual_added);
        assert_eq!(actual_removed.iter().collect::<Vec<_>>(), removed);
        assert_eq!(actual_added.iter().collect::<Vec<_>>(), added);
    }

    #[test]
    fn finny_diff_matches_scalar_all_slots_and_random_states() {
        let empty = [BonaPiece::ZERO; PieceNumber::NB];
        let index = |bp: BonaPiece| usize::from(bp.0) * 17 + 3;
        assert_diff_matches_scalar(&empty, &empty, index);
        for slot in 0..PieceNumber::NB {
            // u16の上位byteだけが異なる場合も比較対象にする。
            for value in [1, 256, u16::MAX] {
                let mut changed = empty;
                changed[slot] = BonaPiece(value);
                assert_diff_matches_scalar(&empty, &changed, index);
                assert_diff_matches_scalar(&changed, &empty, index);
            }
        }
        let full = [BonaPiece(u16::MAX); PieceNumber::NB];
        assert_diff_matches_scalar(&empty, &full, index);
        assert_diff_matches_scalar(&full, &empty, index);
        assert_diff_matches_scalar(&full, &full, index);
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x91f1_0040);
        for _ in 0..4096 {
            let cached = std::array::from_fn(|_| BonaPiece(rng.next_u32() as u16));
            let current = std::array::from_fn(|slot| match rng.next_u32() % 4 {
                0 => BonaPiece::ZERO,
                1 => BonaPiece(rng.next_u32() as u16),
                _ => cached[slot],
            });
            assert_diff_matches_scalar(&cached, &current, index);
        }
    }

    #[test]
    fn finny_diff_matches_scalar_after_position_changes() {
        use crate::movegen::{MoveList, generate_legal};
        use crate::nnue::ls_feature_spec::{HalfKaHmMergedSpec, HalfKpSpec, LsFeatureSpec};
        use crate::position::{Position, SFEN_HIRATE};

        fn check<FT: LsFeatureSpec>() {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xf177_0040);
            let mut cache = AccumulatorCacheLayerStacks::<32>::new();
            let weight =
                |idx: usize, lane: usize| (idx.wrapping_mul(977).wrapping_add(lane * 719)) as i16;
            let weights: Vec<_> =
                (0..FT::DIMENSIONS * 32).map(|i| weight(i / 32, i % 32)).collect();
            #[cfg(feature = "nnue-psqt")]
            let mut psqt_cache = AccumulatorCacheLayerStacks::<32>::new();
            let mut pos = Position::new();
            // キャッシュは残したまま、平手と駒の少ない局面を交互に設定する。
            for sfen in [SFEN_HIRATE, "4k4/9/9/9/9/9/9/9/4K4 b R2Pbr 1", SFEN_HIRATE] {
                pos.set_sfen(sfen).unwrap();
                for _ in 0..128 {
                    for perspective in [Color::Black, Color::White] {
                        let king = pos.king_square(perspective);
                        let mut current = if perspective == Color::Black {
                            *pos.piece_list().piece_list_fb()
                        } else {
                            *pos.piece_list().piece_list_fw()
                        };
                        if !FT::INCLUDE_KING_IN_PIECE_LIST {
                            current[PieceNumber::KING as usize..].fill(BonaPiece::ZERO);
                        }
                        let idx_fn = |bp| FT::feature_index(bp, perspective, king);
                        let entry = &cache.entries[king.raw() as usize][perspective as usize];
                        assert_diff_matches_scalar(&entry.piece_list, &current, idx_fn);
                        let biases = [i16::MAX - 7; 32];
                        let mut expected = biases;
                        for bp in current.iter().copied().filter(|bp| *bp != BonaPiece::ZERO) {
                            for (lane, value) in expected.iter_mut().enumerate() {
                                *value = value.wrapping_add(weight(idx_fn(bp), lane));
                            }
                        }
                        // 同じ局面を再度公開し、空差分でも出力が更新されることを確認する。
                        for _ in 0..2 {
                            let mut actual = [0; 32];
                            cache.refresh_or_cache(
                                (king, perspective),
                                &current,
                                &biases,
                                &mut actual,
                                &weights,
                                idx_fn,
                            );
                            assert_eq!(actual, expected);
                            #[cfg(feature = "nnue-psqt")]
                            {
                                let psqt_biases = [i32::MAX - 11; MAX_LAYER_STACK_PSQT_BUCKETS];
                                let mut psqt = [0; MAX_LAYER_STACK_PSQT_BUCKETS];
                                psqt_cache.refresh_or_cache_with_psqt(
                                    (king, perspective),
                                    &current,
                                    &biases,
                                    &psqt_biases,
                                    &mut actual,
                                    &mut psqt,
                                    &weights,
                                    idx_fn,
                                    |acc, idx| {
                                        for value in acc {
                                            *value = value.wrapping_add(idx as i32);
                                        }
                                    },
                                    |acc, idx| {
                                        for value in acc {
                                            *value = value.wrapping_sub(idx as i32);
                                        }
                                    },
                                );
                                let mut expected_psqt = psqt_biases;
                                for bp in
                                    current.iter().copied().filter(|bp| *bp != BonaPiece::ZERO)
                                {
                                    for value in &mut expected_psqt {
                                        *value = value.wrapping_add(idx_fn(bp) as i32);
                                    }
                                }
                                assert_eq!(actual, expected);
                                assert_eq!(psqt, expected_psqt);
                            }
                        }
                    }
                    let mut moves = MoveList::new();
                    generate_legal(&pos, &mut moves);
                    if moves.is_empty() {
                        break;
                    }
                    let mv = *moves.iter().nth(rng.next_u32() as usize % moves.len()).unwrap();
                    let gives_check = pos.gives_check(mv);
                    pos.do_move(mv, gives_check);
                }
            }
        }
        check::<HalfKpSpec>();
        check::<HalfKaHmMergedSpec>();
    }

    /// テスト用の具体的な L1 サイズ
    const TEST_L1: usize = NNUE_PYTORCH_L1; // 1536

    #[test]
    fn accumulator_and_cache_rows_are_simd_aligned() {
        #[cfg(feature = "nnue-psqt")]
        assert_eq!(std::mem::size_of::<AccCacheEntry<1536>>(), 3328);
        #[cfg(not(feature = "nnue-psqt"))]
        assert_eq!(std::mem::size_of::<AccCacheEntry<1536>>(), 3200);
        fn verify<const L1: usize>() {
            assert_eq!(std::mem::align_of::<AccumulatorLayerStacks<L1>>(), 64);
            assert_eq!(std::mem::align_of::<AccCacheEntry<L1>>(), 64);
            assert_eq!(std::mem::offset_of!(AccCacheEntry<L1>, accumulation), 0);
            let cache = AccumulatorCacheLayerStacks::<L1>::new();
            for pair in cache.entries.iter() {
                for entry in pair {
                    assert_eq!(entry.accumulation.as_ptr() as usize % 64, 0);
                }
            }
            let stack = AccumulatorStackLayerStacks::<L1>::new();
            for entry in stack.entries.iter() {
                for row in &entry.accumulator.accumulation {
                    assert_eq!(row.as_ptr() as usize % 64, 0);
                }
            }
        }
        verify::<512>();
        verify::<768>();
        verify::<1024>();
        verify::<1536>();
        verify::<3072>();
    }

    fn test_weights() -> Vec<i16> {
        let mut weights = vec![0; 21 * TEST_L1];
        for idx in 0..21 {
            weights[idx * TEST_L1] = idx as i16;
        }
        weights
    }

    #[test]
    fn safe_boundary_perspectives() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let mut acc = AccumulatorLayerStacks::<4>::new();
        acc.get_mut(0)[0] = 12;
        acc.get_mut(1)[0] = 34;
        for invalid in [2, usize::MAX] {
            assert!(catch_unwind(|| acc.get(invalid)).is_err());
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    acc.get_mut(invalid);
                }))
                .is_err()
            );
            #[cfg(feature = "nnue-threat")]
            {
                assert!(catch_unwind(|| acc.get_threat(invalid)).is_err());
                assert!(
                    catch_unwind(AssertUnwindSafe(|| {
                        acc.get_threat_mut(invalid);
                    }))
                    .is_err()
                );
            }
        }
        assert_eq!(acc.get(0)[0], 12);
        assert_eq!(acc.get(1)[0], 34);
        #[cfg(feature = "nnue-threat")]
        {
            acc.get_threat_mut(1)[0] = 56;
            assert_eq!(acc.get_threat(1)[0], 56);
        }
    }

    #[test]
    fn safe_boundary_stack_preserves_state_after_failure() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        type Stack = AccumulatorStackLayerStacks<4>;
        let mut stack = Stack::new();
        stack.current_mut().accumulator.get_mut(0)[0] = 17;
        assert!(catch_unwind(AssertUnwindSafe(|| stack.pop())).is_err());
        assert_eq!(stack.current_index(), 0);
        assert_eq!(stack.current().accumulator.get(0)[0], 17);
        for _ in 1..Stack::STACK_SIZE {
            stack.push();
        }
        let last = stack.current_index();
        stack.current_mut().accumulator.get_mut(0)[0] = 29;
        assert!(catch_unwind(AssertUnwindSafe(|| stack.push())).is_err());
        assert_eq!(stack.current_index(), last);
        assert_eq!(stack.current().accumulator.get(0)[0], 29);
        for invalid in [last, usize::MAX] {
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    stack.get_prev_and_current_accumulators(invalid);
                }))
                .is_err()
            );
            assert_eq!(stack.current_index(), last);
        }
        for _ in 0..last {
            stack.pop();
        }
        assert_eq!(stack.current().accumulator.get(0)[0], 17);
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                stack.get_prev_and_current_accumulators(0);
            }))
            .is_err()
        );
    }

    #[test]
    fn safe_boundary_previous_links_and_valid_path() {
        let mut stack = AccumulatorStackLayerStacks::<4>::new();
        assert!(!stack.current().accumulator.computed_accumulation);
        stack.current_mut().accumulator.computed_accumulation = true;
        stack.push();
        stack.push();
        assert_eq!(stack.find_usable_accumulator(4), Some((0, 2)));
        assert_eq!(stack.collect_path(0).unwrap().iter().collect::<Vec<_>>(), vec![1, 2]);
        let (previous, current) = stack.get_prev_and_current_accumulators(0);
        assert!(previous.computed_accumulation);
        current.get_mut(1)[0] = 71;
        assert_eq!(stack.current().accumulator.get(1)[0], 71);
        for invalid in [2, 3, usize::MAX] {
            stack.current_mut().previous = Some(invalid);
            assert_eq!(stack.find_usable_accumulator(usize::MAX), None);
            assert!(stack.collect_path(0).is_none());
        }
        stack.current_mut().previous = Some(1);
        stack.pop();
        stack.current_mut().previous = Some(1);
        stack.push();
        assert_eq!(stack.find_usable_accumulator(usize::MAX), None);
        assert!(stack.collect_path(0).is_none());
        stack.reset();
        assert_eq!(stack.current_index(), 0);
        assert!(stack.current().previous.is_none());
    }

    #[test]
    fn test_cache_new_is_invalid() {
        let cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        // 全エントリが無効であることを確認
        for sq in 0..Square::NUM {
            // SAFETY: sq は 0..81 の範囲内であることが Square::NUM により保証
            let king_sq = unsafe { Square::from_u8_unchecked(sq as u8) };
            for perspective in [Color::Black, Color::White] {
                let entry = &cache.entries[king_sq.raw() as usize][perspective as usize];
                assert!(!entry.valid);
            }
        }
    }

    #[test]
    fn test_cache_invalidate() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        // エントリを有効にする
        cache.entries[0][0].valid = true;
        cache.entries[40][1].valid = true;

        cache.invalidate();

        // 全エントリが無効になっていることを確認
        assert!(!cache.entries[0][0].valid);
        assert!(!cache.entries[40][1].valid);
    }

    /// refresh_or_cache: cold start → full refresh → cache に保存
    #[test]
    fn test_refresh_or_cache_cold_start() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let king_sq = Square::SQ_55;
        let perspective = Color::Black;

        let mut biases = [0i16; TEST_L1];
        biases[0] = 100;
        biases[1] = 200;

        // ダミーの piece_list: slot 0-2 に非 ZERO BonaPiece
        let mut piece_list = [BonaPiece::ZERO; PieceNumber::NB];
        piece_list[0] = BonaPiece(5);
        piece_list[1] = BonaPiece(10);
        piece_list[2] = BonaPiece(15);

        let mut accumulation = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &piece_list,
            &biases,
            &mut accumulation,
            &test_weights(),
            |bp| bp.0 as usize,
        );

        // biases[0] + 5 + 10 + 15 = 130
        assert_eq!(accumulation[0], 130);
        assert_eq!(accumulation[1], 200);

        let entry = &cache.entries[king_sq.raw() as usize][perspective as usize];
        assert!(entry.valid);
        assert_eq!(entry.piece_list[0], BonaPiece(5));
        assert_eq!(entry.piece_list[1], BonaPiece(10));
        assert_eq!(entry.piece_list[2], BonaPiece(15));
    }

    /// refresh_or_cache: 2 回目のキャッシュヒット → piece_list 差分更新
    #[test]
    fn test_refresh_or_cache_hit() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let king_sq = Square::SQ_55;
        let perspective = Color::Black;
        let biases = [0i16; TEST_L1];

        // 1 回目: slot 0-2 = [5, 10, 15]
        let mut pl1 = [BonaPiece::ZERO; PieceNumber::NB];
        pl1[0] = BonaPiece(5);
        pl1[1] = BonaPiece(10);
        pl1[2] = BonaPiece(15);
        let mut acc1 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl1,
            &biases,
            &mut acc1,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        assert_eq!(acc1[0], 30);

        // 2 回目: slot 2 の 15 → 20 に変化
        let mut pl2 = pl1;
        pl2[2] = BonaPiece(20);
        let mut acc2 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl2,
            &biases,
            &mut acc2,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        // hit: 30 - 15 + 20 = 35
        assert_eq!(acc2[0], 35);

        // 3回目: 同じpiece listなら、2回目に更新したcache entryをそのまま返す。
        let mut acc3 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl2,
            &biases,
            &mut acc3,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        assert_eq!(acc3[0], 35);

        // 4回目: in-place 更新済み entry へさらに非ゼロ差分を適用 (hit→mutate→hit chain)
        let mut pl3 = pl2;
        pl3[0] = BonaPiece(7);
        let mut acc4 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl3,
            &biases,
            &mut acc4,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        // hit: 35 - 5 + 7 = 37
        assert_eq!(acc4[0], 37);

        // 5回目: pl3 のまま再読。piece_list の書き戻しが stale なら差分が重複適用される。
        let mut acc5 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl3,
            &biases,
            &mut acc5,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        assert_eq!(acc5[0], 37);
    }

    /// refresh_or_cache: slot 消滅 (capture)
    #[test]
    fn test_refresh_or_cache_slot_disappears() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let king_sq = Square::SQ_55;
        let perspective = Color::Black;
        let biases = [0i16; TEST_L1];

        let mut pl1 = [BonaPiece::ZERO; PieceNumber::NB];
        pl1[0] = BonaPiece(5);
        pl1[1] = BonaPiece(10);
        let mut acc1 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl1,
            &biases,
            &mut acc1,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        assert_eq!(acc1[0], 15);

        // slot 1 が ZERO になった
        let mut pl2 = pl1;
        pl2[1] = BonaPiece::ZERO;
        let mut acc2 = [0i16; TEST_L1];
        cache.refresh_or_cache(
            (king_sq, perspective),
            &pl2,
            &biases,
            &mut acc2,
            &test_weights(),
            |bp| bp.0 as usize,
        );
        // hit: 15 - 10 = 5
        assert_eq!(acc2[0], 5);
    }

    /// PSQT 拡張: cold start → main acc / PSQT acc 双方を full refresh で計算
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_refresh_or_cache_cold_start() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let king_sq = Square::SQ_55;
        let perspective = Color::Black;

        let biases = [0i16; TEST_L1];
        let psqt_biases = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];

        let mut piece_list = [BonaPiece::ZERO; PieceNumber::NB];
        piece_list[0] = BonaPiece(5);
        piece_list[1] = BonaPiece(10);

        let mut acc = [0i16; TEST_L1];
        let mut psqt_acc = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        cache.refresh_or_cache_with_psqt(
            (king_sq, perspective),
            &piece_list,
            &biases,
            &psqt_biases,
            &mut acc,
            &mut psqt_acc,
            &test_weights(),
            |bp| bp.0 as usize,
            test_add_psqt,
            test_sub_psqt,
        );

        assert_eq!(acc[0], 15);
        // bucket b: (5+b) + (10+b) = 15 + 2*b
        for (b, v) in psqt_acc.iter().enumerate() {
            assert_eq!(*v, 15 + 2 * b as i32, "bucket {b}");
        }

        let entry = &cache.entries[king_sq.raw() as usize][perspective as usize];
        assert!(entry.valid);
        assert_eq!(entry.psqt_accumulation, psqt_acc);
    }

    /// PSQT 拡張: 2 回目のキャッシュヒット時に PSQT も差分で更新される
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_refresh_or_cache_hit_updates_psqt() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let biases = [0i16; TEST_L1];
        let psqt_biases = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];

        // 1 回目: slot 0-2 = [5, 10, 15]
        let mut pl1 = [BonaPiece::ZERO; PieceNumber::NB];
        pl1[0] = BonaPiece(5);
        pl1[1] = BonaPiece(10);
        pl1[2] = BonaPiece(15);
        refresh_psqt_cached(&mut cache, &pl1, &biases, &psqt_biases);

        // 2 回目: slot 2 の 15 → 20 に変化
        let mut pl2 = pl1;
        pl2[2] = BonaPiece(20);
        let (acc2, psqt2) = refresh_psqt_cached(&mut cache, &pl2, &biases, &psqt_biases);

        // cache hit 経由の結果が full refresh と完全一致することを確認
        let mut cache2 = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let (acc_full, psqt_full) = refresh_psqt_cached(&mut cache2, &pl2, &biases, &psqt_biases);
        assert_eq!(acc2, acc_full, "main acc: cache hit vs full refresh");
        assert_eq!(psqt2, psqt_full, "psqt acc: cache hit vs full refresh");
    }

    /// 非ゼロ bias で hit を連ねても bias が二重に入らず、各段で full refresh と一致する。
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_refresh_or_cache_hit_chain_with_biases() {
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let mut biases = [0i16; TEST_L1];
        biases[0] = 100;
        biases[1] = -3;
        let mut psqt_biases = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        for (b, v) in psqt_biases.iter_mut().enumerate() {
            *v = 1000 - b as i32;
        }

        let mut pl1 = [BonaPiece::ZERO; PieceNumber::NB];
        pl1[0] = BonaPiece(5);
        pl1[1] = BonaPiece(10);
        pl1[2] = BonaPiece(15);
        let mut pl2 = pl1;
        pl2[2] = BonaPiece(20);
        // slot 1 が消え、slot 39 に新しい駒が現れる。
        let mut pl3 = pl2;
        pl3[1] = BonaPiece::ZERO;
        pl3[PieceNumber::NB - 1] = BonaPiece(7);

        for pl in [&pl1, &pl2, &pl2, &pl3, &pl3, &pl1] {
            let (acc, psqt) = refresh_psqt_cached(&mut cache, pl, &biases, &psqt_biases);
            let mut fresh = AccumulatorCacheLayerStacks::<TEST_L1>::new();
            let (acc_full, psqt_full) = refresh_psqt_cached(&mut fresh, pl, &biases, &psqt_biases);
            assert_eq!(acc, acc_full);
            assert_eq!(psqt, psqt_full);

            let pieces: Vec<i32> = pl
                .iter()
                .filter(|bp| **bp != BonaPiece::ZERO)
                .map(|bp| i32::from(bp.0))
                .collect();
            assert_eq!(i32::from(acc[0]), 100 + pieces.iter().sum::<i32>());
            assert_eq!(acc[1], -3);
            for (b, v) in psqt.iter().enumerate() {
                let expected: i32 = pieces.iter().map(|idx| idx + b as i32).sum();
                assert_eq!(*v, 1000 - b as i32 + expected, "bucket {b}");
            }
            let entry = &cache.entries[Square::SQ_55.raw() as usize][Color::Black as usize];
            assert!(entry.valid);
            assert_eq!(entry.accumulation, acc);
            assert_eq!(entry.psqt_accumulation, psqt);
            assert_eq!(entry.piece_list, *pl);
        }
    }

    /// main acc 更新後に PSQT 更新が panic しても、次回は miss として両方を再計算する。
    #[cfg(feature = "nnue-psqt")]
    #[test]
    fn test_psqt_refresh_or_cache_panic_invalidates_entry() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let mut cache = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let mut biases = [0i16; TEST_L1];
        biases[0] = 50;
        let psqt_biases = [7i32; MAX_LAYER_STACK_PSQT_BUCKETS];

        let mut pl1 = [BonaPiece::ZERO; PieceNumber::NB];
        pl1[0] = BonaPiece(5);
        pl1[1] = BonaPiece(10);
        refresh_psqt_cached(&mut cache, &pl1, &biases, &psqt_biases);

        let mut pl2 = pl1;
        pl2[1] = BonaPiece(12);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut acc = [0i16; TEST_L1];
            let mut psqt = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
            cache.refresh_or_cache_with_psqt(
                (Square::SQ_55, Color::Black),
                &pl2,
                &biases,
                &psqt_biases,
                &mut acc,
                &mut psqt,
                &test_weights(),
                |bp| bp.0 as usize,
                test_add_psqt,
                |_, _| panic!("psqt update failed"),
            );
        }));
        assert!(result.is_err());
        let entry = &cache.entries[Square::SQ_55.raw() as usize][Color::Black as usize];
        assert!(!entry.valid);

        let (acc, psqt) = refresh_psqt_cached(&mut cache, &pl2, &biases, &psqt_biases);
        let mut fresh = AccumulatorCacheLayerStacks::<TEST_L1>::new();
        let (acc_full, psqt_full) = refresh_psqt_cached(&mut fresh, &pl2, &biases, &psqt_biases);
        assert_eq!(acc, acc_full);
        assert_eq!(psqt, psqt_full);
        assert_eq!(acc[0], 50 + 5 + 12);
    }

    /// bucket b に対し idx + b を加える（bucket ごとに区別できる値）
    #[cfg(feature = "nnue-psqt")]
    fn test_add_psqt(p: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], idx: usize) {
        for (b, v) in p.iter_mut().enumerate() {
            *v = v.wrapping_add(idx as i32 + b as i32);
        }
    }

    #[cfg(feature = "nnue-psqt")]
    fn test_sub_psqt(p: &mut [i32; MAX_LAYER_STACK_PSQT_BUCKETS], idx: usize) {
        for (b, v) in p.iter_mut().enumerate() {
            *v = v.wrapping_sub(idx as i32 + b as i32);
        }
    }

    /// SQ_55 / 先手視点の entry を `test_weights` と恒等 index で refresh する。
    #[cfg(feature = "nnue-psqt")]
    fn refresh_psqt_cached(
        cache: &mut AccumulatorCacheLayerStacks<TEST_L1>,
        piece_list: &[BonaPiece; PieceNumber::NB],
        biases: &[i16; TEST_L1],
        psqt_biases: &[i32; MAX_LAYER_STACK_PSQT_BUCKETS],
    ) -> ([i16; TEST_L1], [i32; MAX_LAYER_STACK_PSQT_BUCKETS]) {
        let mut acc = [0i16; TEST_L1];
        let mut psqt = [0i32; MAX_LAYER_STACK_PSQT_BUCKETS];
        cache.refresh_or_cache_with_psqt(
            (Square::SQ_55, Color::Black),
            piece_list,
            biases,
            psqt_biases,
            &mut acc,
            &mut psqt,
            &test_weights(),
            |bp| bp.0 as usize,
            test_add_psqt,
            test_sub_psqt,
        );
        (acc, psqt)
    }
}
