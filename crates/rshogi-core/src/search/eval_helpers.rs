//! 評価・補正ヘルパー関数群
//!
//! 補正履歴、静的評価コンテキスト、置換表プローブ等。

#[cfg(feature = "search-pass-rules")]
use crate::eval::evaluate_pass_rights;
use crate::position::Position;
use crate::types::{Bound, Color, DEPTH_UNSEARCHED, Depth, MAX_PLY, Move, Piece, Square, Value};

use super::alpha_beta::{
    EvalContext, ProbeOutcome, SearchContext, SearchState, TTContext, to_corrected_static_eval,
};
use super::history::CorrectionHistory;
use super::search_helpers::{apply_quiet_decay, nnue_evaluate_cached, transposition_key};
use super::shared_history::{SharedHistories, ShogiCorrectionTable};
use super::stats::inc_stat_by_depth;
#[cfg(feature = "tt-trace")]
use super::tt_sanity::{
    InvalidTtLog, TtCutoffTrace, TtProbeTrace, TtWriteTrace, helper_tt_write_enabled_for_depth,
    maybe_log_invalid_tt_data, maybe_trace_tt_cutoff, maybe_trace_tt_probe, maybe_trace_tt_write,
};
use super::tt_sanity::{is_valid_tt_eval, is_valid_tt_stored_value};
use super::tune_params::SearchTuneParams;
use super::types::{ContHistKey, NodeType, value_from_tt, value_to_tt};

// =============================================================================
// 補正履歴
// =============================================================================

/// 補正表の鍵にする局面キーの組 (今の局面を 0 として何手前か)
const KEY_PAIRS: [(usize, usize); 4] = [(0, 1), (0, 2), (1, 2), (1, 3)];

#[inline]
fn shogi_apply_weights(tp: &SearchTuneParams) -> [i32; 8] {
    [
        tp.correction_value_kgs_weight,
        tp.correction_value_nbr_weight,
        tp.correction_value_king_hand_weight,
        tp.correction_value_kpr_weight,
        tp.correction_value_key_pair01_weight,
        tp.correction_value_key_pair02_weight,
        tp.correction_value_key_pair12_weight,
        tp.correction_value_key_pair13_weight,
    ]
}

#[inline]
fn shogi_update_weights(tp: &SearchTuneParams) -> [i32; 8] {
    [
        tp.correction_history_kgs_weight,
        tp.correction_history_nbr_weight,
        tp.correction_history_king_hand_weight,
        tp.correction_history_kpr_weight,
        tp.correction_history_key_pair01_weight,
        tp.correction_history_key_pair02_weight,
        tp.correction_history_key_pair12_weight,
        tp.correction_history_key_pair13_weight,
    ]
}

type PieceKeyFn = fn(&Position) -> u64;

/// 重みが 0 でない将棋向けの補正表ごとに、(重み, 表, 鍵) を `f` に渡す。
///
/// 鍵は `do_move` で差分更新せず、ここで求める。重みが 0 の表は鍵も求めないので、既定 (全部 0) では
/// 補正表の読み書きも鍵の計算も起きない。
#[inline(never)]
fn for_each_shogi_correction(
    pos: &Position,
    weights: [i32; 8],
    mut f: impl FnMut(i32, ShogiCorrectionTable, u64),
) {
    let pieces: [(ShogiCorrectionTable, PieceKeyFn); 4] = [
        (ShogiCorrectionTable::KingGoldSilver, Position::king_gold_silver_key),
        (ShogiCorrectionTable::KnightBishopRook, Position::knight_bishop_rook_key),
        (ShogiCorrectionTable::KingHand, Position::king_hand_key),
        (ShogiCorrectionTable::KingPawnRook, Position::king_pawn_rook_key),
    ];
    for (&weight, (table, key)) in weights.iter().zip(pieces) {
        if weight != 0 {
            f(weight, table, key(pos));
        }
    }
    for (&weight, pair) in weights[4..].iter().zip(KEY_PAIRS) {
        if weight != 0
            && let Some(key) = pos.key_pair_xor(pair.0, pair.1)
        {
            f(weight, ShogiCorrectionTable::KeyPair, key);
        }
    }
}

/// 将棋向けの補正表から求めた補正値 (既存の補正値と同じ尺度)
#[inline]
fn shogi_correction_value(shared: &SharedHistories, pos: &Position, tp: &SearchTuneParams) -> i32 {
    let weights = shogi_apply_weights(tp);
    if weights.iter().all(|&w| w == 0) {
        return 0;
    }
    let us = pos.side_to_move();
    let mut sum = 0;
    for_each_shogi_correction(pos, weights, |weight, table, key| {
        sum += weight * i32::from(shared.shogi_correction(table, key, us));
    });
    sum
}

/// 将棋向けの補正表の更新
#[inline]
fn update_shogi_correction_history(
    shared: &SharedHistories,
    pos: &Position,
    tp: &SearchTuneParams,
    bonus: i32,
) {
    let weights = shogi_update_weights(tp);
    if weights.iter().all(|&w| w == 0) {
        return;
    }
    let us = pos.side_to_move();
    for_each_shogi_correction(pos, weights, |weight, table, key| {
        shared.update_shogi_correction(table, key, us, bonus * weight / 128);
    });
}

/// 補正履歴から静的評価の補正値を算出
// production baselineと同じout-of-line形を保ち、簡略化した大規模history参照が
// qsearchの特殊化ごとに複製されるのを防ぐ。
#[inline(never)]
pub(super) fn correction_value(
    st: &SearchState,
    ctx: &SearchContext<'_>,
    pos: &Position,
    ply: i32,
) -> i32 {
    let us = pos.side_to_move();

    // (ss-1)->currentMove を使って continuation correction を参照
    let prev_move = if ply >= 1 {
        debug_assert!(((ply - 1) as usize) < st.stack.len());
        // SAFETY: ply >= 1 かつ ply <= MAX_PLY なので (ply-1) は StackArray の範囲内。
        unsafe { st.stack.get_unchecked((ply - 1) as usize) }.current_move
    } else {
        Move::NONE
    };
    let move_ok = prev_move.is_normal();

    // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
    let h = unsafe { ctx.history.as_ref_unchecked() };
    let shared = ctx.shared;
    let pcv = shared.pawn_correction(pos.pawn_key(), us) as i32;
    let micv = shared.minor_correction(pos.minor_piece_key(), us) as i32;
    let wnpcv = shared.non_pawn_correction(pos.non_pawn_key(Color::White), Color::White, us) as i32;
    let bnpcv = shared.non_pawn_correction(pos.non_pawn_key(Color::Black), Color::Black, us) as i32;

    let tp = ctx.tune_params;
    // 前の手が無い (root・null move 直後) ときは continuation 項全体を定数で置き換える。
    let cntcv = if move_ok {
        let sentinel = std::ptr::NonNull::from(
            h.correction_history.continuation_table(Piece::NONE, Square::SQ_11),
        );
        let table = |back: i32| {
            if ply >= back {
                debug_assert!(((ply - back) as usize) < st.stack.len());
                // SAFETY: ply >= back かつ ply <= MAX_PLY なので (ply-back) はStackArrayの範囲内。
                unsafe { st.stack.get_unchecked((ply - back) as usize) }.cont_correction_ptr
            } else {
                sentinel
            }
        };
        let pc = pos.piece_on(prev_move.to());
        let value = |back: i32| {
            // SAFETY: Stack上のpointerはHistoryCell内のtableまたはsentinelを指し、探索中は有効。
            i32::from(unsafe {
                CorrectionHistory::continuation_value_from_table(table(back), pc, prev_move.to())
            })
        };
        tp.correction_value_cnt_weight * (value(2) + value(4))
            + tp.correction_value_cnt_ss6_weight * value(6)
    } else {
        tp.correction_value_cnt_no_move
    };

    tp.correction_value_pcv_weight * pcv
        + tp.correction_value_micv_weight * micv
        + tp.correction_value_nonpawn_weight * (wnpcv + bnpcv)
        + cntcv
        + shogi_correction_value(shared, pos, tp)
}

/// 補正履歴の更新
#[inline]
pub(super) fn update_correction_history(
    st: &SearchState,
    ctx: &SearchContext<'_>,
    pos: &Position,
    ply: i32,
    bonus: i32,
) {
    let us = pos.side_to_move();

    // (ss-1)->currentMove を使って continuation correction を更新
    let prev_move = if ply >= 1 {
        debug_assert!(((ply - 1) as usize) < st.stack.len());
        // SAFETY: ply >= 1 かつ ply <= MAX_PLY なので (ply-1) は StackArray の範囲内。
        unsafe { st.stack.get_unchecked((ply - 1) as usize) }.current_move
    } else {
        Move::NONE
    };
    let move_ok = prev_move.is_normal();

    // (ss-2)/(ss-4)/(ss-6) context — cont_hist_key が未設定(None)でも sentinel へフォールバック
    let cont_key = |back: i32| {
        if ply >= back {
            debug_assert!(((ply - back) as usize) < st.stack.len());
            // SAFETY: ply >= back かつ ply <= MAX_PLY なので (ply-back) は StackArray の範囲内。
            unsafe { st.stack.get_unchecked((ply - back) as usize) }
                .cont_hist_key
                .unwrap_or_else(ContHistKey::null_sentinel)
        } else {
            ContHistKey::null_sentinel()
        }
    };

    let tp = ctx.tune_params;

    // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
    let h = unsafe { ctx.history.as_mut_unchecked() };
    let shared = ctx.shared;
    shared.update_pawn_correction(pos.pawn_key(), us, bonus);
    shared.update_minor_correction(
        pos.minor_piece_key(),
        us,
        bonus * tp.correction_history_minor_piece_mult / 128,
    );
    let non_pawn_bonus = bonus * tp.correction_history_non_pawn_weight / 128;
    shared.update_non_pawn_correction(
        pos.non_pawn_key(Color::White),
        Color::White,
        us,
        non_pawn_bonus,
    );
    shared.update_non_pawn_correction(
        pos.non_pawn_key(Color::Black),
        Color::Black,
        us,
        non_pawn_bonus,
    );
    update_shogi_correction_history(shared, pos, tp, bonus);

    // m.is_ok()のときはcontinuation correctionを常に更新（sentinelテーブル含む）
    if move_ok {
        let pc = pos.piece_on(prev_move.to());
        let prev_to = prev_move.to();
        for (back, weight) in [
            (2, tp.correction_history_cont_ss2_weight),
            (4, tp.correction_history_cont_ss4_weight),
            (6, tp.correction_history_cont_ss6_weight),
        ] {
            let key = cont_key(back);
            h.correction_history.update_continuation(
                key.piece,
                key.to,
                pc,
                prev_to,
                bonus * weight / 128,
            );
        }
    }
}

// =============================================================================
// 置換表プローブ
// =============================================================================

#[cfg(feature = "tt-trace")]
pub(super) fn trace_declaration_tt_write(
    st: &SearchState,
    ctx: &SearchContext<'_>,
    key: u64,
    ply: i32,
    depth: Depth,
    is_pv: bool,
    stored_value: Value,
) {
    maybe_trace_tt_write(TtWriteTrace {
        stage: "declaration_store",
        thread_id: ctx.thread_id,
        ply,
        key,
        depth,
        bound: Bound::Exact,
        is_pv,
        tt_move: Move::WIN,
        stored_value,
        eval: Value::NONE,
        root_move: if ply >= 1 {
            st.stack[0].current_move
        } else {
            Move::NONE
        },
    });
}

/// 置換表プローブ
#[allow(clippy::too_many_arguments)]
pub(super) fn probe_transposition<'a, const NT: u8>(
    st: &mut SearchState,
    ctx: &SearchContext<'a>,
    pos: &mut Position,
    depth: Depth,
    beta: Value,
    ply: i32,
    pv_node: bool,
    in_check: bool,
    excluded_move: Move,
    cut_node: bool,
) -> ProbeOutcome<'a> {
    let key = transposition_key(pos, ctx.tune_params);

    let declaration_tt =
        ctx.tune_params.declaration_tt > 0 && NT != NodeType::Root as u8 && !excluded_move.is_win();
    let tt_result = if declaration_tt {
        ctx.tt.probe_with_declaration(key, pos, ctx.entering_king_rule)
    } else {
        ctx.tt.probe(key, pos)
    };
    if declaration_tt && tt_result.found && tt_result.data.mv.is_win() {
        st.stack[ply as usize].tt_hit = true;
        inc_stat_by_depth!(st, tt_probe_by_depth, depth);
        inc_stat_by_depth!(st, tt_hit_by_depth, depth);
        let value = Value::mate_in(ply + 1);
        #[cfg(feature = "tt-trace")]
        {
            let data = tt_result.data;
            let root_move = if ply >= 1 {
                st.stack[0].current_move
            } else {
                Move::NONE
            };
            maybe_trace_tt_probe(TtProbeTrace {
                stage: "declaration_probe",
                thread_id: ctx.thread_id,
                ply,
                key,
                hit: true,
                depth: data.depth,
                bound: data.bound,
                tt_move: Move::WIN,
                stored_value: data.value,
                converted_value: value,
                eval: data.eval,
                root_move,
            });
            maybe_trace_tt_cutoff(TtCutoffTrace {
                stage: "declaration_cutoff",
                thread_id: ctx.thread_id,
                ply,
                key,
                search_depth: depth,
                depth: data.depth,
                bound: data.bound,
                value,
                beta,
                root_move,
            });
        }
        return ProbeOutcome::Cutoff {
            value,
            tt_move: Move::NONE,
            tt_capture: false,
        };
    }
    let tt_hit = tt_result.found;
    let mut tt_data = tt_result.data;

    st.stack[ply as usize].tt_hit = tt_hit;
    // excludedMoveがある場合は前回のttPvを維持
    st.stack[ply as usize].tt_pv = if excluded_move.is_some() {
        st.stack[ply as usize].tt_pv
    } else {
        pv_node || (tt_hit && tt_data.is_pv)
    };

    // alpha-beta では ttHit で ttMove を潰さない。
    // probe() 側で to_move 変換に失敗した手は除外済み。
    let tt_move = tt_data.mv;
    let mut tt_value = if tt_hit {
        value_from_tt(tt_data.value, ply)
    } else {
        Value::NONE
    };
    if tt_hit && !is_valid_tt_stored_value(tt_data.value) {
        #[cfg(feature = "tt-trace")]
        maybe_log_invalid_tt_data(InvalidTtLog {
            reason: "invalid_value",
            stage: "ab_probe",
            thread_id: ctx.thread_id,
            ply,
            key,
            depth: tt_data.depth,
            bound: tt_data.bound,
            tt_move,
            stored_value: tt_data.value,
            converted_value: tt_value,
            eval: tt_data.eval,
        });
        tt_value = Value::NONE;
    }
    if tt_hit && !is_valid_tt_eval(tt_data.eval) {
        #[cfg(feature = "tt-trace")]
        maybe_log_invalid_tt_data(InvalidTtLog {
            reason: "invalid_eval",
            stage: "ab_probe",
            thread_id: ctx.thread_id,
            ply,
            key,
            depth: tt_data.depth,
            bound: tt_data.bound,
            tt_move,
            stored_value: tt_data.value,
            converted_value: tt_value,
            eval: tt_data.eval,
        });
        tt_data.eval = Value::NONE;
    }
    #[cfg(feature = "tt-trace")]
    maybe_trace_tt_probe(TtProbeTrace {
        stage: "ab_probe",
        thread_id: ctx.thread_id,
        ply,
        key,
        hit: tt_hit,
        depth: tt_data.depth,
        bound: tt_data.bound,
        tt_move,
        stored_value: tt_data.value,
        converted_value: tt_value,
        eval: tt_data.eval,
        root_move: if ply >= 1 {
            st.stack[0].current_move
        } else {
            Move::NONE
        },
    });
    let tt_capture = tt_move.is_some() && pos.capture_stage(tt_move);

    // TT統計収集
    inc_stat_by_depth!(st, tt_probe_by_depth, depth);
    if tt_hit {
        inc_stat_by_depth!(st, tt_hit_by_depth, depth);
    }

    // TTカットオフ条件
    // - fail-high時は tt_data.depth > depth を要求（fail-low時は >= depth）
    // - depth<=5ではcutNodeとTT値の方向が一致する場合のみカットオフ許可
    let tt_value_lte_beta = tt_value != Value::NONE && tt_value.raw() <= beta.raw();

    if !pv_node
        && excluded_move.is_none()
        && tt_hit
        && tt_data.depth > depth - tt_value_lte_beta as i32
        && tt_value != Value::NONE
        && tt_data.bound.can_cutoff(tt_value, beta)
        && (cut_node == (tt_value.raw() >= beta.raw()) || depth > 5)
    {
        #[cfg(feature = "tt-trace")]
        maybe_trace_tt_cutoff(TtCutoffTrace {
            stage: "ab_probe_cutoff",
            thread_id: ctx.thread_id,
            ply,
            key,
            search_depth: depth,
            depth: tt_data.depth,
            bound: tt_data.bound,
            value: tt_value,
            beta,
            root_move: if ply >= 1 {
                st.stack[0].current_move
            } else {
                Move::NONE
            },
        });
        return ProbeOutcome::Cutoff {
            value: tt_value,
            tt_move,
            tt_capture,
        };
    }

    // TTカットオフ失敗理由の統計
    #[cfg(feature = "search-stats")]
    if !pv_node && excluded_move.is_none() && tt_hit && tt_value != Value::NONE {
        if tt_data.depth <= depth - tt_value_lte_beta as i32 {
            inc_stat_by_depth!(st, tt_fail_depth_by_depth, depth);
        } else if !tt_data.bound.can_cutoff(tt_value, beta) {
            inc_stat_by_depth!(st, tt_fail_bound_by_depth, depth);
        }
    }

    if declaration_tt
        && (tt_move.is_none() || pv_node)
        && pos.declaration_possible(ctx.entering_king_rule)
        && pos.declaration_win(ctx.entering_king_rule) == Move::WIN
    {
        let value = Value::mate_in(ply + 1);
        let stored_depth = (depth + 6).min(MAX_PLY - 1);
        #[cfg(feature = "tt-trace")]
        let allow_write = ctx.allow_tt_write
            && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::Exact, stored_depth);
        #[cfg(not(feature = "tt-trace"))]
        let allow_write = ctx.allow_tt_write;
        let stored_value = value_to_tt(value, ply);
        let is_pv = st.stack[ply as usize].tt_pv;
        if excluded_move.is_none()
            && allow_write
            && tt_result.write(
                key,
                stored_value,
                is_pv,
                Bound::Exact,
                stored_depth,
                Move::WIN,
                Value::NONE,
                ctx.tt.generation(),
            )
        {
            inc_stat_by_depth!(st, tt_write_by_depth, stored_depth);
            #[cfg(feature = "tt-trace")]
            trace_declaration_tt_write(st, ctx, key, ply, stored_depth, is_pv, stored_value);
        }
        return ProbeOutcome::Cutoff {
            value,
            tt_move: Move::NONE,
            tt_capture: false,
        };
    }

    // 1手詰め判定（置換表未ヒット時のみ、Rootでは実施しない）
    // excludedMoveがある場合も実施しない（詰みがあればsingular前にbeta cutするため）
    if NT != NodeType::Root as u8 && !in_check && !tt_hit && excluded_move.is_none() {
        let mate_move = pos.mate_1ply();
        if mate_move.is_some() {
            let value = Value::mate_in(ply + 1);
            let stored_value = value_to_tt(value, ply);
            let mate1_depth_boost = {
                use std::sync::LazyLock;
                static BOOST: LazyLock<i32> = LazyLock::new(|| {
                    std::env::var("RS_MATE1_DEPTH_BOOST")
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(6)
                });
                *BOOST
            };
            let stored_depth = (depth + mate1_depth_boost).min(MAX_PLY - 1);
            #[cfg(feature = "tt-trace")]
            let allow_write = ctx.allow_tt_write
                && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::Exact, stored_depth);
            #[cfg(not(feature = "tt-trace"))]
            let allow_write = ctx.allow_tt_write;
            if allow_write
                && tt_result.write(
                    key,
                    stored_value,
                    st.stack[ply as usize].tt_pv,
                    Bound::Exact,
                    stored_depth,
                    mate_move,
                    Value::NONE,
                    ctx.tt.generation(),
                )
            {
                #[cfg(feature = "tt-trace")]
                maybe_trace_tt_write(TtWriteTrace {
                    stage: "ab_mate1_store",
                    thread_id: ctx.thread_id,
                    ply,
                    key,
                    depth: stored_depth,
                    bound: Bound::Exact,
                    is_pv: st.stack[ply as usize].tt_pv,
                    tt_move: mate_move,
                    stored_value,
                    eval: Value::NONE,
                    root_move: if ply >= 1 {
                        st.stack[0].current_move
                    } else {
                        Move::NONE
                    },
                });
                inc_stat_by_depth!(st, tt_write_by_depth, stored_depth);
            }
            // 1手詰めカットオフではヒストリ更新不要（mate_moveは特殊）
            return ProbeOutcome::Cutoff {
                value,
                tt_move: Move::NONE,
                tt_capture: false,
            };
        }
    }

    // 宣言勝ち判定（置換表に指し手がない場合、または PV ノードで実施）
    // - 置換表に手があれば、その局面は宣言判定を経ている前提で省く。qsearch も置換表に
    //   書く前に宣言判定するので、宣言できる局面に手が書かれるのは次の場合に限られる。
    //   上の 1 手詰めの判定が詰みの手を書く場合は、値が宣言勝ちと同じ詰みなので見落としに
    //   ならない。ルールを切り替える前のエントリと、キーの一部だけが一致する別局面の
    //   エントリは、対局中にまず起きず、全ノードで判定する負担 (NPS 約 1%) に見合わないので許容する。
    // - Root は engine.rs 側で root_moves に宣言手を加える形で扱うため、ここでは実施しない。
    // - 王手の有無は問わない（点数法は declaration_win 内で王手を弾く。トライルールは
    //   王手回避しながら入玉する手がありうる）。
    // - excludedMove は条件へ入れない。singular 検証探索は「ttMove 以外の最善」を
    //   問うもので、宣言勝ち（Move::WIN）は ttMove と別の手なので詰みスコアを返すのが正しい。
    //   ただしトライルールでは宣言手が通常の玉移動で、それ自体が除外手になりうるため、
    //   宣言手 == excludedMove のときだけは採用しない。
    if NT != NodeType::Root as u8
        && (tt_move.is_none() || pv_node)
        && pos.declaration_possible(ctx.entering_king_rule)
    {
        let decl_move = pos.declaration_win(ctx.entering_king_rule);
        if decl_move.is_some() && decl_move != excluded_move {
            // 1手詰めと同様、次の node で指し手がなくなって詰むという解釈
            return ProbeOutcome::Cutoff {
                value: Value::mate_in(ply + 1),
                tt_move: Move::NONE,
                tt_capture: false,
            };
        }
    }

    ProbeOutcome::Continue(TTContext {
        key,
        writer: tt_result.writer(),
        depth: tt_data.depth,
        bound: tt_data.bound,
        eval: tt_data.eval,
        hit: tt_hit,
        mv: tt_move,
        value: tt_value,
        capture: tt_capture,
    })
}

// =============================================================================
// 静的評価コンテキスト
// =============================================================================

/// 親子の静的評価の和 (相手の手で手番側の評価がどれだけ良くなったか)。
///
/// 王手の局面などで静的評価が未設定 (`Value::NONE`) の側があれば 0 とする。
/// NONE のまま足すと和が大きな正の値になり、相手の評価が大きく悪化したと誤って判定する。
#[inline]
pub(super) fn static_eval_sum(static_eval: Value, prev_static_eval: Value) -> i32 {
    if static_eval == Value::NONE || prev_static_eval == Value::NONE {
        0
    } else {
        static_eval.raw() + prev_static_eval.raw()
    }
}

/// 置換表の値が alpha を超えるか。置換表に値が無い (`Value::NONE`) ときは偽。
#[inline]
pub(super) fn tt_value_exceeds(tt_value: Value, alpha: Value) -> bool {
    tt_value != Value::NONE && tt_value > alpha
}

/// 静的評価と補正値の計算
///
/// # 引数
/// - `pv_node`: PVノードかどうか。PVノードでは必ずNNUE評価を実行する
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_eval_context(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    pos: &mut Position,
    ply: i32,
    in_check: bool,
    pv_node: bool,
    tt_ctx: &TTContext,
    excluded_move: Move,
) -> EvalContext {
    let corr_value = correction_value(st, ctx, pos, ply);

    // excludedMoveがある場合は、前回のstatic_evalをそのまま使用
    if excluded_move.is_some() {
        let static_eval = st.stack[ply as usize].static_eval;
        // improving は VALUE_NONE を含めた生比較で算出する。
        let prev2_eval = if ply >= 2 {
            st.stack[(ply - 2) as usize].static_eval
        } else {
            Value::NONE
        };
        let prev_eval = if ply >= 1 {
            st.stack[(ply - 1) as usize].static_eval
        } else {
            Value::NONE
        };
        let improving = static_eval > prev2_eval;
        let opponent_worsening = static_eval_sum(static_eval, prev_eval) > 0;
        return EvalContext::new(
            static_eval,
            static_eval,
            static_eval, // excludedMove時は未補正値も同じ
            corr_value,
            improving,
            opponent_worsening,
        );
    }

    let mut unadjusted_static_eval = Value::NONE;
    #[cfg(feature = "search-tree-sample")]
    super::search_helpers::set_tree_sample_ply(st, ply);

    // TTからのeval取得 + PvNodeでは必ずevaluate()
    // 「🌈 これ書かないとR70ぐらい弱くなる。」
    let mut static_eval = if in_check {
        // in-check では (ss-2)->staticEval を継承する。
        // root直下 (ply < 2) は参照先がないため VALUE_NONE を使う。
        if ply >= 2 {
            st.stack[(ply - 2) as usize].static_eval
        } else {
            Value::NONE
        }
    } else if tt_ctx.hit && tt_ctx.eval != Value::NONE && !pv_node {
        // TTヒット && eval有効 && 非PVノード
        #[cfg(feature = "use-lazy-evaluate")]
        {
            // TT eval を再利用する。
            // EvalHash hit と同じくアキュムレータは更新しない。後で評価する子孫ノードが
            // 計算済みの祖先から差分適用 / refresh して追いつく。
            unadjusted_static_eval = tt_ctx.eval;
        }
        #[cfg(not(feature = "use-lazy-evaluate"))]
        {
            // TT eval は type-1 collision が伝播しうるので再利用せず、EvalHash か NNUE から取る。
            unadjusted_static_eval = nnue_evaluate_cached(st, ctx, pos);
        }
        unadjusted_static_eval
    } else {
        // PVノード または TTミス/eval無効 → EvalHash か NNUE から取る
        unadjusted_static_eval = nnue_evaluate_cached(st, ctx, pos);
        unadjusted_static_eval
    };

    if !in_check && unadjusted_static_eval != Value::NONE {
        let decayed = apply_quiet_decay(pos, unadjusted_static_eval, ctx.tune_params);
        static_eval = to_corrected_static_eval(decayed, corr_value);
        // パス権評価を動的に追加（TTには保存されないので手数依存でもOK）
        let pass_rights_eval = {
            #[cfg(not(feature = "search-pass-rules"))]
            {
                Value::ZERO
            }
            #[cfg(feature = "search-pass-rules")]
            {
                evaluate_pass_rights(pos, pos.game_ply() as u16)
            }
        };
        static_eval += pass_rights_eval;
    }

    // TTミス時は eval のみを BOUND_NONE/DEPTH_UNSEARCHED で保存する。
    #[cfg(feature = "tt-trace")]
    let eval_allow_write = !in_check
        && !tt_ctx.hit
        && ctx.allow_tt_write
        && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::None, DEPTH_UNSEARCHED);
    #[cfg(not(feature = "tt-trace"))]
    let eval_allow_write = !in_check && !tt_ctx.hit && ctx.allow_tt_write;
    if eval_allow_write
        && tt_ctx.writer.write(
            tt_ctx.key,
            Value::NONE,
            st.stack[ply as usize].tt_pv,
            Bound::None,
            DEPTH_UNSEARCHED,
            Move::NONE,
            unadjusted_static_eval,
            ctx.tt.generation(),
        )
    {
        #[cfg(feature = "tt-trace")]
        maybe_trace_tt_write(TtWriteTrace {
            stage: "ab_eval_store_none",
            thread_id: ctx.thread_id,
            ply,
            key: tt_ctx.key,
            depth: DEPTH_UNSEARCHED,
            bound: Bound::None,
            is_pv: st.stack[ply as usize].tt_pv,
            tt_move: Move::NONE,
            stored_value: Value::NONE,
            eval: unadjusted_static_eval,
            root_move: if ply >= 1 {
                st.stack[0].current_move
            } else {
                Move::NONE
            },
        });
        inc_stat_by_depth!(st, tt_write_by_depth, 0);
    }

    // static_eval をベースに、TT境界値で補正する。
    let mut eval = static_eval;
    if !in_check && tt_ctx.hit && tt_ctx.value != Value::NONE && {
        if tt_ctx.value > eval {
            tt_ctx.bound.is_lower_or_exact()
        } else {
            matches!(tt_ctx.bound, Bound::Upper | Bound::Exact)
        }
    } {
        eval = tt_ctx.value;
    }

    // improving は ss->staticEval ベースで VALUE_NONE を含めた生比較で計算する。
    st.stack[ply as usize].static_eval = static_eval;

    let prev2_eval = if ply >= 2 {
        st.stack[(ply - 2) as usize].static_eval
    } else {
        Value::NONE
    };
    let prev_eval = if ply >= 1 {
        st.stack[(ply - 1) as usize].static_eval
    } else {
        Value::NONE
    };
    let improving = static_eval > prev2_eval;
    let opponent_worsening = static_eval_sum(static_eval, prev_eval) > 0;

    EvalContext::new(
        eval,
        static_eval,
        unadjusted_static_eval,
        corr_value,
        improving,
        opponent_worsening,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_weight_selects_its_own_table_and_key() {
        let mut pos = Position::new();
        pos.set_hirate();
        for usi in ["7g7f", "3c3d", "2g2f"] {
            let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            pos.do_move(mv, false);
        }
        let expected = [
            (ShogiCorrectionTable::KingGoldSilver, pos.king_gold_silver_key()),
            (ShogiCorrectionTable::KnightBishopRook, pos.knight_bishop_rook_key()),
            (ShogiCorrectionTable::KingHand, pos.king_hand_key()),
            (ShogiCorrectionTable::KingPawnRook, pos.king_pawn_rook_key()),
            (ShogiCorrectionTable::KeyPair, pos.key_pair_xor(0, 1).unwrap()),
            (ShogiCorrectionTable::KeyPair, pos.key_pair_xor(0, 2).unwrap()),
            (ShogiCorrectionTable::KeyPair, pos.key_pair_xor(1, 2).unwrap()),
            (ShogiCorrectionTable::KeyPair, pos.key_pair_xor(1, 3).unwrap()),
        ];
        for (i, &(table, key)) in expected.iter().enumerate() {
            let mut weights = [0; 8];
            weights[i] = 10 + i as i32;
            let mut seen = Vec::new();
            for_each_shogi_correction(&pos, weights, |w, t, k| seen.push((w, t, k)));
            assert_eq!(seen, vec![(10 + i as i32, table, key)], "{i}");
        }
        let mut seen = 0;
        for_each_shogi_correction(&pos, [0; 8], |_, _, _| seen += 1);
        assert_eq!(seen, 0);
    }

    #[test]
    fn apply_and_update_weights_follow_the_same_order() {
        let tp = SearchTuneParams {
            correction_value_kgs_weight: 1,
            correction_value_nbr_weight: 2,
            correction_value_king_hand_weight: 3,
            correction_value_kpr_weight: 4,
            correction_value_key_pair01_weight: 5,
            correction_value_key_pair02_weight: 6,
            correction_value_key_pair12_weight: 7,
            correction_value_key_pair13_weight: 8,
            correction_history_kgs_weight: 1,
            correction_history_nbr_weight: 2,
            correction_history_king_hand_weight: 3,
            correction_history_kpr_weight: 4,
            correction_history_key_pair01_weight: 5,
            correction_history_key_pair02_weight: 6,
            correction_history_key_pair12_weight: 7,
            correction_history_key_pair13_weight: 8,
            ..SearchTuneParams::default()
        };
        assert_eq!(shogi_apply_weights(&tp), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(shogi_update_weights(&tp), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn shogi_tables_are_read_and_updated_only_when_weighted() {
        let shared = SharedHistories::new(1);
        let mut pos = Position::new();
        pos.set_hirate();
        let mut tp = SearchTuneParams::default();
        update_shogi_correction_history(&shared, &pos, &tp, 200);
        tp.correction_value_kgs_weight = 1000;
        assert_eq!(shogi_correction_value(&shared, &pos, &tp), 0);

        tp.correction_history_kgs_weight = 64;
        update_shogi_correction_history(&shared, &pos, &tp, 200);
        let us = pos.side_to_move();
        let entry = shared.shogi_correction(
            ShogiCorrectionTable::KingGoldSilver,
            pos.king_gold_silver_key(),
            us,
        );
        assert_eq!(entry, 100);
        assert_eq!(shogi_correction_value(&shared, &pos, &tp), 1000 * 100);
    }
}
