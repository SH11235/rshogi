//! 駒と Threat を 1 本の累積値にまとめて更新する。
//!
//! 全幅の Threat は駒と列が 1 対 1 に対応し、評価は両者の和しか使わない。行がどちらも `ft_pair` の
//! i8 の組なら同じ演算で足せるので、駒の累積値に Threat の行も足し込む。駒と Threat を別に持つ形より、
//! 更新と出力変換で読み書きする累積値が半分になる。`threat_accumulation` は使わない。
//!
//! 駒の行は自玉の位置で決まるので、玉が動くと駒の寄与だけを作り直す。Finny キャッシュは駒だけの
//! 累積値を持つので、動く前と後の玉の位置の値を引き出して差し替える。

use super::accumulator::{DirtyPiece, IndexList, MAX_ACTIVE_FEATURES, MAX_PATH_LENGTH};
use super::accumulator_layer_stacks::{
    AccumulatorCacheLayerStacks, AccumulatorLayerStacks, AccumulatorStackLayerStacks,
};
use super::bona_piece::{BonaPiece, ExtBonaPiece};
use super::feature_transformer_layer_stacks::{
    FeatureTransformerLayerStacks, ThreatRefreshBatch, append_active_indices,
};
use super::ft_pair::{REPLACE_REGS, Start, apply, replace};
use super::ls_feature_spec::LsFeatureSpec;
use super::piece_list::PieceNumber;
use super::piece_weights::{LANES, PairedI8, PieceWeights};
use super::stats::{count_refresh, count_update};
use super::threat_features::{self, MAX_CHANGED_THREAT_FEATURES, ThreatAncestor};
use crate::position::Position;
use crate::types::Color;

/// 計算済みの祖先を探す手数の上限。長い鎖では、差分の行が作り直しより多くなる。
const MAX_ANCESTOR_STEPS: usize = 4;

type PieceRows = IndexList<{ 2 * MAX_PATH_LENGTH }>;
type ThreatRows = IndexList<MAX_CHANGED_THREAT_FEATURES>;

/// 祖先から現在の局面までの変化。
struct Change<'a> {
    pos: &'a Position,
    ancestor: ThreatAncestor<'a>,
    /// 変わった駒ごとの、祖先での位置と現在の位置。
    pieces: [(PieceNumber, ExtBonaPiece, ExtBonaPiece); 2 * MAX_PATH_LENGTH],
    len: usize,
}

impl<'a> Change<'a> {
    fn new(pos: &'a Position) -> Self {
        Self {
            pos,
            ancestor: ThreatAncestor::new(pos),
            pieces: [(PieceNumber::NONE, ExtBonaPiece::ZERO, ExtBonaPiece::ZERO);
                2 * MAX_PATH_LENGTH],
            len: 0,
        }
    }

    /// 1 手戻す。現在に近い手から順に呼ぶ。
    fn undo(&mut self, dirty: &DirtyPiece) {
        self.ancestor.undo(dirty);
        let changed = dirty.piece_no.iter().zip(&dirty.changed_piece);
        for (&number, piece) in changed.take(usize::from(dirty.dirty_num)) {
            let known = self.pieces[..self.len].iter_mut().find(|known| known.0 == number);
            if let Some(known) = known {
                known.1 = piece.old_piece;
            } else {
                self.pieces[self.len] = (number, piece.old_piece, piece.new_piece);
                self.len += 1;
            }
        }
    }

    fn pieces(&self) -> &[(PieceNumber, ExtBonaPiece, ExtBonaPiece)] {
        &self.pieces[..self.len]
    }
}

fn seen_from(piece: ExtBonaPiece, perspective: Color) -> BonaPiece {
    if perspective == Color::Black {
        piece.fb
    } else {
        piece.fw
    }
}

impl<const L1: usize, FT: LsFeatureSpec> FeatureTransformerLayerStacks<L1, FT> {
    /// 組にした i8 の駒の行。駒と Threat を 1 本にまとめない net では `None`。
    #[inline]
    fn merged_piece_rows(&self) -> Option<&[i8]> {
        match &self.weights {
            PieceWeights::PairedI8(rows) if FT::INCLUDE_KING_IN_PIECE_LIST => Some(rows),
            _ => None,
        }
    }

    /// 駒の累積値に Threat を足し込んで持つか。
    #[inline]
    pub(super) fn merges_threat(&self) -> bool {
        self.merged_piece_rows().is_some()
    }

    fn piece_row(&self, index: usize) -> &[i8] {
        let rows = self.merged_piece_rows().expect("merged accumulators use paired int8 rows");
        &rows[index * L1..][..L1]
    }

    /// 駒だけの累積値を作る。
    fn refresh_pieces(
        &self,
        perspective: Color,
        king: crate::types::Square,
        pieces: &[BonaPiece; PieceNumber::NB],
        output: &mut [i16; L1],
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        let rows = self.merged_piece_rows().expect("merged accumulators use paired int8 rows");
        cache.refresh_or_cache(
            (king, perspective),
            pieces,
            self.initial_accumulation(),
            output,
            PairedI8::rows(rows),
            FT::feature_indexer(perspective, king),
        );
    }

    /// 現在の局面の駒の寄与だけを `output` に書く。
    fn refresh_merged_pieces(
        &self,
        pos: &Position,
        perspective: Color,
        output: &mut [i16; L1],
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        count_refresh!();
        let king = pos.king_square(perspective);
        if let Some(cache) = cache {
            self.refresh_pieces(perspective, king, piece_list(pos, perspective), output, cache);
        } else {
            let mut active = IndexList::<MAX_ACTIVE_FEATURES>::new();
            append_active_indices::<FT>(pos, perspective, &mut active);
            let rows = active.iter().map(|index| self.piece_row(index));
            let start = Start::From(self.initial_accumulation());
            apply::<8>(start, output, None, std::iter::empty(), rows);
        }
    }

    /// 駒だけの値をキャッシュに残し、同じレジスタに列挙済みの利きを加える。
    #[inline(always)]
    fn refresh_with_threats(
        &self,
        pos: &Position,
        perspective: Color,
        output: &mut [i16; L1],
        piece_cache: &mut AccumulatorCacheLayerStacks<L1>,
        active: &IndexList<64>,
    ) {
        count_refresh!();
        let king = pos.king_square(perspective);
        let entry = piece_cache.refresh_entry(king, perspective);
        let mut removed = IndexList::new();
        let mut added = IndexList::new();
        let valid = entry.begin(
            piece_list(pos, perspective),
            FT::feature_indexer(perspective, king),
            &mut removed,
            &mut added,
        );
        let bias = (!valid).then_some(self.initial_accumulation().as_slice());
        let rem = removed.iter().map(|idx| self.piece_row(idx));
        let add = added.iter().map(|idx| self.piece_row(idx));
        let threat = active.iter().map(|idx| self.threat_weight_row(idx));

        super::ft_pair::refresh_joined(&mut entry.accumulation, bias, output, rem, add, threat);

        entry.finish();
    }

    #[inline(never)]
    fn refresh_merged_perspective(
        &self,
        pos: &Position,
        perspective: Color,
        output: &mut [i16; L1],
        mut cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        if cfg!(all(target_feature = "avx512f", target_feature = "avx512bw"))
            && L1 == 1536
            && super::threat_width::width(L1) == 1536
            && let Some(piece_cache) = cache.as_deref_mut()
        {
            let king = pos.king_square(perspective);
            let mut active = IndexList::<64>::new();
            let mut fits = true;
            threat_features::for_each_active_threat_index(pos, perspective, king, |index| {
                fits = fits && active.len() < 64 && active.push(index);
            });
            if fits {
                self.refresh_with_threats(pos, perspective, output, piece_cache, &active);
                return;
            }
        }
        self.refresh_merged_pieces(pos, perspective, output, cache);
        let king = pos.king_square(perspective);
        let mut batch = ThreatRefreshBatch::adding();
        threat_features::for_each_active_threat_index(pos, perspective, king, |index| {
            batch.push(self, output, index);
        });
        batch.flush(self, output);
    }

    pub(super) fn refresh_merged(
        &self,
        pos: &Position,
        acc: &mut AccumulatorLayerStacks<L1>,
        mut cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        if cfg!(all(target_feature = "avx512f", target_feature = "avx512bw"))
            && L1 == 1536
            && super::threat_width::width(L1) == 1536
            && let Some(piece_cache) = cache.as_deref_mut()
        {
            // 駒だけの中間結果を探索スタックに書いて読み直す手間を省く。
            // 片側でも 64 行を超えたら、キャッシュを更新する前に従来の分割処理に戻す。
            let mut active = [IndexList::<64>::new(); 2];
            let mut fits = true;
            threat_features::for_each_active_threat_index_both(pos, |side, index| {
                let list = &mut active[side.index()];
                if fits {
                    fits = list.len() < 64 && list.push(index);
                }
            });
            if fits {
                for perspective in [Color::Black, Color::White] {
                    let p = perspective.index();
                    self.refresh_with_threats(
                        pos,
                        perspective,
                        acc.get_mut(p),
                        piece_cache,
                        &active[p],
                    );
                }
                acc.computed_accumulation = true;
                acc.computed_score = false;
                return;
            }
        }
        for perspective in [Color::Black, Color::White] {
            let output = acc.get_mut(perspective.index());
            self.refresh_merged_pieces(pos, perspective, output, cache.as_deref_mut());
        }
        // 利きの列挙は両視点で共通なので、1 回の走査で両方の行番号を集める。
        let mut batches = [ThreatRefreshBatch::adding(), ThreatRefreshBatch::adding()];
        threat_features::for_each_active_threat_index_both(pos, |perspective, index| {
            let p = perspective.index();
            batches[p].push(self, acc.get_mut(p), index);
        });
        for (p, batch) in batches.iter_mut().enumerate() {
            batch.flush(self, acc.get_mut(p));
        }
        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    pub(super) fn update_merged(
        &self,
        pos: &Position,
        dirty: &DirtyPiece,
        acc: &mut AccumulatorLayerStacks<L1>,
        source: &AccumulatorLayerStacks<L1>,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        let mut change = Change::new(pos);
        change.undo(dirty);
        self.apply_change(pos, &change, source, acc, cache);
    }

    /// 祖先の累積値 `source` に変化を足し引きして、現在の局面の累積値を作る。
    fn apply_change(
        &self,
        pos: &Position,
        change: &Change<'_>,
        source: &AccumulatorLayerStacks<L1>,
        acc: &mut AccumulatorLayerStacks<L1>,
        mut cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        let mut removed = std::array::from_fn(|_| ThreatRows::new());
        let mut added = std::array::from_fn(|_| ThreatRows::new());
        let fits = threat_features::append_threat_endpoint_diff(
            &change.ancestor,
            &mut removed,
            &mut added,
        );
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let (removed, added) = (&removed[p], &added[p]);
            let output = acc.get_mut(p);
            if !fits || !change.ancestor.same_mirror(perspective) {
                self.refresh_merged_perspective(pos, perspective, output, cache.as_deref_mut());
            } else if change.ancestor.king_square(perspective) == pos.king_square(perspective) {
                count_update!();
                let mut rows = [PieceRows::new(), PieceRows::new()];
                self.changed_rows(pos, change, perspective, &mut rows);
                let [old, new] = &rows;
                self.apply_rows(Start::From(source.get(p)), output, [old, new], [removed, added]);
            } else if let Some(cache) = cache.as_deref_mut() {
                count_refresh!();
                let threats = [removed, added];
                self.replace_pieces(change, perspective, source.get(p), output, threats, cache);
            } else {
                self.refresh_merged_perspective(pos, perspective, output, None);
            }
        }
        acc.computed_accumulation = true;
        acc.computed_score = false;
    }

    /// 変わった駒の行の番号を、引く行と足す行に分けて書く。
    ///
    /// 番号は 4 バイトずつ書く。値で返すと直後の写しが 32 バイトずつ読み、書き込みを待つ。
    fn changed_rows(
        &self,
        pos: &Position,
        change: &Change<'_>,
        perspective: Color,
        rows: &mut [PieceRows; 2],
    ) {
        let indexer = FT::feature_indexer(perspective, pos.king_square(perspective));
        for &(_, old, new) in change.pieces() {
            for (rows, piece) in rows.iter_mut().zip([old, new]) {
                let piece = seen_from(piece, perspective);
                if piece != BonaPiece::ZERO {
                    // 駒 1 枚に 1 つで、容量は駒の数の上限と同じ。
                    let _ = rows.push(indexer(piece));
                }
            }
        }
    }

    /// 玉の移動で入れ替わる駒の寄与を差し替え、`threats` の `[引く行, 足す行]` も適用する。
    #[inline(never)]
    fn replace_pieces(
        &self,
        change: &Change<'_>,
        perspective: Color,
        source: &[i16; L1],
        output: &mut [i16; L1],
        threats: [&ThreatRows; 2],
        cache: &mut AccumulatorCacheLayerStacks<L1>,
    ) {
        let pos = change.pos;
        let new_pieces = piece_list(pos, perspective);
        let mut old_pieces = *new_pieces;
        for &(number, old, _) in change.pieces() {
            old_pieces[usize::from(number.0)] = seen_from(old, perspective);
        }
        let kings = [
            change.ancestor.king_square(perspective),
            pos.king_square(perspective),
        ];
        let mut lists: [[IndexList<{ PieceNumber::NB }>; 2]; 2] =
            std::array::from_fn(|_| std::array::from_fn(|_| IndexList::new()));
        let mut entries = cache.king_entries(perspective, kings);
        let mut valid = [false; 2];
        for (i, pieces) in [&old_pieces, new_pieces].into_iter().enumerate() {
            let [removed, added] = &mut lists[i];
            let indexer = FT::feature_indexer(perspective, kings[i]);
            valid[i] = entries[i].begin(pieces, indexer, removed, added);
        }
        let [[old_removed, old_added], [new_removed, new_added]] = &lists;
        let row = |index| self.piece_row(index);
        let threat = |index| self.threat_weight_row(index);
        let [old, new] = &mut entries;
        replace::<REPLACE_REGS>(
            source,
            output,
            [&mut old.accumulation, &mut new.accumulation],
            valid.map(|valid| (!valid).then_some(self.initial_accumulation().as_slice())),
            [
                (old_removed.iter().map(row), old_added.iter().map(row)),
                (new_removed.iter().map(row), new_added.iter().map(row)),
            ],
            (threats[0].iter().map(threat), threats[1].iter().map(threat)),
        );
        for entry in entries {
            entry.finish();
        }
    }

    /// 駒の行と Threat の行を 1 回の走査で足し引きする。`pieces`・`threats` は `[引く行, 足す行]`。
    fn apply_rows<const N: usize>(
        &self,
        start: Start<'_>,
        output: &mut [i16; L1],
        pieces: [&IndexList<N>; 2],
        threats: [&ThreatRows; 2],
    ) {
        let rows = self.merged_piece_rows().expect("merged accumulators use paired int8 rows");
        let [removed, added] = [0, 1].map(|i| {
            let pieces = pieces[i].iter().map(|index| &rows[index * L1..][..L1]);
            pieces.chain(threats[i].iter().map(|index| self.threat_weight_row(index)))
        });
        // 32 本のレジスタがあれば、累積値を 16 本に載せて行ごとの読み出しを連続させる。
        if cfg!(all(target_feature = "avx512f", target_feature = "avx512bw"))
            && L1.is_multiple_of(16 * LANES)
        {
            apply::<16>(start, output, None, removed, added);
        } else {
            apply::<8>(start, output, None, removed, added);
        }
    }

    pub(super) fn ensure_merged(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        let mut index = stack.current_index();
        let mut steps = 0;
        let source = loop {
            let previous = stack.entry_at(index).previous.filter(|&previous| previous < index);
            let Some(previous) = previous.filter(|_| steps < MAX_ANCESTOR_STEPS) else {
                break None;
            };
            index = previous;
            steps += 1;
            if stack.entry_at(index).accumulator.computed_accumulation {
                break Some(index);
            }
        };
        if let Some(source) = source {
            self.update_from_ancestor(pos, stack, source, cache);
        } else {
            self.refresh_merged(pos, &mut stack.current_mut().accumulator, cache);
        }
        if steps != 1 || source.is_none() {
            self.backfill_parent_merged(pos, stack);
        }
    }

    /// `source` は現在の局面の祖先であること。
    fn update_from_ancestor(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        source: usize,
        cache: Option<&mut AccumulatorCacheLayerStacks<L1>>,
    ) {
        let mut change = Change::new(pos);
        let mut index = stack.current_index();
        while index != source {
            let entry = stack.entry_at(index);
            change.undo(&entry.dirty_piece);
            index = entry.previous.expect("source is an ancestor");
        }
        let (source, current) = stack.get_prev_and_current_accumulators(source);
        self.apply_change(pos, &change, source, current, cache);
    }

    pub(super) fn forward_merged(
        &self,
        pos: &Position,
        stack: &mut AccumulatorStackLayerStacks<L1>,
        source: usize,
    ) -> bool {
        if stack.collect_path(source).is_none() {
            return false;
        }
        self.update_from_ancestor(pos, stack, source, None);
        true
    }

    /// 計算済みの親を持たない局面を計算した後、逆向きの差分で親の累積値を書く。
    ///
    /// 評価される子が 1 つだけの親では書いても使われないので、2 つ目の子から書く。
    fn backfill_parent_merged(&self, pos: &Position, stack: &mut AccumulatorStackLayerStacks<L1>) {
        let current = stack.current_index();
        let Some(parent) = stack.entry_at(current).previous.filter(|&parent| parent < current)
        else {
            return;
        };
        let target = &mut stack.entry_at_mut(parent).accumulator;
        if !target.child_refreshed {
            target.child_refreshed = true;
            return;
        }
        let dirty = stack.entry_at(current).dirty_piece;
        if dirty.king_moved != [false; Color::NUM] {
            return;
        }
        let mut change = Change::new(pos);
        change.undo(&dirty);
        let mut removed = std::array::from_fn(|_| ThreatRows::new());
        let mut added = std::array::from_fn(|_| ThreatRows::new());
        if !threat_features::append_threat_endpoint_diff(&change.ancestor, &mut removed, &mut added)
        {
            return;
        }
        let (target, source) = stack.get_prev_mut_and_current_accumulators(parent);
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let mut rows = [PieceRows::new(), PieceRows::new()];
            self.changed_rows(pos, &change, perspective, &mut rows);
            let [old, new] = &rows;
            self.apply_rows(
                Start::From(source.get(p)),
                target.get_mut(p),
                [new, old],
                [&added[p], &removed[p]],
            );
        }
        target.computed_accumulation = true;
        target.computed_score = false;
    }

    /// 1 本にまとめた累積値を、組の形のまま駒と Threat に分ける。
    pub(super) fn split_merged(&self, pos: &Position, acc: &mut AccumulatorLayerStacks<L1>) {
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let king = pos.king_square(perspective);
            self.refresh_threat_accumulator(pos, perspective, king, acc.get_threat_mut(p));
            let threat = *acc.get_threat(p);
            for (value, threat) in acc.get_mut(p).iter_mut().zip(threat) {
                *value = value.wrapping_sub(threat);
            }
        }
    }
}

fn piece_list(pos: &Position, perspective: Color) -> &[BonaPiece; PieceNumber::NB] {
    if perspective == Color::Black {
        pos.piece_list().piece_list_fb()
    } else {
        pos.piece_list().piece_list_fw()
    }
}
