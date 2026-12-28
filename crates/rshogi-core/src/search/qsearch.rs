//! 静止探索 (Quiescence Search)
//!
//! 王手や駒取りなど、局面が安定するまで探索を続ける。

#[cfg(feature = "search-pass-rules")]
use crate::eval::evaluate_pass_rights;
use crate::position::Position;
use crate::types::{Bound, DEPTH_QS, DEPTH_UNSEARCHED, MAX_PLY, Move, Value};

use super::alpha_beta::{SearchContext, SearchState, draw_jitter, to_corrected_static_eval};
use super::eval_helpers::correction_value;
#[cfg(feature = "search-stats")]
use super::movepicker::Stage;
use super::movepicker::piece_value;
use super::search_helpers::{
    apply_quiet_decay, check_abort, clear_cont_history_for_null, do_move_and_push, move_order_hint,
    nnue_evaluate, nnue_evaluate_cached, nnue_pop, save_move_order_hint, set_cont_history_for_move,
    transposition_key,
};
use super::stats::{inc_stat, inc_stat_by_depth};
#[cfg(feature = "tt-trace")]
use super::tt_sanity::{
    InvalidTtLog, TtCutoffTrace, TtProbeTrace, TtWriteTrace, helper_tt_write_enabled_for_depth,
    maybe_log_invalid_tt_data, maybe_trace_tt_cutoff, maybe_trace_tt_probe, maybe_trace_tt_write,
};
use super::tt_sanity::{is_valid_tt_eval, is_valid_tt_stored_value};
use super::types::{NodeType, draw_value, value_from_tt, value_to_tt};
use super::{LimitsType, MovePicker, TimeManagement};

/// 静止探索
#[allow(clippy::too_many_arguments)]
pub(super) fn qsearch<const NT: u8>(
    st: &mut SearchState,
    ctx: &SearchContext<'_>,
    pos: &mut Position,
    alpha: Value,
    beta: Value,
    ply: i32,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
) -> Value {
    let pv_node = NT == NodeType::PV as u8;
    let in_check = pos.in_check();

    // 静止探索統計
    inc_stat!(st, qs_nodes);
    #[cfg(feature = "search-stats")]
    {
        if in_check {
            st.stats.qs_in_check_nodes += 1;
        }
    }

    if ply >= MAX_PLY {
        return if in_check {
            Value::ZERO
        } else {
            let raw = nnue_evaluate(st, pos);
            apply_quiet_decay(pos, raw, ctx.tune_params)
        };
    }

    // 親の PvTable::update はこの ply の行をそのままコピーするため、早期 return でも
    // 兄弟ノードが残した行を渡さないよう、PV ノードでは最初に空にしてから自前で維持する。
    if pv_node {
        st.pv_table.clear(ply as usize);
        st.pv_table.clear((ply + 1) as usize);
    }

    if pv_node && st.sel_depth < ply + 1 {
        st.sel_depth = ply + 1;
    }

    if check_abort(st, ctx, limits, time_manager) {
        return Value::ZERO;
    }

    let rep_state = pos.repetition_state(ply);
    if rep_state.is_repetition() || rep_state.is_superior_inferior() {
        let v = draw_value(rep_state, pos.side_to_move(), &ctx.draw_value_table);
        if v != Value::NONE {
            // REPETITION_DRAW は draw_value_table の値に関わらず
            // draw_jitter(value_draw(nodes)) を加える。
            if rep_state == crate::types::RepetitionState::Draw {
                let jittered = Value::new(v.raw() + draw_jitter(st.nodes, ctx.tune_params));
                return jittered;
            }
            return value_from_tt(v, ply);
        }
    }

    // 引き分け手数ルールMaxMovesToDrawオプション）
    // draw_value(REPETITION_DRAW, stm) + value_draw(nodes)
    if ctx.max_moves_to_draw > 0 && pos.game_ply() > ctx.max_moves_to_draw {
        return Value::new(
            ctx.draw_value_table[pos.side_to_move() as usize].raw()
                + draw_jitter(st.nodes, ctx.tune_params),
        );
    }

    // 宣言勝ち判定（通常探索の probe_transposition と同じ扱い）。縮小で深さが尽きて
    // 静止探索に入った局面でも宣言を見落とさないよう、置換表を引く前に判定する。
    if pos.declaration_possible(ctx.entering_king_rule) {
        let declaration = pos.declaration_win(ctx.entering_king_rule);
        if declaration.is_some() {
            let value = Value::mate_in(ply + 1);
            #[cfg(feature = "tt-trace")]
            let allow_write = ctx.allow_tt_write
                && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::Exact, DEPTH_QS);
            #[cfg(not(feature = "tt-trace"))]
            let allow_write = ctx.allow_tt_write;
            if ctx.tune_params.declaration_tt > 0 && allow_write && declaration.is_win() {
                let key = transposition_key(pos, ctx.tune_params);
                let stored_value = value_to_tt(value, ply);
                if ctx.tt.probe_with_declaration(key, pos, ctx.entering_king_rule).write(
                    key,
                    stored_value,
                    false,
                    Bound::Exact,
                    DEPTH_QS,
                    Move::WIN,
                    Value::NONE,
                    ctx.tt.generation(),
                ) {
                    inc_stat_by_depth!(st, tt_write_by_depth, 0);
                    #[cfg(feature = "tt-trace")]
                    super::eval_helpers::trace_declaration_tt_write(
                        st,
                        ctx,
                        key,
                        ply,
                        DEPTH_QS,
                        false,
                        stored_value,
                    );
                }
            }
            return value;
        }
    }

    let key = transposition_key(pos, ctx.tune_params);
    let tt_result = ctx.tt.probe(key, pos);
    let tt_hit = tt_result.found;
    let mut tt_data = tt_result.data;
    let pv_hit = tt_hit && tt_data.is_pv;
    // SAFETY: ply < MAX_PLY は上のガードで保証。STACK_SIZE = MAX_PLY + 10。
    unsafe { st.stack.get_unchecked_mut(ply as usize) }.tt_hit = tt_hit;
    // probe() で to_move 変換に失敗した手は除外済み。
    // qsearch 側で pseudo-legal で再度潰さず、そのまま使用する。
    let tt_move = if tt_hit { tt_data.mv } else { Move::NONE };
    let mut tt_value = if tt_hit {
        value_from_tt(tt_data.value, ply)
    } else {
        Value::NONE
    };
    if tt_hit && !is_valid_tt_stored_value(tt_data.value) {
        #[cfg(feature = "tt-trace")]
        maybe_log_invalid_tt_data(InvalidTtLog {
            reason: "invalid_value",
            stage: "qsearch_probe",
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
            stage: "qsearch_probe",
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
        stage: "qsearch_probe",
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

    // TT ヒット統計
    if tt_hit {
        inc_stat!(st, qs_tt_hit);
    }

    if !pv_node
        && tt_hit
        && tt_data.depth >= DEPTH_QS
        && tt_value != Value::NONE
        && tt_data.bound.can_cutoff(tt_value, beta)
    {
        #[cfg(feature = "tt-trace")]
        maybe_trace_tt_cutoff(TtCutoffTrace {
            stage: "qsearch_cutoff",
            thread_id: ctx.thread_id,
            ply,
            key,
            search_depth: DEPTH_QS,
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
        inc_stat!(st, qs_tt_cutoff);
        return tt_value;
    }

    let mut best_move = Move::NONE;

    #[cfg(feature = "search-tree-sample")]
    super::search_helpers::set_tree_sample_ply(st, ply);
    let mut unadjusted_static_eval = Value::NONE;
    let mut static_eval = if in_check {
        Value::NONE
    } else if tt_hit && tt_data.eval != Value::NONE {
        unadjusted_static_eval = tt_data.eval;
        unadjusted_static_eval
    } else {
        // 置換表に無いときだけ簡易1手詰め判定を行う
        if !tt_hit {
            let mate_move = pos.mate_1ply();
            if mate_move.is_some() {
                let mate_value = Value::mate_in(ply + 1);
                let stored_value = value_to_tt(mate_value, ply);
                #[cfg(feature = "tt-trace")]
                let allow_write = ctx.allow_tt_write
                    && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::Exact, DEPTH_QS);
                #[cfg(not(feature = "tt-trace"))]
                let allow_write = ctx.allow_tt_write;
                if allow_write
                    && tt_result.write(
                        key,
                        stored_value,
                        // SAFETY: ply < MAX_PLY < STACK_SIZEを満たす探索局面のttPvを使う。
                        unsafe { st.stack.get_unchecked(ply as usize) }.tt_pv,
                        Bound::Exact,
                        DEPTH_QS,
                        mate_move,
                        unadjusted_static_eval,
                        ctx.tt.generation(),
                    )
                {
                    #[cfg(feature = "tt-trace")]
                    maybe_trace_tt_write(TtWriteTrace {
                        stage: "qsearch_mate1_store",
                        thread_id: ctx.thread_id,
                        ply,
                        key,
                        depth: DEPTH_QS,
                        bound: Bound::Exact,
                        // mate1ではss->ttPvを使用
                        // SAFETY: ply < MAX_PLY < STACK_SIZE。
                        is_pv: unsafe { st.stack.get_unchecked(ply as usize) }.tt_pv,
                        tt_move: mate_move,
                        stored_value,
                        eval: unadjusted_static_eval,
                        root_move: if ply >= 1 {
                            st.stack[0].current_move
                        } else {
                            Move::NONE
                        },
                    });
                    inc_stat_by_depth!(st, tt_write_by_depth, 0);
                }
                return mate_value;
            }
        }
        unadjusted_static_eval = nnue_evaluate_cached(st, ctx, pos);
        unadjusted_static_eval
    };

    if !in_check && unadjusted_static_eval != Value::NONE {
        let decayed = apply_quiet_decay(pos, unadjusted_static_eval, ctx.tune_params);
        let corr_value = correction_value(st, ctx, pos, ply);
        static_eval = to_corrected_static_eval(decayed, corr_value);
        // パス権評価を動的に追加（TTには保存されないので手数依存でもOK）
        #[cfg(feature = "search-pass-rules")]
        {
            static_eval += evaluate_pass_rights(pos, pos.game_ply() as u16);
        }
    }

    // SAFETY: ply < MAX_PLY < STACK_SIZE。
    unsafe { st.stack.get_unchecked_mut(ply as usize) }.static_eval = static_eval;

    let mut alpha = alpha;
    // in_check時は-VALUE_INFINITEで初期化
    let mut best_value = if in_check {
        -Value::INFINITE
    } else {
        static_eval
    };

    if !in_check && tt_hit && tt_value != Value::NONE && !tt_value.is_mate_score() {
        // ttValue で補正するのは bestValue のみ。ss->staticEval は維持する。
        let bound_matches = if tt_value > best_value {
            tt_data.bound.is_lower_or_exact()
        } else {
            matches!(tt_data.bound, Bound::Upper | Bound::Exact)
        };
        if bound_matches {
            best_value = tt_value;
        }
    }

    if !in_check && best_value >= beta {
        inc_stat!(st, qs_stand_pat_cutoff);
        let mut v = best_value;
        if !v.is_mate_score() {
            v = Value::new((v.raw() + beta.raw()) / 2);
        }
        if !tt_hit {
            // stand pat cutoff 時は ttPv=false で保存
            //
            #[cfg(feature = "tt-trace")]
            let allow_write = ctx.allow_tt_write
                && helper_tt_write_enabled_for_depth(ctx.thread_id, Bound::Lower, DEPTH_UNSEARCHED);
            #[cfg(not(feature = "tt-trace"))]
            let allow_write = ctx.allow_tt_write;
            if allow_write
                && tt_result.write(
                    key,
                    value_to_tt(v, ply),
                    false,
                    Bound::Lower,
                    DEPTH_UNSEARCHED,
                    Move::NONE,
                    unadjusted_static_eval,
                    ctx.tt.generation(),
                )
            {
                #[cfg(feature = "tt-trace")]
                maybe_trace_tt_write(TtWriteTrace {
                    stage: "qsearch_stand_pat_store",
                    thread_id: ctx.thread_id,
                    ply,
                    key,
                    depth: DEPTH_UNSEARCHED,
                    bound: Bound::Lower,
                    is_pv: false,
                    tt_move: Move::NONE,
                    stored_value: value_to_tt(v, ply),
                    eval: unadjusted_static_eval,
                    root_move: if ply >= 1 {
                        st.stack[0].current_move
                    } else {
                        Move::NONE
                    },
                });
                inc_stat_by_depth!(st, tt_write_by_depth, 0);
            }
        }
        return v;
    }

    if !in_check && best_value > alpha {
        alpha = best_value;
    }

    let futility_base = if in_check {
        Value::NONE
    } else {
        static_eval + Value::new(ctx.tune_params.qsearch_futility_base)
    };

    // TT手のフィルタリングはMovePickerのpseudo_legalチェックに委ねる。
    // 非capture非checkのTT手は moves loop の !capture → continue で除外される。

    let prev_move = if ply >= 1 {
        // SAFETY: ply >= 1 なので ply-1 >= 0。ply < MAX_PLY < STACK_SIZE。
        unsafe { st.stack.get_unchecked((ply - 1) as usize) }.current_move
    } else {
        Move::NONE
    };

    // 王手されていない静止探索では quiet checks を生成しない。
    let picker_move = move_order_hint(ctx.tt, pos, ctx.tune_params, tt_move, !in_check);
    let mut mp = if in_check {
        MovePicker::new_evasions(pos, picker_move, ply, ctx.generate_all_legal_moves)
    } else {
        MovePicker::new(pos, picker_move, DEPTH_QS, ply, ctx.generate_all_legal_moves)
    };

    let mut move_count = 0;

    // 逐次 next_move 方式（バッファへの事前 collect はしない）。
    // qsearch の子ノードも qsearch なので、この部分木では MovePicker が読む history
    // （capture/main/continuation）は一切更新されない。よって手順は事前 collect と同一で、
    // beta カット時に残りステージの生成・スコアリング・ソートを丸ごと省ける。
    // qsearch の部分木へ history の更新を足す場合は、手順が変わるのでこの前提を見直すこと。
    loop {
        let mv = if move_count >= 2 && !best_value.is_loss() && futility_base != Value::NONE {
            // 王手にも取り返しにもならない残りの手は、合法かどうかによらず枝刈りされる。
            // 開き王手になり得る手は残し、方向の判定を gives_check に委ねる。
            mp.next_qsearch_capture(|mv| {
                let keep = (prev_move.is_normal() && mv.to() == prev_move.to())
                    || pos.check_squares(mv.moved_piece_after().piece_type()).contains(mv.to())
                    || (!mv.is_drop()
                        && pos.blockers_for_king(!pos.side_to_move()).contains(mv.from()));
                if !keep {
                    inc_stat!(st, qs_moves_picked);
                    #[cfg(feature = "search-stats")]
                    if pos.is_legal(mv) {
                        inc_stat!(st, qs_futility_pruned);
                    }
                }
                keep
            })
        } else {
            // SAFETY: history は worker 単位で、単一スレッドからしか触らない。共有参照 h は
            // next_move の呼び出しを囲むブロックの終わりで破棄され、下の再帰呼び出しの間は生存しない。
            let h = unsafe { ctx.history.as_ref_unchecked() };
            mp.next_move(pos, h, ctx.shared, &st.stack)
        };
        if mv == Move::NONE {
            break;
        }

        // MovePicker が返した手の数を記録
        inc_stat!(st, qs_moves_picked);

        // 静止探索では PASS は対象外（TT手として来る可能性があるため明示的にスキップ）
        if mv.is_pass() {
            continue;
        }

        if !pos.is_legal(mv) {
            continue;
        }

        let gives_check = pos.gives_check(mv);
        let capture = pos.capture_stage(mv);

        // moveCount は pruning の前にインクリメント。
        // 非捕獲・非王手の TT 手もカウントに含める。
        move_count += 1;

        if !best_value.is_loss() {
            if !gives_check
                && (!prev_move.is_normal() || mv.to() != prev_move.to())
                && futility_base != Value::NONE
            {
                if move_count > 2 {
                    inc_stat!(st, qs_futility_pruned);
                    continue;
                }

                let futility_value = futility_base + Value::new(piece_value(pos.piece_on(mv.to())));

                if futility_value <= alpha {
                    inc_stat!(st, qs_futility_pruned);
                    best_value = best_value.max(futility_value);
                    continue;
                }

                if !pos.see_ge(mv, alpha - futility_base) {
                    inc_stat!(st, qs_futility_pruned);
                    // SEE で alpha - futility_base を下回った場合、
                    // best_value を futility_base（楽観的上限）で更新する。
                    // best_value.max() で単調非減少を保証し、
                    // alpha.min() で best_value が alpha を超えないようにする。
                    best_value = best_value.max(alpha.min(futility_base));
                    continue;
                }
            }
            // qsearchでは非捕獲手をすべてスキップ
            if !capture {
                continue;
            }

            let mut see_margin = ctx.tune_params.qs_see_margin;
            let hist_div = ctx.tune_params.qs_see_hist_div;
            if hist_div > 0 {
                // capture history は読むだけで更新しないので、上の MovePicker の手順の前提は崩れない。
                // SAFETY: history は worker 単位で、単一スレッドからしか触らない。
                let hist = unsafe { ctx.history.as_ref_unchecked() }
                    .capture_history
                    .get_with_captured_piece(mv.moved_piece_after(), mv.to(), pos.piece_on(mv.to()))
                    as i32;
                see_margin += hist / hist_div;
            }
            if !pos.see_ge(mv, Value::new(-see_margin)) {
                inc_stat!(st, qs_see_margin_pruned);
                continue;
            }
        }

        // SAFETY: ply < MAX_PLY < STACK_SIZE。
        unsafe { st.stack.get_unchecked_mut(ply as usize) }.current_move = mv;

        // 実際に探索された手をカウント
        inc_stat!(st, qs_moves_searched);

        let prefetch_history = mv.is_normal();
        if prefetch_history {
            super::search_helpers::prefetch_child_continuation(st, ply, mv);
        }
        do_move_and_push(st, pos, mv, gives_check, ctx.tt, ctx.eval_hash);
        if prefetch_history {
            ctx.shared.prefetch_child_history(pos, mv);
        }

        // PASS は to()/moved_piece_after() が未定義のため、null move と同様に扱う
        if mv.is_pass() {
            clear_cont_history_for_null(st, ctx, ply);
        } else {
            let cont_hist_pc = mv.moved_piece_after();
            let cont_hist_to = mv.to();
            set_cont_history_for_move(st, ctx, ply, in_check, capture, cont_hist_pc, cont_hist_to);
        }

        let value = -qsearch::<NT>(st, ctx, pos, -beta, -alpha, ply + 1, limits, time_manager);

        nnue_pop(st);
        pos.undo_move(mv);

        if st.abort {
            return Value::ZERO;
        }

        if value > best_value {
            best_value = value;

            if value > alpha {
                // value > alpha のときのみ bestMove を更新
                best_move = mv;
                if pv_node {
                    st.pv_table.update(ply as usize, mv);
                }

                if value >= beta {
                    break;
                }
                // fail-high しなかった場合のみ alpha を更新する。
                alpha = value;
            }
        }
    }

    // 打ち切りにより capture/evasion の生成ステージへ到達しなかったノードを数える。
    // 逐次化で省けた指し手生成・スコアリング・ソートの発生率を示す。
    #[cfg(feature = "search-stats")]
    {
        if matches!(mp.stage(), Stage::QCaptureInit | Stage::EvasionInit) {
            st.stats.qs_movegen_skipped += 1;
        }
    }

    if in_check && move_count == 0 {
        return Value::mated_in(ply);
    }

    if !best_value.is_mate_score() && best_value > beta {
        best_value = Value::new((best_value.raw() + beta.raw()) / 2);
    }

    // qsearchの結果は Exact としては保存しない。
    let bound = if best_value >= beta {
        Bound::Lower
    } else {
        Bound::Upper
    };

    // pvHitを使用
    #[cfg(feature = "tt-trace")]
    let allow_write =
        ctx.allow_tt_write && helper_tt_write_enabled_for_depth(ctx.thread_id, bound, DEPTH_QS);
    #[cfg(not(feature = "tt-trace"))]
    let allow_write = ctx.allow_tt_write;
    if allow_write
        && tt_result.write(
            key,
            value_to_tt(best_value, ply),
            pv_hit,
            bound,
            DEPTH_QS,
            best_move,
            unadjusted_static_eval,
            ctx.tt.generation(),
        )
    {
        #[cfg(feature = "tt-trace")]
        maybe_trace_tt_write(TtWriteTrace {
            stage: "qsearch_store",
            thread_id: ctx.thread_id,
            ply,
            key,
            depth: DEPTH_QS,
            bound,
            is_pv: pv_hit,
            tt_move: best_move,
            stored_value: value_to_tt(best_value, ply),
            eval: unadjusted_static_eval,
            root_move: if ply >= 1 {
                st.stack[0].current_move
            } else {
                Move::NONE
            },
        });
        inc_stat_by_depth!(st, tt_write_by_depth, 0);
        save_move_order_hint(ctx.tt, pos, ctx.tune_params, best_move);
    }

    best_value
}
