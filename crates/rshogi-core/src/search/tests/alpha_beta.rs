//! alpha_beta モジュールのテスト

use std::sync::Arc;

use crate::eval::EvalHash;
use crate::search::alpha_beta::{DepthLivenessState, SearchWorker};
use crate::search::{LimitsType, SearchTuneParams};
use crate::tt::TranspositionTable;

#[test]
fn test_depth_liveness_update_depth_counts_runs_and_enforces_after_activation() {
    let mut liveness = DepthLivenessState::new();
    let (node_thr, run_thr) = (100, 3);

    // root (ply=0) は real child ではないので run は増えない。
    assert_eq!(liveness.update_depth(0, 5, 0, false, node_thr, run_thr), 5);
    assert_eq!(liveness.snapshot_ply(0), (5, 0));

    // 非減少 edge (child depth >= parent entry depth) が連続すると run が積み上がる。
    assert_eq!(liveness.update_depth(200, 5, 1, false, node_thr, run_thr), 5);
    assert_eq!(liveness.snapshot_ply(1), (5, 1));
    assert_eq!(liveness.update_depth(200, 5, 2, false, node_thr, run_thr), 5);
    assert_eq!(liveness.snapshot_ply(2), (5, 2));

    // run が閾値に達すると発火し、以降の実手 child は parent entry depth - 1 に切り詰められる。
    assert_eq!(liveness.update_depth(200, 5, 3, false, node_thr, run_thr), 4);
    assert_eq!(liveness.snapshot_ply(3), (4, 0));
    assert_eq!(liveness.update_depth(200, 5, 4, false, node_thr, run_thr), 3);

    // depth が減る edge では run がリセットされる (発火前の状態で確認)。
    let mut liveness = DepthLivenessState::new();
    liveness.update_depth(0, 5, 0, false, node_thr, run_thr);
    liveness.update_depth(200, 5, 1, false, node_thr, run_thr);
    assert_eq!(liveness.update_depth(200, 4, 2, false, node_thr, run_thr), 4);
    assert_eq!(liveness.snapshot_ply(2), (4, 0));

    // excluded (SE verification) は別 root 扱いで、run にも enforcement にも関与しない。
    let run_before = liveness.snapshot_ply(1);
    assert_eq!(liveness.update_depth(200, 3, 1, true, node_thr, run_thr), 3);
    assert_eq!(liveness.snapshot_ply(1), (3, 0));
    liveness.restore_ply(1, run_before);
    assert_eq!(liveness.snapshot_ply(1), run_before);
}

#[test]
#[cfg_attr(feature = "fixed-search-params", ignore = "探索係数を変えて確かめる")]
fn test_nmp_verification_restores_depth_liveness_in_production_path() {
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    use crate::position::Position;
    use crate::search::alpha_beta::SearchContext;
    use crate::search::pruning::try_null_move_pruning;
    use crate::search::{NodeType, TimeManagement};
    use crate::types::{Bound, Move, Value};

    let tt = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let mut worker = SearchWorker::new(tt, eval_hash, 0, 0, SearchTuneParams::default());
    // r = 1 + 16/32 = 1 にして verification depth 15 >= parent entry 15 の
    // 非減少 same-ply entry を作る (verification root 除外が無いと clamp される設定)。
    worker
        .search_tune_params
        .set_from_usi_name("SPSA_NMP_REDUCTION_BASE", 1)
        .unwrap();
    worker
        .search_tune_params
        .set_from_usi_name("SPSA_NMP_REDUCTION_DEPTH_DIV", 32)
        .unwrap();
    let mut fixed_depth = LimitsType::new();
    fixed_depth.depth = 20;
    worker.prepare_search(&fixed_depth);

    let mut pos = Position::new();
    pos.set_hirate();

    // 外側 move path: root (ply=0) entry 15 と、multi-extension 相当で entry 16 になった
    // NMP ノード自身 (ply=1) を、node 閾値未達 (guard 未発火) の時点で記録する。
    let (node_thr, run_thr) = (100, 1);
    worker.state.nodes = 50;
    worker.state.depth_liveness_update_for_test(15, 0, node_thr, run_thr);
    worker.state.depth_liveness_update_for_test(16, 1, node_thr, run_thr);
    let outer = worker.state.depth_liveness_snapshot(1).unwrap();
    assert_eq!(outer, (16, 1));
    // null search 中に node 閾値を跨いだ状況を再現する。
    worker.state.nodes = 200;

    let ctx = SearchContext {
        tt: &worker.tt,
        eval_hash: &worker.eval_hash,
        history: &worker.history,
        shared: &worker.shared_histories,
        cont_history_sentinel: worker.cont_history_sentinel,
        generate_all_legal_moves: worker.generate_all_legal_moves,
        max_moves_to_draw: worker.max_moves_to_draw,
        thread_id: worker.thread_id,
        allow_tt_write: worker.allow_tt_write,
        tune_params: worker.search_tune_params.search_ref(),
        reductions: &worker.reductions,
        draw_value_table: worker.draw_value_table,
        entering_king_rule: worker.entering_king_rule,
    };
    let mut time_manager =
        TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));

    // depth >= nmp_verification_depth_threshold かつ null search が beta を上回る状況を作り、
    // verification search (同一 ply の再帰) まで到達させる。margin は depth 16 の既定
    // パラメータで負になるため、static_eval は beta より十分高くしておく。
    let beta = Value::new(100);
    let static_eval = Value::new(1000);
    let depth = 16;
    let calls = Cell::new(0);
    let verification_snapshot = Cell::new(None);
    let outcome = try_null_move_pruning::<{ NodeType::NonPV as u8 }, _>(
        &mut worker.state,
        &ctx,
        &mut pos,
        depth,
        beta,
        1,
        true,
        false,
        static_eval,
        false,
        Move::NONE,
        Value::NONE,
        Bound::None,
        0,
        &fixed_depth,
        &mut time_manager,
        |st, _ctx, _pos, child_depth, _alpha, _beta, ply, _cut_node, _limits, _tm| {
            calls.set(calls.get() + 1);
            if ply == 1 {
                // verification search: 実際の search_node と同様に同一 ply の追跡を更新する。
                assert_eq!(child_depth, 15, "r=1 で verification depth は 15 のはず");
                let entered =
                    st.depth_liveness_update_for_test(child_depth, ply, node_thr, run_thr);
                assert_eq!(
                    entered, child_depth,
                    "verification root は非減少 same-ply entry でも clamp されないこと"
                );
                verification_snapshot.set(st.depth_liveness_snapshot(1));
                beta
            } else {
                -beta
            }
        },
    );

    assert_eq!(calls.get(), 2, "null search と verification search の両方を通ること");
    assert!(
        outcome.cutoff.is_some(),
        "verification が beta を上回れば NMP cutoff が成立すること"
    );
    let corrupted = verification_snapshot.get().unwrap();
    assert_ne!(corrupted, outer, "verification search は同一 ply の追跡を実際に上書きすること");
    assert_eq!(
        worker.state.depth_liveness_snapshot(1).unwrap(),
        outer,
        "try_null_move_pruning は verification 後に外側 ply の追跡を復元すること"
    );
    assert!(
        !worker.state.depth_liveness_is_active_for_test(),
        "verification entry を発火点にしないこと"
    );
}

#[test]
#[cfg_attr(feature = "fixed-search-params", ignore = "探索係数を変えて確かめる")]
fn test_nmp_qsearch_verification_leaves_no_stale_mark() {
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    use crate::position::Position;
    use crate::search::alpha_beta::SearchContext;
    use crate::search::pruning::try_null_move_pruning;
    use crate::search::{NodeType, TimeManagement};
    use crate::types::{Bound, Move, Value};

    let tt = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let mut worker = SearchWorker::new(tt, eval_hash, 0, 0, SearchTuneParams::default());
    // r = 32 で verification depth を負にし、search_node が liveness 更新前に
    // qsearch へ早期 return する経路を作る (マークが消費されない状況)。
    worker
        .search_tune_params
        .set_from_usi_name("SPSA_NMP_REDUCTION_BASE", 32)
        .unwrap();
    worker
        .search_tune_params
        .set_from_usi_name("SPSA_NMP_REDUCTION_DEPTH_DIV", 32)
        .unwrap();
    let mut fixed_depth = LimitsType::new();
    fixed_depth.depth = 20;
    worker.prepare_search(&fixed_depth);

    let mut pos = Position::new();
    pos.set_hirate();

    let (node_thr, run_thr) = (100, 1);
    worker.state.nodes = 50;
    worker.state.depth_liveness_update_for_test(15, 0, node_thr, run_thr);
    worker.state.depth_liveness_update_for_test(16, 1, node_thr, run_thr);
    worker.state.nodes = 200;

    let ctx = SearchContext {
        tt: &worker.tt,
        eval_hash: &worker.eval_hash,
        history: &worker.history,
        shared: &worker.shared_histories,
        cont_history_sentinel: worker.cont_history_sentinel,
        generate_all_legal_moves: worker.generate_all_legal_moves,
        max_moves_to_draw: worker.max_moves_to_draw,
        thread_id: worker.thread_id,
        allow_tt_write: worker.allow_tt_write,
        tune_params: worker.search_tune_params.search_ref(),
        reductions: &worker.reductions,
        draw_value_table: worker.draw_value_table,
        entering_king_rule: worker.entering_king_rule,
    };
    let mut time_manager =
        TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));

    let beta = Value::new(100);
    let static_eval = Value::new(1000);
    let calls = Cell::new(0);
    let outcome = try_null_move_pruning::<{ NodeType::NonPV as u8 }, _>(
        &mut worker.state,
        &ctx,
        &mut pos,
        16,
        beta,
        1,
        true,
        false,
        static_eval,
        false,
        Move::NONE,
        Value::NONE,
        Bound::None,
        0,
        &fixed_depth,
        &mut time_manager,
        |_st, _ctx, _pos, child_depth, _alpha, _beta, ply, _cut_node, _limits, _tm| {
            calls.set(calls.get() + 1);
            // depth <= 0 の呼び出しは search_node なら liveness 更新前に qsearch へ
            // 早期 return するため、ここでは追跡を触らない。
            assert!(child_depth <= 0, "r=32 で null/verification とも depth は負のはず");
            if ply == 1 { beta } else { -beta }
        },
    );

    assert_eq!(calls.get(), 2);
    assert!(outcome.cutoff.is_some());

    // マークが残留していると、次の実手 child が verification root と誤認され
    // run 判定・enforcement から外れてしまう (発火せず 16 が素通しになる)。
    assert_eq!(
        worker.state.depth_liveness_update_for_test(16, 2, node_thr, run_thr),
        15,
        "verification 後の実手 child は通常どおり追跡され、発火・enforcement されること"
    );
}

#[test]
fn test_both_node_abort_paths_wait_for_ponderhit_or_stop() {
    use crate::search::TimeManagement;
    use crate::search::alpha_beta::SearchState;
    use crate::types::Color;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    for helper_path in [false, true] {
        for mode in 0..3 {
            let stop = Arc::new(AtomicBool::new(false));
            let hit = Arc::new(AtomicBool::new(false));
            let mut tm = TimeManagement::new(Arc::clone(&stop), Arc::clone(&hit));
            let mut limits = LimitsType::new();
            match mode {
                0 => limits.movetime = 1000,
                1 => limits.rtime = 1000,
                _ => limits.time = [60_000; 2],
            }
            limits.ponder = true;
            limits.start_time = Some(Instant::now() - Duration::from_secs(20));
            tm.init(&limits, Color::Black, 0, 256);
            let mut worker = SearchWorker::new(
                Arc::new(TranspositionTable::new(1)),
                Arc::new(EvalHash::new(1)),
                0,
                0,
                SearchTuneParams::default(),
            );
            let mut state = SearchState::new();
            let mut check = |tm: &mut TimeManagement| {
                if helper_path {
                    state.calls_cnt = 1;
                    super::super::search_helpers::check_abort(
                        &mut state,
                        &worker.create_context(),
                        &limits,
                        tm,
                    )
                } else {
                    worker.state.calls_cnt = 1;
                    worker.check_abort(&limits, tm)
                }
            };
            assert!(!check(&mut tm), "ponder中は期限切れでもabortしない");
            // init後に通知することで初期化時の通知競合を混ぜない。
            hit.store(true, Ordering::Relaxed);
            assert!(!check(&mut tm), "hit直後は新しい予算で継続する");
            assert!(!tm.is_pondering());
            stop.store(true, Ordering::Relaxed);
            assert!(check(&mut tm), "stopは固定期限を待たずに反映する");
        }
    }
}
