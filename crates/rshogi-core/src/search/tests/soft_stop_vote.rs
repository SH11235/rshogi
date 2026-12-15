//! 目安時間で止める判定をスレッドの票で決める (`TimeOptions::soft_stop_vote_pct`)。
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::position::Position;
use crate::search::{
    LimitsType, Search, SearchInfo, SoftStopVote, TimeFactorSeed, TimeManagement, TimeOptions,
};
use crate::types::{Color, Move, Value};

const NPMS: u64 = 100;

fn on_large_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn options(soft_stop_vote_pct: u32) -> TimeOptions {
    TimeOptions {
        network_delay: 0,
        network_delay2: 0,
        minimum_thinking_time: 0,
        round_up_to_full_second: false,
        nodes_per_ms: NPMS,
        soft_stop_vote_pct,
        ..TimeOptions::default()
    }
}

fn seed() -> TimeFactorSeed {
    TimeFactorSeed {
        iter_value: [Value::ZERO; 4],
        best_previous_average_score: None,
        previous_time_reduction: 0.85,
    }
}

fn clock() -> LimitsType {
    let mut limits = LimitsType::new();
    limits.time[Color::Black.index()] = 600_000;
    limits
}

fn manager(limits: &LimitsType) -> TimeManagement {
    let mut tm =
        TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    tm.set_options(&options(50));
    tm.init(limits, Color::Black, 1, 256);
    tm
}

#[test]
fn needed_votes_round_up_the_percentage() {
    for (voters, pct, needed) in [
        (4, 50, 2),
        (3, 50, 2),
        (8, 50, 4),
        (2, 100, 2),
        (5, 1, 1),
        (6, 34, 3),
    ] {
        assert_eq!(SoftStopVote::new(voters, pct, seed()).needed(), needed, "{voters} {pct}");
    }
}

#[test]
fn main_waits_for_votes_before_setting_deadline() {
    let vote = Arc::new(SoftStopVote::new(3, 50, seed()));
    let mut main = manager(&clock());
    main.set_soft_stop_vote(Arc::clone(&vote));
    let helper_limits = LimitsType {
        soft_stop_vote: Some(Arc::clone(&vote)),
        ..clock()
    };
    let mut helper = manager(&helper_limits);

    // main の目安時間 (100 ms) を超えても、票が 1 つでは止めない。
    main.publish_nodes(200 * NPMS);
    main.apply_iteration_timing(main.elapsed(), 100.0, 0.0, 5);
    assert_eq!(vote.votes(), 1);
    assert_eq!(main.search_end(), 0);
    assert!(!main.should_stop(6));
    // 同じスレッドは 2 回目の票を入れない。
    main.apply_iteration_timing(main.elapsed(), 100.0, 0.0, 6);
    assert_eq!(vote.votes(), 1);

    // 目安時間に達していない補助スレッドは票を入れない。
    helper.publish_nodes(50 * NPMS);
    helper.vote_if_soft_limit_reached(helper.elapsed(), 100.0, 0.0, 5);
    assert_eq!(vote.votes(), 1);

    helper.publish_nodes(150 * NPMS);
    helper.vote_if_soft_limit_reached(helper.elapsed(), 100.0, 0.0, 5);
    assert_eq!(vote.votes(), 2);

    // 終了時刻を決めるのは main だけ。
    helper.publish_nodes(160 * NPMS);
    assert_eq!(helper.search_end(), 0);

    // main は停止確認で票の到達を拾い、終了時刻を決める。
    main.publish_nodes(210 * NPMS);
    assert_eq!(main.search_end(), 210);
    assert!(main.should_stop_immediately());
}

#[test]
fn manager_without_vote_keeps_main_only_decision() {
    let mut tm = manager(&clock());
    assert!(tm.soft_stop_vote().is_none());
    tm.publish_nodes(200 * NPMS);
    tm.apply_iteration_timing(tm.elapsed(), 100.0, 0.0, 5);
    assert_eq!(tm.search_end(), 200);
}

fn go(threads: usize, pct: u32) -> (Move, u64) {
    let mut pos = Position::new();
    pos.set_hirate();
    let mut search = Search::new(16);
    search.set_num_threads(threads);
    search.set_time_options(options(pct));
    let mut limits = LimitsType::new();
    limits.time[Color::Black.index()] = 3_000;
    let result = search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
    (result.best_move, result.nodes)
}

#[test]
fn single_thread_search_is_unchanged_by_the_option() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let base = go(1, 0);
        assert_ne!(base.0, Move::NONE);
        assert_eq!(go(1, 50), base);
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn multi_thread_search_with_votes_returns_a_move() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        for pct in [50, 100] {
            assert_ne!(go(3, pct).0, Move::NONE);
        }
    });
}
