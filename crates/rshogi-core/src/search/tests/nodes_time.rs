//! 局面数で数える時計 (`TimeOptions::nodes_per_ms`)。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::position::Position;
use crate::search::{LimitsType, Search, SearchInfo, SearchResult, TimeManagement, TimeOptions};
use crate::types::{Color, Move};

const NPMS: u64 = 100;

fn on_large_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn options(nodes_per_ms: u64) -> TimeOptions {
    TimeOptions {
        network_delay: 0,
        network_delay2: 0,
        minimum_thinking_time: 0,
        round_up_to_full_second: false,
        nodes_per_ms,
        ..TimeOptions::default()
    }
}

fn manager(opts: &TimeOptions, limits: &LimitsType) -> TimeManagement {
    let mut tm =
        TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    tm.set_options(opts);
    tm.init(limits, Color::Black, 1, 256);
    tm
}

fn clock(time: i64, inc: i64, byoyomi: i64) -> LimitsType {
    let mut limits = LimitsType::new();
    limits.time[Color::Black.index()] = time;
    limits.inc[Color::Black.index()] = inc;
    limits.byoyomi[Color::Black.index()] = byoyomi;
    limits
}

#[test]
fn elapsed_counts_published_nodes() {
    let limits = clock(60_000, 0, 0);
    let mut tm = manager(&options(NPMS), &limits);
    assert!(tm.uses_nodes_time());
    assert_eq!(tm.elapsed(), 0);
    tm.publish_nodes(12_345);
    assert_eq!(tm.elapsed(), 123);
    assert_eq!(tm.elapsed_from_ponderhit(), 123);
    tm.publish_nodes(50_000);
    assert_eq!(tm.elapsed(), 500);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(tm.maximum_deadline().is_none());

    // 停止の判定は局面数だけで決まる。
    let max = tm.maximum();
    tm.publish_nodes(max as u64 * NPMS - 1);
    assert!(!tm.should_stop_immediately());
    tm.publish_nodes(max as u64 * NPMS);
    assert!(tm.should_stop_immediately());
}

#[test]
fn elapsed_uses_shared_total_with_helpers() {
    let total = Arc::new(AtomicU64::new(0));
    let limits = LimitsType {
        searched_nodes: Some(Arc::clone(&total)),
        ..clock(60_000, 0, 0)
    };
    let mut tm = manager(&options(NPMS), &limits);
    total.fetch_add(30_000, Ordering::Relaxed);
    tm.publish_nodes(10_000);
    assert_eq!(tm.elapsed(), 400);
}

#[test]
fn disabled_clock_keeps_wall_time() {
    let total = Arc::new(AtomicU64::new(0));
    let limits = LimitsType {
        searched_nodes: Some(Arc::clone(&total)),
        ..clock(60_000, 0, 0)
    };
    let mut tm = manager(&options(0), &limits);
    assert!(!tm.uses_nodes_time());
    tm.publish_nodes(5_000_000);
    assert_eq!(total.load(Ordering::Relaxed), 5_000_000);
    assert!(tm.elapsed() < 5_000);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(tm.maximum_deadline().is_some());
}

fn go(search: &mut Search, pos: &mut Position, limits: LimitsType) -> SearchResult {
    search.go(pos, limits, None::<fn(&SearchInfo)>)
}

fn new_search(nodes_per_ms: u64) -> Search {
    let mut search = Search::new(16);
    search.set_time_options(options(nodes_per_ms));
    search
}

#[test]
fn same_clock_gives_same_move_and_nodes() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let play = || {
            let mut pos = Position::new();
            pos.set_hirate();
            let mut search = new_search(NPMS);
            let first = go(&mut search, &mut pos, clock(20_000, 0, 0));
            let remaining = search.nodes_time_remaining(Color::Black).unwrap();
            (first.best_move, first.nodes, remaining)
        };
        let (mv, nodes, remaining) = play();
        assert_ne!(mv, Move::NONE);
        assert!(nodes > 0);
        assert_eq!(remaining, 20_000 * NPMS - nodes);
        assert_eq!(play(), (mv, nodes, remaining));
    });
}

#[test]
fn later_go_uses_own_clock_and_charges_byoyomi_overrun() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let mut pos = Position::new();
        pos.set_hirate();
        let byoyomi_ms = 100;
        let mut search = new_search(NPMS);
        let first = go(&mut search, &mut pos, clock(5_000, 0, byoyomi_ms));
        let after_first = search.nodes_time_remaining(Color::Black).unwrap();
        let over = first.nodes.saturating_sub(byoyomi_ms as u64 * NPMS);
        assert_eq!(after_first, 5_000 * NPMS - over);

        // 2 回目以降は GUI の残り時間を使わない。
        let second = go(&mut search, &mut pos, clock(1, 0, byoyomi_ms));
        let over = second.nodes.saturating_sub(byoyomi_ms as u64 * NPMS);
        assert_eq!(
            search.nodes_time_remaining(Color::Black),
            Some(after_first.saturating_sub(over))
        );

        search.clear_for_new_game();
        assert_eq!(search.nodes_time_remaining(Color::Black), None);
    });
}

#[test]
fn fischer_increment_is_added_after_charging() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut search = new_search(NPMS);
        let result = go(&mut search, &mut pos, clock(10_000, 1_000, 0));
        assert_eq!(search.nodes_time_remaining(Color::Black), Some(11_000 * NPMS - result.nodes));
    });
}

#[test]
fn clock_is_not_kept_when_disabled_or_without_time_control() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut search = new_search(0);
        go(&mut search, &mut pos, clock(2_000, 0, 0));
        assert_eq!(search.nodes_time_remaining(Color::Black), None);

        let mut search = new_search(NPMS);
        go(&mut search, &mut pos, clock(0, 0, 0));
        assert_eq!(search.nodes_time_remaining(Color::Black), None);
        go(
            &mut search,
            &mut pos,
            LimitsType {
                depth: 3,
                ..Default::default()
            },
        );
        assert_eq!(search.nodes_time_remaining(Color::Black), None);

        // 値を変えたら残りを作り直す。
        go(&mut search, &mut pos, clock(2_000, 0, 0));
        assert!(search.nodes_time_remaining(Color::Black).is_some());
        search.set_time_options(options(NPMS * 2));
        assert_eq!(search.nodes_time_remaining(Color::Black), None);
    });
}
