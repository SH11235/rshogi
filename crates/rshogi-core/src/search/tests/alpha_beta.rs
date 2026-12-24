//! alpha_beta モジュールのテスト

use std::sync::Arc;

use crate::eval::EvalHash;
use crate::search::alpha_beta::{
    DepthLivenessState, SearchWorker, build_reductions, enforce_decreasing_depth, reduction,
    should_activate_depth_liveness,
};
use crate::search::pruning::lmp_limit;
use crate::search::{LimitsType, SearchTuneParams};
use crate::tt::TranspositionTable;

#[test]
fn lmp_limit_follows_options_without_overflow() {
    let default = SearchTuneParams::default();
    for depth in 1..=1000 {
        assert_eq!(lmp_limit(depth, false, &default), i64::from((3 + depth * depth) / 2));
        assert_eq!(lmp_limit(depth, true, &default), i64::from(3 + depth * depth));
    }
    let tuned = SearchTuneParams {
        lmp_base: 5,
        lmp_depth_sq_num: 512,
        ..default
    };
    assert_eq!(lmp_limit(4, true, &tuned), 13);
    assert_eq!(lmp_limit(4, false, &tuned), 6);
    let largest = SearchTuneParams {
        lmp_depth_sq_num: 8192,
        ..default
    };
    assert_eq!(lmp_limit(100_000, true, &largest), 80_000_000_003);
}

#[test]
fn test_abort_countdown_and_sticky_stop() {
    use crate::search::TimeManagement;
    use crate::search::alpha_beta::SearchState;
    use crate::search::search_helpers::check_abort;
    use std::sync::atomic::AtomicBool;

    let worker = SearchWorker::new(
        Arc::new(TranspositionTable::new(1)),
        Arc::new(EvalHash::new(1)),
        0,
        0,
        SearchTuneParams::default(),
    );
    let ctx = worker.create_context();
    let mut state = SearchState::new();
    let mut tm =
        TimeManagement::new(Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
    let limits = LimitsType::new();
    state.calls_cnt = 2;
    assert!(!check_abort(&mut state, &ctx, &limits, &mut tm));
    assert_eq!(state.calls_cnt, 1);
    assert!(check_abort(&mut state, &ctx, &limits, &mut tm));
    assert_eq!(state.calls_cnt, 512);
    assert!(state.abort);
    assert!(check_abort(&mut state, &ctx, &limits, &mut tm));
    assert_eq!(state.calls_cnt, 512);
}

#[test]
fn test_node_budget_respects_ponder_and_external_stop() {
    use crate::search::{TimeManagement, alpha_beta::SearchState};
    use crate::types::Color;
    use std::sync::atomic::{AtomicBool, Ordering};

    for split_path in [false, true] {
        for thread_id in [0, 1] {
            for mode in 0..3 {
                let stop = Arc::new(AtomicBool::new(false));
                let hit = Arc::new(AtomicBool::new(false));
                let limits = LimitsType {
                    nodes: 100,
                    ponder: mode != 0,
                    ..LimitsType::new()
                };
                let mut tm = TimeManagement::new(Arc::clone(&stop), Arc::clone(&hit));
                tm.init(&limits, Color::Black, 0, 256);
                let mut worker = SearchWorker::new(
                    Arc::new(TranspositionTable::new(1)),
                    Arc::new(EvalHash::new(1)),
                    0,
                    thread_id,
                    SearchTuneParams::default(),
                );
                let mut state = SearchState::new();
                state.nodes = limits.nodes;
                worker.state.nodes = limits.nodes;
                let mut check = |tm: &mut TimeManagement| {
                    if split_path {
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
                if mode == 0 {
                    assert!(check(&mut tm), "通常探索はノード上限で停止する");
                    continue;
                }
                assert!(!check(&mut tm), "ponder 中はノード上限で停止しない");
                if mode == 1 {
                    hit.store(true, Ordering::Relaxed);
                    assert!(!check(&mut tm));
                    if thread_id == 0 {
                        assert!(!tm.is_pondering());
                        assert!(check(&mut tm), "hit 後は既に消費したノード予算で停止する");
                        continue;
                    }
                    assert!(hit.load(Ordering::Relaxed), "helper は main の通知を消費しない");
                }
                stop.store(true, Ordering::Relaxed);
                assert!(check(&mut tm), "ponder 中も外部 stop は有効");
            }
        }
    }
}

#[test]
fn test_reduction_bounds() {
    // 境界値テスト
    let tune = SearchTuneParams::default();
    let reductions = build_reductions(tune.lmr_table_coeff);
    let root_delta = 64;
    let delta = 32;
    assert_eq!(reduction(&reductions, &tune, true, 0, 0, delta, root_delta), 0); // depth=0, mc=0 は計算外
    assert!(reduction(&reductions, &tune, true, 63, 63, delta, root_delta) / 1024 < 64);
    assert!(reduction(&reductions, &tune, false, 63, 63, delta, root_delta) / 1024 < 64);
}

/// depth/move_countが大きい場合にreductionが正の値を返すことを確認
#[test]
fn test_reduction_returns_nonzero_for_large_values() {
    let tune = SearchTuneParams::default();
    let reductions = build_reductions(tune.lmr_table_coeff);
    let root_delta = 64;
    let delta = 32;
    // 深い探索で多くの手を試した場合、reductionは正の値であるべき
    let r = reduction(&reductions, &tune, false, 10, 10, delta, root_delta) / 1024;
    assert!(
        r > 0,
        "reduction should return positive value for depth=10, move_count=10, got {r}"
    );

    // improving=trueの場合は若干小さい値になる
    let r_imp = reduction(&reductions, &tune, true, 10, 10, delta, root_delta) / 1024;
    assert!(r >= r_imp, "non-improving should have >= reduction than improving");
}

#[test]
fn test_reduction_extremes_no_overflow() {
    let tune = SearchTuneParams::default();
    let reductions = build_reductions(tune.lmr_table_coeff);
    // 最大depth/mcでもオーバーフローせずに値が得られることを確認
    let delta = 0;
    let root_delta = 1;
    let r = reduction(&reductions, &tune, false, 63, 63, delta, root_delta);
    assert!(
        (0..i32::MAX / 2).contains(&r),
        "reduction extreme should be in safe range, got {r}"
    );
}

#[test]
fn test_reduction_zero_root_delta_clamped() {
    let tune = SearchTuneParams::default();
    let reductions = build_reductions(tune.lmr_table_coeff);
    // root_delta=0 を渡しても内部で1にクランプされることを確認
    let r = reduction(&reductions, &tune, false, 10, 10, 0, 0) / 1024;
    assert!(r >= 0, "reduction should clamp root_delta to >=1 even when 0 is passed");
}

#[test]
fn test_depth_liveness_activation_requires_node_and_run_thresholds() {
    assert!(!should_activate_depth_liveness(99_999, 0, 8, 100_000, 8));
    assert!(!should_activate_depth_liveness(100_000, 0, 7, 100_000, 8));
    assert!(should_activate_depth_liveness(100_000, 0, 8, 100_000, 8));

    // root search が go の途中から始まっても、試行内の消費 node だけを数える。
    assert!(!should_activate_depth_liveness(149_999, 50_000, 8, 100_000, 8));
    assert!(should_activate_depth_liveness(150_000, 50_000, 8, 100_000, 8));

    // どちらかの閾値が0なら同一バイナリの無効化条件になる。
    assert!(!should_activate_depth_liveness(u64::MAX, 0, 256, 0, 8));
    assert!(!should_activate_depth_liveness(u64::MAX, 0, 256, 100_000, 0));
}

#[test]
fn test_depth_liveness_enforces_strict_progress_only_after_activation() {
    assert_eq!(enforce_decreasing_depth(5, 4, false), 5);
    assert_eq!(enforce_decreasing_depth(4, 4, false), 4);
    assert_eq!(enforce_decreasing_depth(5, 4, true), 3);
    assert_eq!(enforce_decreasing_depth(4, 4, true), 3);
    assert_eq!(enforce_decreasing_depth(2, 4, true), 2);
    assert_eq!(enforce_decreasing_depth(1, 1, true), 0);
}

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
fn test_depth_liveness_verification_snapshot_restores_outer_path() {
    let mut liveness = DepthLivenessState::new();
    let (node_thr, run_thr) = (100, 8);

    liveness.update_depth(0, 16, 0, false, node_thr, run_thr);
    liveness.update_depth(200, 15, 1, false, node_thr, run_thr);
    let outer = liveness.snapshot_ply(1);
    assert_eq!(outer, (15, 0));

    // NMP verification は excluded_move を立てずに同一 ply で浅い depth を再探索し、
    // 追跡フィールドを上書きする。
    liveness.update_depth(200, 4, 1, false, node_thr, run_thr);
    assert_eq!(liveness.snapshot_ply(1), (4, 0));

    // 復元しないと、外側の子 (ply=2, depth=14) が entry depth 4 と比較され
    // 偽の非減少 edge として run を進めてしまう。
    liveness.update_depth(200, 14, 2, false, node_thr, run_thr);
    assert_eq!(liveness.snapshot_ply(2), (14, 1));

    liveness.restore_ply(1, outer);
    assert_eq!(liveness.snapshot_ply(1), (15, 0));
    liveness.update_depth(200, 14, 2, false, node_thr, run_thr);
    assert_eq!(liveness.snapshot_ply(2), (14, 0));
}

#[test]
fn test_depth_liveness_verification_root_mark_skips_run_and_enforcement() {
    let mut liveness = DepthLivenessState::new();
    let (node_thr, run_thr) = (100, 1);

    // 発火前 (node 閾値未達) に multi-extension 相当の非減少 edge で entry 16 > parent 15 を作る。
    liveness.update_depth(50, 15, 0, false, node_thr, run_thr);
    assert_eq!(liveness.update_depth(50, 16, 1, false, node_thr, run_thr), 16);
    assert_eq!(liveness.snapshot_ply(1), (16, 1));

    // node 閾値超過後の same-ply verification entry (depth 15 >= parent entry 15)。
    // mark が無いと非減少 edge と誤認され、ここが最初の発火点になって 14 へ clamp される。
    liveness.mark_same_ply_verification_root();
    assert_eq!(
        liveness.update_depth(200, 15, 1, false, node_thr, run_thr),
        15,
        "mark 付き verification root は run 判定・enforcement の対象外"
    );
    assert_eq!(liveness.snapshot_ply(1), (15, 0));

    // verification entry で guard が発火していないことを、node 閾値未達の非減少 edge が
    // clamp されない (発火済みなら閾値によらず enforcement される) ことで確認する。
    assert_eq!(
        liveness.update_depth(50, 15, 2, false, node_thr, run_thr),
        15,
        "verification root では guard は発火しない"
    );
    // mark は一回性: 上の ply=2 entry は通常の実手 child として run が数えられている。
    assert_eq!(liveness.snapshot_ply(2), (15, 1));
}

#[test]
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
        tune_params: &worker.search_tune_params,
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
        tune_params: &worker.search_tune_params,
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

/// null move の子の探索に渡された (depth, alpha, beta) と呼び出し回数。
struct NmpProbe {
    outcome: crate::search::pruning::NullMoveOutcome,
    calls: usize,
    first_child: Option<(i32, crate::types::Value, crate::types::Value)>,
    fail_high_count: i32,
}

/// null move を試すノードの条件。
#[derive(Clone, Copy)]
struct NmpCase {
    ply: i32,
    depth: i32,
    beta: crate::types::Value,
    static_eval: crate::types::Value,
    tt: (crate::types::Value, crate::types::Bound, i32),
    prior_fail_high_count: i32,
}

impl NmpCase {
    fn new(ply: i32, static_eval: i32) -> Self {
        Self {
            ply,
            depth: 8,
            beta: crate::types::Value::new(100),
            static_eval: crate::types::Value::new(static_eval),
            tt: (crate::types::Value::NONE, crate::types::Bound::None, 0),
            prior_fail_high_count: 0,
        }
    }
}

/// `try_null_move_pruning` を 1 回呼ぶ。子の探索は `child_value` (子の手番から見た値) を返す。
fn run_null_move(
    options: &[(&str, i32)],
    case: NmpCase,
    child_value: crate::types::Value,
) -> NmpProbe {
    let NmpCase {
        ply,
        depth,
        beta,
        static_eval,
        tt,
        prior_fail_high_count,
    } = case;
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    use crate::position::Position;
    use crate::search::alpha_beta::SearchContext;
    use crate::search::pruning::try_null_move_pruning;
    use crate::search::{NodeType, TimeManagement};
    use crate::types::Move;

    let tt_table = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let mut worker = SearchWorker::new(tt_table, eval_hash, 0, 0, SearchTuneParams::default());
    for (name, value) in options {
        worker.search_tune_params.set_from_usi_name(name, *value).unwrap();
    }
    let mut fixed_depth = LimitsType::new();
    fixed_depth.depth = 20;
    worker.prepare_search(&fixed_depth);
    worker.state.nmp_fail_high_count[ply as usize] = prior_fail_high_count;

    let mut pos = Position::new();
    pos.set_hirate();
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
        tune_params: &worker.search_tune_params,
        reductions: &worker.reductions,
        draw_value_table: worker.draw_value_table,
        entering_king_rule: worker.entering_king_rule,
    };
    let mut time_manager =
        TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));

    let calls = Cell::new(0);
    let first_child = Cell::new(None);
    let outcome = try_null_move_pruning::<{ NodeType::NonPV as u8 }, _>(
        &mut worker.state,
        &ctx,
        &mut pos,
        depth,
        beta,
        ply,
        true,
        false,
        static_eval,
        false,
        Move::NONE,
        tt.0,
        tt.1,
        tt.2,
        &fixed_depth,
        &mut time_manager,
        |_st, _ctx, _pos, child_depth, alpha, child_beta, _ply, _cut_node, _limits, _tm| {
            calls.set(calls.get() + 1);
            if first_child.get().is_none() {
                first_child.set(Some((child_depth, alpha, child_beta)));
            }
            child_value
        },
    );
    NmpProbe {
        outcome,
        calls: calls.get(),
        first_child: first_child.get(),
        fail_high_count: worker.state.nmp_fail_high_count[ply as usize],
    }
}

#[test]
fn test_nmp_near_miss_reduces_depth_only_when_enabled() {
    use crate::types::Value;

    let case = NmpCase::new(2, 1000);
    // null move の値 = -child_value = beta - 10 (僅差の失敗)
    let child = -(case.beta - Value::new(10));
    let off = run_null_move(&[], case, child);
    assert_eq!(off.calls, 1);
    assert!(off.outcome.cutoff.is_none());
    assert!(!off.outcome.reduce_depth);

    let opts = [("SPSA_NMP_NEAR_MISS_MARGIN", 57)];
    let on = run_null_move(&opts, case, child);
    assert!(on.outcome.cutoff.is_none());
    assert!(on.outcome.reduce_depth);

    // 幅ちょうどは減らし、幅の外や depth 1 では減らさない
    let edge = run_null_move(&opts, case, -(case.beta - Value::new(57)));
    assert!(edge.outcome.reduce_depth);
    let outside = run_null_move(&opts, case, -(case.beta - Value::new(58)));
    assert!(!outside.outcome.reduce_depth);
    let depth_one = run_null_move(&opts, NmpCase { depth: 1, ..case }, child);
    assert!(!depth_one.outcome.reduce_depth);
}

#[test]
fn test_nmp_prior_fail_high_bonus_widens_condition_and_counts_cutoffs() {
    use crate::types::Value;

    // depth 8 の既定の margin は 18*8 - 390 = -246 なので、静的評価 300 (beta 100) では試さない。
    let case = NmpCase {
        prior_fail_high_count: 2,
        ..NmpCase::new(2, 300)
    };
    let fail_high = -(case.beta + Value::new(10));
    let off = run_null_move(&[], case, fail_high);
    assert_eq!(off.calls, 0);

    let opts = [("SPSA_NMP_PRIOR_FH_BONUS", 50)];
    let on = run_null_move(&opts, case, fail_high);
    assert_eq!(on.calls, 1);
    assert!(on.outcome.cutoff.is_some());
    assert_eq!(on.fail_high_count, 3, "fail high で回数が増えること");

    let low = run_null_move(&opts, case, -(case.beta - Value::new(100)));
    assert_eq!(low.fail_high_count, 2);
}

#[test]
fn test_nmp_eval_reduction_is_capped_by_half_ply() {
    use crate::types::Value;

    let case = NmpCase::new(4, 1100);
    let fail_low = -(case.beta - Value::new(100));
    // 既定の r = 7 + 8/3 = 9
    let off = run_null_move(&[], case, fail_low);
    assert_eq!(off.first_child.unwrap().0, 8 - 9);

    // (1100 - 100) / 256 = 3 を ply/2 = 2 で切る
    let opts = [("SPSA_NMP_EVAL_DIV", 256)];
    let on = run_null_move(&opts, case, fail_low);
    assert_eq!(on.first_child.unwrap().0, 8 - 11);
    let shallow_ply = run_null_move(&opts, NmpCase::new(2, 1100), fail_low);
    assert_eq!(shallow_ply.first_child.unwrap().0, 8 - 10);
}

#[test]
fn test_nmp_tt_bound_lowers_null_window_only_when_enabled() {
    use crate::types::{Bound, Value};

    let case = NmpCase {
        tt: (Value::new(50), Bound::Lower, 8),
        ..NmpCase::new(2, 1000)
    };
    let child = -Value::new(60);
    let off = run_null_move(&[], case, child);
    assert_eq!(off.first_child.unwrap().1, -case.beta);
    assert!(off.outcome.cutoff.is_none());

    let opts = [("SPSA_NMP_TT_BOUND", 1)];
    let on = run_null_move(&opts, case, child);
    let (_, alpha, child_beta) = on.first_child.unwrap();
    assert_eq!((alpha, child_beta), (-Value::new(50), -Value::new(49)));
    assert_eq!(on.outcome.cutoff, Some(Value::new(60)), "境界 50 を超えた値を返すこと");

    // 上界・浅い値・beta 以上・負けの値・値なしは境界にしない
    for tt in [
        (Value::new(50), Bound::Upper, 8),
        (Value::new(50), Bound::Lower, 5),
        (Value::new(100), Bound::Lower, 8),
        (Value::mated_in(10), Bound::Lower, 8),
        (Value::NONE, Bound::Lower, 8),
    ] {
        let probe = run_null_move(&opts, NmpCase { tt, ..case }, child);
        assert_eq!(probe.first_child.unwrap().1, -case.beta);
    }
}

#[test]
fn test_lmr_laterality_and_critical_ply_follow_the_path() {
    use crate::search::alpha_beta::SearchState;

    let mut state = SearchState::new();
    // 根の 5 手目 (ilog2(5) - 1 = 1)、ply 1 の 9 手目 (+2)、ply 2 の 1 手目 (+0)
    state.set_lmr_laterality(0, 5);
    state.set_lmr_laterality(1, 9);
    state.set_lmr_laterality(2, 1);
    assert_eq!(&state.lmr_laterality[..3], &[1, 3, 3]);
    // move_count 0 (ProbCut などの手) は親の値を引き継ぐ
    state.set_lmr_laterality(1, 0);
    assert_eq!(state.lmr_laterality[1], 1);

    state.critical_ply[0] = 0;
    state.set_child_critical_ply(0, true);
    state.set_child_critical_ply(1, true);
    assert_eq!(state.critical_ply[2], 0);
    state.set_child_critical_ply(2, false);
    assert_eq!(state.critical_ply[3], 3);
    state.set_child_critical_ply(3, true);
    assert_eq!(state.critical_ply[4], 3);
}

#[test]
fn test_static_eval_sum_treats_missing_eval_as_zero() {
    use crate::search::eval_helpers::static_eval_sum;
    use crate::types::Value;

    assert_eq!(static_eval_sum(Value::new(120), Value::new(-30)), 90);
    // 王手の局面 (静的評価が NONE) が親でも子でも、和で相手の評価の悪化を判定しない。
    assert_eq!(static_eval_sum(Value::new(120), Value::NONE), 0);
    assert_eq!(static_eval_sum(Value::NONE, Value::new(120)), 0);
    assert_eq!(static_eval_sum(Value::NONE, Value::NONE), 0);
}

#[test]
fn test_tt_value_exceeds_is_false_without_tt_value() {
    use crate::search::eval_helpers::tt_value_exceeds;
    use crate::types::Value;

    assert!(tt_value_exceeds(Value::new(10), Value::new(0)));
    assert!(!tt_value_exceeds(Value::new(0), Value::new(0)));
    assert!(!tt_value_exceeds(Value::NONE, Value::new(0)));
    assert!(!tt_value_exceeds(Value::NONE, -Value::INFINITE));
}

#[test]
fn test_depth_liveness_state_is_reset_for_each_go() {
    let tt = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let mut worker = SearchWorker::new(tt, eval_hash, 0, 0, SearchTuneParams::default());
    let mut fixed_depth = LimitsType::new();
    fixed_depth.depth = 15;

    assert!(!worker.state.depth_liveness_is_enabled());
    worker.prepare_search(&fixed_depth);

    assert!(worker.state.depth_liveness_is_enabled());
    worker.state.set_depth_liveness_active_for_test(true);
    assert!(worker.state.depth_liveness_is_active_for_test());
    worker.prepare_search(&fixed_depth);

    assert!(worker.state.depth_liveness_is_enabled());
    assert!(!worker.state.depth_liveness_is_active_for_test());

    let mut node_limited = fixed_depth;
    node_limited.nodes = 100_000;
    worker.prepare_search(&node_limited);
    assert!(!worker.state.depth_liveness_is_enabled());
}

#[test]
fn test_sentinel_initialization() {
    // SearchWorker作成時にsentinelが正しく初期化されることを確認
    let tt = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let worker = SearchWorker::new(tt, eval_hash, 0, 0, SearchTuneParams::default());

    // sentinelポインタがdanglingではなく、実際のテーブルを指していることを確認
    let sentinel = worker.cont_history_sentinel;
    let correction_sentinel = worker.cont_correction_sentinel;
    // NonNullはnullにならないことが保証されているので、
    // 代わりにsafeにderefできることを確認（ポインタが有効なメモリを指していること）
    let sentinel_ref = unsafe { sentinel.as_ref() };
    // PieceToHistoryテーブルは初期値(-529)で初期化されているはず
    assert_eq!(
        sentinel_ref.get(crate::types::Piece::B_PAWN, crate::types::Square::SQ_11),
        crate::search::history::CONTINUATION_HISTORY_INIT,
        "sentinel table should be initialized with YO-standard value"
    );
    // correction historyのsentinelは初期値8を持つ。
    assert_eq!(
        unsafe {
            crate::search::history::CorrectionHistory::continuation_value_from_table(
                correction_sentinel,
                crate::types::Piece::B_PAWN,
                crate::types::Square::SQ_11,
            )
        },
        8
    );

    // 全てのスタックエントリがsentinelで初期化されていることを確認
    for (i, stack) in worker.state.stack.iter().enumerate() {
        assert_eq!(
            stack.cont_history_ptr, sentinel,
            "stack[{i}].cont_history_ptr should be initialized to sentinel"
        );
        assert_eq!(
            stack.cont_correction_ptr, correction_sentinel,
            "stack[{i}].cont_correction_ptr should be initialized to sentinel"
        );
    }

    // 未使用だったusize slotをpointerへ置き換えるため、hot Stackのfootprintは増やさない。
    assert_eq!(std::mem::size_of::<crate::search::Stack>(), 56);
}

#[test]
fn test_cont_correction_pointer_tracks_move_and_null() {
    let tt = Arc::new(TranspositionTable::new(16));
    let eval_hash = Arc::new(EvalHash::new(1));
    let mut worker = SearchWorker::new(tt, eval_hash, 0, 0, SearchTuneParams::default());
    let piece = crate::types::Piece::B_SILVER;
    let to = crate::types::Square::SQ_55;

    worker.set_cont_history_for_move(3, false, false, piece, to);
    let expected = {
        let history = unsafe { worker.history.as_ref_unchecked() };
        std::ptr::NonNull::from(history.correction_history.continuation_table(piece, to))
    };
    assert_eq!(worker.state.stack[3].cont_correction_ptr, expected);

    worker.clear_cont_history_for_null(3);
    assert_eq!(worker.state.stack[3].cont_correction_ptr, worker.cont_correction_sentinel);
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
