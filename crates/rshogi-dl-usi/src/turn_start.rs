use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct SearchTiming {
    pub search: Arc<rshogi_mcts::TurnStart>,
    pub stop_received: OnceLock<Instant>,
}

pub(super) struct Ponder {
    pub go: Instant,
    pub stochastic: bool,
}

#[derive(Default)]
pub(super) struct Previous {
    pub timing: Option<Arc<SearchTiming>>,
    pub ponder: Option<Ponder>,
    pub stop: Option<Instant>,
    pub position: Option<Instant>,
    pub notified: Option<Instant>,
    pub joined: Option<Instant>,
}

pub(super) fn line(
    received: Instant,
    hit: bool,
    previous: &Previous,
    timing: Option<&SearchTiming>,
) -> String {
    let origin = previous.stop.unwrap_or(received);
    let offset = |time: Option<Instant>| {
        time.map_or_else(
            || "-".into(),
            |time| {
                if time < origin {
                    format!("-{}", origin.duration_since(time).as_micros())
                } else {
                    time.duration_since(origin).as_micros().to_string()
                }
            },
        )
    };
    let duration = |time: Option<Duration>| {
        time.map_or_else(|| "-".into(), |time| time.as_micros().to_string())
    };
    let since_go =
        |time: Option<Instant>| duration(time.map(|time| time.saturating_duration_since(received)));
    let mode = match (previous.ponder.as_ref().map(|p| p.stochastic), hit) {
        (Some(true), true) => "stochastic_hit",
        (Some(true), false) => "stochastic_miss",
        (Some(false), true) => "ponder_hit",
        (Some(false), false) => "ponder_miss",
        (None, _) => "go",
    };
    let old = previous.timing.as_deref();
    let old_inference = old.map(|t| t.search.inference().times()).unwrap_or_default();
    let old_ready = old_inference
        .last_completed
        .filter(|&ready| previous.notified.is_some_and(|stop| ready >= stop));
    let old_applied = old
        .and_then(|old| old.search.last_apply())
        .filter(|&applied| previous.notified.is_some_and(|stop| applied >= stop));
    let (root, transition, inherited) = timing
        .and_then(|timing| timing.search.root())
        .map_or((None, None, None), |(root, transition, inherited)| {
            (Some(root), Some(transition), Some(inherited))
        });
    let first_leaf = timing.and_then(|t| t.search.first_leaf());
    let inference = timing.map(|t| t.search.inference().times()).unwrap_or_default();
    let first_ready = inference.completed;
    let status = |times: rshogi_dl::inference::InferenceTimes| match (times.failed, times.submitted)
    {
        (true, _) => "failed",
        (false, Some(_)) => "ok",
        _ => "-",
    };
    let inherited = inherited.map_or_else(|| "-".into(), |n| n.to_string());
    let after_join = |event: Option<Instant>| {
        duration(event.map(|time| {
            time.saturating_duration_since(
                previous.joined.map_or(received, |join| join.max(received)),
            )
        }))
    };
    format!(
        concat!(
            "info string turn_start mode={} ponder_go_us={} ponderhit_us={} stop_us={} position_us={} go_us={}",
            " stop_notified_us={} old_inference_ready_us={} old_apply_us={} join_us={}",
            " root_prepare_us={} root_ready_us={} first_leaf_us={} first_submit_us={} first_ready_us={}",
            " root_transition_us={} inherited_visits={} go_wait_us={} go_prepare_us={} start_to_ready_us={}",
            " old_inference_wait_us={} search_stop_us={} inference_status={} old_inference_status={}"
        ),
        mode,
        offset(previous.ponder.as_ref().map(|p| p.go)),
        offset(hit.then_some(received)),
        offset(previous.stop),
        offset(previous.position),
        offset((!hit).then_some(received)),
        offset(previous.notified),
        offset(old_ready),
        offset(old_applied),
        offset(previous.joined),
        offset(timing.and_then(|t| t.search.preparing())),
        offset(root),
        offset(first_leaf),
        offset(inference.submitted),
        offset(first_ready),
        duration(transition),
        inherited,
        since_go(previous.joined),
        after_join(root),
        since_go(first_ready),
        duration(old.map(|_| {
            old_ready
                .zip(previous.notified)
                .map_or(Duration::ZERO, |(ready, stop)| ready - stop)
        })),
        offset(timing.and_then(|t| t.stop_received.get().copied())),
        status(inference),
        status(old_inference),
    )
}
