//! 時間管理のテスト

use crate::search::{DEFAULT_MAX_MOVES_TO_DRAW, LimitsType, TimeManagement, TimeOptions};
use crate::time::Instant;
use crate::types::Color;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

fn create_time_manager() -> TimeManagement {
    TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)))
}

/// Ponder中はtotalTime超過でもstop_on_ponderhitを立てるだけ
#[test]
fn test_apply_iteration_timing_sets_stop_on_ponderhit() {
    let mut tm = create_time_manager();
    let mut limits = LimitsType::new();
    limits.time[Color::Black.index()] = 5000;
    limits.ponder = true;
    limits.set_start_time();
    tm.init(&limits, Color::Black, 0, DEFAULT_MAX_MOVES_TO_DRAW);
    tm.reset_search_end();

    tm.apply_iteration_timing(1600, 1200.0, 0.0, 12);

    assert!(tm.stop_on_ponderhit(), "ponder中は stop_on_ponderhit が立つべき");
    assert_eq!(tm.search_end(), 0, "ponder中は search_end を設定しない");

    // ponder中はnodesEffort経路でもsearch_endを設定しない
    tm.reset_search_end();
    tm.apply_iteration_timing(1200, 1000.0, 98000.0, 12);
    assert_eq!(tm.search_end(), 0);
}

/// movetime指定ではsearch_endが設定され、経過時間で停止する
#[test]
fn test_movetime_sets_search_end_and_stop() {
    let mut tm = create_time_manager();
    let mut limits = LimitsType::new();
    limits.movetime = 50;
    limits.start_time = Some(Instant::now() - Duration::from_millis(60));

    tm.init(&limits, Color::Black, 0, DEFAULT_MAX_MOVES_TO_DRAW);

    assert_eq!(tm.search_end(), 50, "movetime指定時はsearch_endが設定される");
    assert!(tm.should_stop(1), "movetime超過で停止する");
}

/// 秒読み判定: 秒読みに突入（持ち時間が秒読みの1.2倍未満）
#[test]
fn test_final_push_byoyomi_entry() {
    let mut tm = create_time_manager();

    let mut limits = LimitsType::new();
    limits.time[Color::Black.index()] = 5000; // 5秒
    limits.byoyomi[Color::Black.index()] = 10000; // 10秒
    limits.inc[Color::Black.index()] = 0;
    limits.set_start_time();

    tm.init(&limits, Color::Black, 1, 512);

    // 5000 < 10000 * 1.2 (12000) なので isFinalPush = true
    assert!(tm.is_final_push(), "持ち時間5秒 < 秒読み10秒×1.2 → isFinalPush");

    // minimumTime = optimumTime = maximumTime = byoyomi + time_left
    // ただし round_up() と remain_time でクランプされる
    // 秒読みモードでは network_delay (120) を使用:
    // remain_time = 5000 + 10000 - 120 = 14880
    assert_eq!(tm.minimum(), 14880);
    assert_eq!(tm.optimum(), 14880);
    assert_eq!(tm.maximum(), 14880);
}

#[test]
fn round_up_boundaries_and_remaining_budget() {
    let mut tm = create_time_manager();
    for (full_second, minimum, delay, delay2, remaining, requested, expected) in [
        (true, 2000, 120, 1120, 100000, 5500, 5880),
        (true, 2000, 120, 1120, 100000, 1500, 1880),
        (true, 2000, 120, 1120, 100000, 1, 1880),
        (true, 1000, 120, 1120, 100000, 1, 880),
        (true, 2000, 500, 1500, 100000, 2600, 3500),
        (true, 2000, 120, 1120, 5000, 10000, 3880),
        (false, 2000, 0, 0, 5000, 300, 300),
        (false, 2000, 0, 0, 5000, 10000, 5000),
    ] {
        tm.set_options(&TimeOptions {
            minimum_thinking_time: minimum,
            network_delay: delay,
            network_delay2: delay2,
            slow_mover: 100,
            usi_ponder: false,
            stochastic_ponder: false,
            round_up_to_full_second: full_second,
            nodes_per_ms: 0,
            soft_stop_vote_pct: 0,
        });
        let mut limits = LimitsType::new();
        limits.time[Color::Black.index()] = remaining;
        limits.set_start_time();
        tm.init(&limits, Color::Black, 1, 512);
        assert_eq!(tm.round_up(requested), expected);
    }
}
