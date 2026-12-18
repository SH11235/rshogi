//! 探索ヘルパー関数群
//!
//! NNUE操作、ContinuationHistory、中断チェック等の基本操作。

use std::ptr::NonNull;

use crate::eval::{EvalHash, eval_hash_enabled};
use crate::nnue::DirtyPiece;
use crate::position::Position;
use crate::prefetch::TtPrefetch;
use crate::search::PieceToHistory;
use crate::tt::TranspositionTable;
use crate::types::{Bound, Color, DEPTH_UNSEARCHED, Move, Piece, Square, Value};

use super::alpha_beta::{SearchContext, SearchState};
use super::history::CorrectionPieceToHistory;
use super::tune_params::SearchTuneParams;
use super::types::{ContHistKey, STACK_SIZE};
use super::{LimitsType, TimeManagement};

// =============================================================================
// 中断チェック
// =============================================================================

/// 中断チェック
/// 実判定は通常 512 回に 1 回、`nodes` 指定時は `min(512, nodes/1024).max(1)` 回に 1 回行う。
#[inline(always)]
pub(super) fn check_abort(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
) -> bool {
    if st.abort {
        return check_abort_slow(st, ctx, limits, time_manager);
    }
    // 頻度制御の減算と判定は、停止済みの場合を除いて毎回行う。
    st.calls_cnt -= 1;
    if st.calls_cnt > 0 {
        return false;
    }
    check_abort_slow(st, ctx, limits, time_manager)
}

/// abort 済みのとき、または間引きカウンタが尽きたときだけ呼ばれる。
#[cold]
#[inline(never)]
fn check_abort_slow(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
) -> bool {
    // すでにabortフラグが立っている場合は即座に返す
    if st.abort {
        #[cfg(debug_assertions)]
        eprintln!("check_abort: abort flag already set");
        return true;
    }

    // カウンターをリセット
    st.calls_cnt = limits.stop_check_interval();

    time_manager.publish_nodes(st.nodes);
    // 外部からの停止要求
    if time_manager.stop_requested() {
        if ctx.thread_id == 0 {
            time_manager.trace_external_stop();
        }
        #[cfg(debug_assertions)]
        eprintln!("check_abort: stop requested");
        st.abort = true;
        return true;
    }

    if time_manager.node_limit_reached(limits, st.nodes) {
        #[cfg(debug_assertions)]
        eprintln!(
            "check_abort: node limit reached nodes={} limit={}",
            time_manager.budget_nodes(st.nodes),
            limits.nodes
        );
        st.abort = true;
        return true;
    }

    // 時間制限チェック（main threadのみ）
    // 2フェーズロジック
    if ctx.thread_id == 0 {
        // ponderhit フラグをポーリングし、検知したら通常探索へ切り替える
        if time_manager.take_ponderhit() {
            time_manager.on_ponderhit();
        }

        let elapsed = time_manager.elapsed();
        let elapsed_effective = time_manager.elapsed_from_ponderhit();
        #[cfg(feature = "search-updates")]
        time_manager.report_progress(st.root_depth, st.nodes, elapsed);

        // フェーズ1: search_end 設定済み → 即座に停止
        if !time_manager.is_pondering()
            && time_manager.search_end() > 0
            && elapsed >= time_manager.search_end()
        {
            time_manager.trace_timing("stop", "deadline", elapsed);
            #[cfg(debug_assertions)]
            eprintln!(
                "check_abort: search_end reached elapsed={} search_end={}",
                elapsed,
                time_manager.search_end()
            );
            st.abort = true;
            return true;
        }

        // フェーズ2: search_end 未設定 → maximum超過 or stop_on_ponderhit で設定
        // ただし ponder 中は停止判定を行わない
        if !time_manager.is_pondering()
            && time_manager.search_end() == 0
            && limits.use_time_management()
            && (elapsed_effective > time_manager.maximum() || time_manager.stop_on_ponderhit())
        {
            time_manager.trace_timing(
                "deadline_request",
                if time_manager.stop_on_ponderhit() {
                    "ponderhit"
                } else {
                    "maximum"
                },
                elapsed,
            );
            time_manager.set_search_end(elapsed);
            // 注: ここでは停止せず、次のチェックで秒境界で停止
        }
    }

    false
}

// =============================================================================
// NNUE操作
// =============================================================================

#[inline]
fn quiet_decay_range(params: &SearchTuneParams) -> Option<(i32, i32)> {
    if params.quiet_decay <= 0 {
        return None;
    }
    let start = params.quiet_decay_start.clamp(0, 1024);
    let end = params.quiet_decay_end.clamp(1, 1024);
    (start < end).then_some((start, end))
}

#[inline]
pub(super) fn apply_quiet_decay(pos: &Position, value: Value, params: &SearchTuneParams) -> Value {
    let Some((start, end)) = quiet_decay_range(params) else {
        return value;
    };
    let quiet_ply = i32::from(pos.state().quiet_ply);
    if quiet_ply <= start {
        return value;
    }
    Value::new(value.raw() * (end - quiet_ply).max(0) / (end - start))
}

#[inline]
pub(super) fn transposition_key(pos: &Position, params: &SearchTuneParams) -> u64 {
    let Some((start, end)) = quiet_decay_range(params) else {
        return pos.key();
    };
    let quiet_ply = i32::from(pos.state().quiet_ply).min(end);
    quiet_decay_key(pos, start, end, quiet_ply)
}

fn quiet_move_key(pos: &Position, params: &SearchTuneParams) -> Option<u64> {
    let (start, end) = quiet_decay_range(params)?;
    let quiet_ply = i32::from(pos.state().quiet_ply).min(end);
    let bucket = if quiet_ply <= start {
        0
    } else {
        1 + (quiet_ply - start - 1) / 4
    };
    Some(quiet_decay_key(pos, start, end, bucket + 2048))
}

fn quiet_decay_key(pos: &Position, start: i32, end: i32, tag: i32) -> u64 {
    let config = (start as u64) << 11 | end as u64;
    let mut salt = ((tag as u64) << 22 | config).wrapping_add(0x9e3779b97f4a7c15);
    salt = (salt ^ (salt >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    salt = (salt ^ (salt >> 27)).wrapping_mul(0x94d049bb133111eb);
    // 同じ局面・設定では、クラスターが一致しても手数と並べ替え用のタグを区別する。
    let signature = (config.wrapping_mul(0x9e37) ^ tag as u64) << 1;
    pos.key() ^ (((salt ^ (salt >> 31)) & !0xffff) | (signature & 0xfffe))
}

#[inline]
pub(super) fn move_order_hint(
    tt: &TranspositionTable,
    pos: &Position,
    params: &SearchTuneParams,
    tt_move: Move,
    captures_only: bool,
) -> Move {
    if tt_move.is_some() {
        return tt_move;
    }
    if let Some(key) = quiet_move_key(pos, params) {
        let entry = tt.probe(key, pos);
        if entry.found
            && entry.data.bound == Bound::None
            && entry.data.value == Value::NONE
            && entry.data.mv.is_normal()
            && (!captures_only || pos.capture_stage(entry.data.mv))
        {
            return entry.data.mv;
        }
    }
    Move::NONE
}

pub(super) fn save_move_order_hint(
    tt: &TranspositionTable,
    pos: &Position,
    params: &SearchTuneParams,
    mv: Move,
) {
    if mv.is_normal()
        && let Some(key) = quiet_move_key(pos, params)
    {
        let _ = tt.probe(key, pos).write(
            key,
            Value::NONE,
            false,
            Bound::None,
            DEPTH_UNSEARCHED,
            mv,
            Value::NONE,
            tt.generation(),
        );
    }
}

/// 探索開始時に束ねた評価器で評価する。
#[inline]
pub(super) fn nnue_evaluate(st: &mut SearchState, pos: &Position) -> Value {
    st.evaluator.evaluate(pos)
}

/// EvalHash を介した NNUE 静的評価
///
/// hit 時はアキュムレータを更新しない。後続ノードの `update_accumulator` は
/// 未計算の祖先を遡って差分適用 / refresh するため、skip しても整合は保たれる。
#[inline]
pub(super) fn nnue_evaluate_cached(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    pos: &Position,
) -> Value {
    #[cfg(debug_assertions)]
    pos.debug_assert_no_short_mate_moves();
    if !eval_hash_enabled() {
        let value = nnue_evaluate(st, pos);
        #[cfg(feature = "search-tree-sample")]
        sample_tree_position(st, pos);
        return value;
    }
    let key = pos.key();
    if let Some(raw) = ctx.eval_hash.probe(key) {
        return Value::new(raw);
    }
    let value = nnue_evaluate(st, pos);
    ctx.eval_hash.store(key, value.raw());
    #[cfg(feature = "search-tree-sample")]
    sample_tree_position(st, pos);
    value
}

/// 次に静的評価する局面の探索 ply を書き出し側へ伝える。
#[cfg(feature = "search-tree-sample")]
#[inline]
pub(super) fn set_tree_sample_ply(st: &mut SearchState, ply: i32) {
    if let Some(sampler) = st.tree_sampler.as_deref_mut() {
        sampler.set_ply(ply);
    }
}

/// NNUE を実際に計算した局面だけを書き出しの対象にする。EvalHash hit は同じ局面の重複になるので除く。
#[cfg(feature = "search-tree-sample")]
#[inline]
fn sample_tree_position(st: &mut SearchState, pos: &Position) {
    if let Some(sampler) = st.tree_sampler.as_deref_mut() {
        sampler.on_static_eval(pos);
    }
}

/// 子局面の TT と EvalHash を局面更新前にプリフェッチする。
struct SearchPrefetch<'a, P> {
    tt: &'a P,
    eval_hash: &'a EvalHash,
}

impl<P: TtPrefetch> TtPrefetch for SearchPrefetch<'_, P> {
    #[inline]
    fn prefetch(&self, key: u64, side_to_move: Color) {
        self.tt.prefetch(key, side_to_move);
        if eval_hash_enabled() {
            self.eval_hash.prefetch(key);
        }
    }
}

#[inline]
pub(super) fn prefetch_history_entry<T>(entry: &T) {
    let ptr = std::ptr::from_ref(entry);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: ptr は参照が指す生存中のエントリーを指す。
    unsafe {
        core::arch::x86_64::_mm_prefetch(ptr.cast(), core::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: ptr は参照が指す生存中のエントリーを指す。
    unsafe {
        crate::prefetch::prefetch_read_l1(ptr.cast());
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let _ = ptr;
}

#[inline]
pub(super) fn prefetch_child_continuation(st: &SearchState, ply: i32, mv: Move) {
    let pc = mv.moved_piece_after();
    let to = mv.to();
    // 子局面から2・4・6手前に当たる履歴を着手前に読む。
    for back in [1, 3, 5] {
        if ply >= back {
            let table = st.stack[(ply - back) as usize].cont_correction_ptr;
            // SAFETY: 探索中に設定したポインタはこのワーカーの生存中の履歴表を指す。
            let table = unsafe { table.as_ref() };
            prefetch_history_entry(&table[pc.index()][to.index()]);
        }
    }
}

/// 合法な通常手の子局面を、枝刈り判定より前にプリフェッチする。
#[inline]
pub(super) fn prefetch_child<P: TtPrefetch>(
    pos: &Position,
    mv: Move,
    tt: &P,
    eval_hash: &EvalHash,
) {
    if !mv.is_pass() {
        SearchPrefetch { tt, eval_hash }.prefetch(pos.key_after(mv), !pos.side_to_move());
    }
}

/// 子局面を prefetch 済みの手を実行する。PASS は prefetch_child の対象外なので、局面更新後に EvalHash を prefetch する。
#[inline]
pub(super) fn do_move_and_push_prefetched(
    st: &mut SearchState,
    pos: &mut Position,
    mv: Move,
    gives_check: bool,
    eval_hash: &EvalHash,
) {
    let dirty_piece = pos.do_move(mv, gives_check);
    if mv.is_pass() && eval_hash_enabled() {
        eval_hash.prefetch(pos.key());
    }
    st.nodes += 1;
    st.evaluator.push(dirty_piece);
}

/// do_move + nodes++ + nnue_push をまとめたラッパー
#[inline]
pub(super) fn do_move_and_push<P: TtPrefetch>(
    st: &mut SearchState,
    pos: &mut Position,
    mv: Move,
    gives_check: bool,
    prefetcher: &P,
    eval_hash: &EvalHash,
) {
    let search_prefetch = SearchPrefetch {
        tt: prefetcher,
        eval_hash,
    };
    let dirty_piece = pos.do_move_with_prefetch(mv, gives_check, &search_prefetch);
    // PASS は do_move_with_prefetch 内のプリフェッチを経由しない。
    if mv.is_pass() && eval_hash_enabled() {
        eval_hash.prefetch(pos.key());
    }
    st.nodes += 1;
    st.evaluator.push(dirty_piece);
}

/// NNUE push
#[inline]
pub(super) fn nnue_push(st: &mut SearchState, dirty_piece: DirtyPiece) {
    st.evaluator.push(dirty_piece);
}

/// NNUE pop
#[inline(always)]
pub(super) fn nnue_pop(st: &mut SearchState) {
    st.evaluator.pop();
}

// =============================================================================
// ContinuationHistory 操作
// =============================================================================

/// ContinuationHistory ポインタを取得
#[inline]
pub(super) fn cont_history_ptr(
    st: &SearchState,
    ctx: &SearchContext<'_>,
    ply: i32,
    back: i32,
) -> NonNull<PieceToHistory> {
    debug_assert!(ply >= 0 && (ply as usize) < STACK_SIZE, "ply out of bounds: {ply}");
    debug_assert!(back >= 0, "back must be non-negative: {back}");
    if ply >= back {
        st.stack[(ply - back) as usize].cont_history_ptr
    } else {
        ctx.cont_history_sentinel
    }
}

/// 1〜6 手前の continuation キー。未設定・探索根より前は sentinel を使う。
#[inline]
pub(super) fn cont_history_keys(st: &SearchState, ply: i32) -> [ContHistKey; 6] {
    std::array::from_fn(|i| {
        let back = i as i32 + 1;
        if ply >= back {
            st.stack[(ply - back) as usize]
                .cont_hist_key
                .unwrap_or_else(ContHistKey::null_sentinel)
        } else {
            ContHistKey::null_sentinel()
        }
    })
}

/// ContinuationHistory を設定
#[inline(always)]
pub(super) fn set_cont_history_for_move(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    ply: i32,
    in_check: bool,
    capture: bool,
    piece: Piece,
    to: Square,
) {
    debug_assert!(ply >= 0 && (ply as usize) < STACK_SIZE, "ply out of bounds: {ply}");
    let in_check_idx = in_check as usize;
    let capture_idx = capture as usize;
    // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
    let (table, correction_table) = {
        let h = unsafe { ctx.history.as_ref_unchecked() };
        (
            NonNull::from(h.continuation_history[in_check_idx][capture_idx].get_table(piece, to)),
            NonNull::<CorrectionPieceToHistory>::from(
                h.correction_history.continuation_table(piece, to),
            ),
        )
    };
    // SAFETY: ply < MAX_PLY < STACK_SIZE は上の debug_assert で検証済み。
    let ss = unsafe { st.stack.get_unchecked_mut(ply as usize) };
    ss.cont_history_ptr = table;
    ss.cont_correction_ptr = correction_table;
    ss.cont_hist_key = Some(ContHistKey::new(in_check, capture, piece, to));
}

/// ContinuationHistory をクリア（null move用）
/// sentinelテーブル(NO_PIECE, SQ_ZERO)を参照するようにする。
/// cont_hist_keyをNoneにするとcorrection historyのcontinuation更新がスキップされてしまうため、
/// sentinel keyを設定してsentinelテーブルへの読み書きを継続する。
#[inline]
pub(super) fn clear_cont_history_for_null(st: &mut SearchState, ctx: &SearchContext<'_>, ply: i32) {
    let correction_sentinel = {
        // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない。
        let h = unsafe { ctx.history.as_ref_unchecked() };
        NonNull::from(h.correction_history.continuation_table(Piece::NONE, Square::SQ_11))
    };
    // SAFETY: ply < MAX_PLY < STACK_SIZE。
    let ss = unsafe { st.stack.get_unchecked_mut(ply as usize) };
    ss.cont_history_ptr = ctx.cont_history_sentinel;
    ss.cont_correction_ptr = correction_sentinel;
    ss.cont_hist_key = Some(ContHistKey::null_sentinel());
}

// =============================================================================
// その他のヘルパー
// =============================================================================

/// 親ノードのreductionを取得してクリア
#[inline]
pub(super) fn take_prior_reduction(st: &mut SearchState, ply: i32) -> i32 {
    if ply >= 1 {
        let parent_idx = (ply - 1) as usize;
        // SAFETY: ply >= 1 なので parent_idx >= 0。ply < MAX_PLY < STACK_SIZE。
        let ss = unsafe { st.stack.get_unchecked_mut(parent_idx) };
        let pr = ss.reduction;
        ss.reduction = 0;
        pr
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_decay_interpolates_and_clamps_public_params() {
        let mut pos = Position::new();
        pos.set_hirate();
        let value = Value::new(-400);
        let mut params = SearchTuneParams::default();
        pos.state_mut().quiet_ply = 21;
        assert_eq!(apply_quiet_decay(&pos, value, &params), value);
        assert_eq!(transposition_key(&pos, &params), pos.key());

        params.quiet_decay = -1;
        assert_eq!(apply_quiet_decay(&pos, value, &params), value);
        assert_eq!(transposition_key(&pos, &params), pos.key());
        params.quiet_decay = 1;
        assert_eq!(apply_quiet_decay(&pos, value, &params), Value::new(-150));
        pos.state_mut().quiet_ply = 24;
        assert_eq!(apply_quiet_decay(&pos, value, &params), Value::ZERO);

        params.quiet_decay_start = i32::MIN;
        params.quiet_decay_end = i32::MAX;
        pos.state_mut().quiet_ply = 512;
        assert_eq!(apply_quiet_decay(&pos, value, &params), Value::new(-200));
        params.quiet_decay_start = i32::MAX;
        assert_eq!(apply_quiet_decay(&pos, value, &params), value);
        assert_eq!(transposition_key(&pos, &params), pos.key());
    }

    #[test]
    fn quiet_decay_shares_move_hint_but_not_bound_within_bucket() {
        let mut pos = Position::new();
        pos.set_hirate();
        let params = SearchTuneParams {
            quiet_decay: 1,
            ..SearchTuneParams::DEFAULT
        };
        let tt = TranspositionTable::new(1);
        let mv = pos.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
        pos.state_mut().quiet_ply = 21;
        let key = transposition_key(&pos, &params);
        let hint = quiet_move_key(&pos, &params);
        let _ = tt.probe(key, &pos).write(
            key,
            Value::new(125),
            false,
            Bound::Lower,
            4,
            mv,
            Value::new(400),
            tt.generation(),
        );
        save_move_order_hint(&tt, &pos, &params, mv);

        assert!(tt.probe(key, &pos).data.bound.can_cutoff(Value::new(125), Value::new(100)));
        pos.state_mut().quiet_ply = 24;
        assert_eq!(quiet_move_key(&pos, &params), hint);
        let end_key = transposition_key(&pos, &params);
        assert_ne!(end_key as u16, key as u16);
        assert!(!tt.probe(end_key, &pos).found);
        assert_eq!(move_order_hint(&tt, &pos, &params, Move::NONE, false), mv);
        assert_eq!(move_order_hint(&tt, &pos, &params, Move::NONE, true), Move::NONE);
        assert_eq!(move_order_hint(&tt, &pos, &params, mv, true), mv);
        pos.state_mut().quiet_ply = 25;
        assert_eq!(transposition_key(&pos, &params), end_key);
    }
}
