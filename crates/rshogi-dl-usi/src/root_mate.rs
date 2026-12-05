use anyhow::Result;
use rshogi_core::position::Position;
use rshogi_core::types::Move;
use rshogi_mcts::{ClockLimits, Config, History, RootMateSearch};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

pub(super) const DEFAULT_NODES: u64 = 100_000;

struct Probe {
    cancel: Arc<AtomicBool>,
    state: Mutex<ProbeState>,
    started: Instant,
}

struct ProbeState {
    done: bool,
    pv: Option<Vec<Move>>,
    waiter: Thread,
    mcts_stop: Arc<AtomicBool>,
}

struct Job {
    position: Position,
    history: History,
    probe: Arc<Probe>,
}

#[derive(Default)]
struct Mailbox {
    next: Option<Job>,
    shutdown: bool,
}

pub(super) struct Worker {
    mailbox: Arc<Mutex<Mailbox>>,
    thread: Option<JoinHandle<()>>,
    active: Option<Arc<Probe>>,
}

impl Worker {
    pub(super) fn new(config: &Config, nodes: u64, hash_mb: usize) -> Result<Option<Self>> {
        let Some(mut search) = RootMateSearch::new(config, nodes, hash_mb)? else {
            return Ok(None);
        };
        let mailbox = Arc::new(Mutex::new(Mailbox::default()));
        let inbox = mailbox.clone();
        let thread = thread::Builder::new()
            .name("root-dfpn".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                loop {
                    let job = {
                        let mut inbox = inbox.lock().unwrap();
                        if inbox.shutdown {
                            break;
                        }
                        inbox.next.take()
                    };
                    let Some(Job {
                        mut position,
                        mut history,
                        probe,
                    }) = job
                    else {
                        thread::park();
                        continue;
                    };
                    let pv = search
                        .probe(
                            &mut position,
                            &mut history,
                            0,
                            rshogi_core::mate::dfpn::Instant::now(),
                            &probe.cancel,
                        )
                        .map(<[Move]>::to_vec);
                    let mut state = probe.state.lock().unwrap();
                    if !probe.cancel.load(Ordering::Relaxed) {
                        state.pv = pv;
                        if state.pv.is_some() {
                            state.mcts_stop.store(true, Ordering::Relaxed);
                        }
                    }
                    state.done = true;
                    state.waiter.unpark();
                }
            })?;
        Ok(Some(Self {
            mailbox,
            thread: Some(thread),
            active: None,
        }))
    }

    pub(super) fn start(
        &mut self,
        position: Position,
        history: History,
        started: Instant,
        cancel: Arc<AtomicBool>,
        mcts_stop: Arc<AtomicBool>,
    ) {
        let probe = Arc::new(Probe {
            cancel,
            state: Mutex::new(ProbeState {
                done: false,
                pv: None,
                waiter: thread::current(),
                mcts_stop,
            }),
            started,
        });
        self.active = Some(probe.clone());
        // 未着手の中断済みジョブは、次の go で置き換えられる。
        self.mailbox.lock().unwrap().next = Some(Job {
            position,
            history,
            probe,
        });
        self.thread.as_ref().unwrap().thread().unpark();
    }

    pub(super) fn resume(&self, mcts_stop: Arc<AtomicBool>) {
        if let Some(probe) = &self.active {
            let mut state = probe.state.lock().unwrap();
            if state.pv.is_some() {
                mcts_stop.store(true, Ordering::Relaxed);
            }
            state.waiter = thread::current();
            state.mcts_stop = mcts_stop;
        }
    }

    pub(super) fn finish(
        &mut self,
        stop: &AtomicBool,
        infinite: bool,
        wait_ms: u64,
        limits: ClockLimits,
        turn_start: Instant,
    ) -> Option<Vec<Move>> {
        let probe = self.active.take()?;
        loop {
            let mut state = probe.state.lock().unwrap();
            let remaining =
                wait_remaining(wait_ms, limits, probe.started, turn_start, Instant::now());
            if state.done || stop.load(Ordering::Acquire) || (!infinite && remaining.is_zero()) {
                probe.cancel.store(true, Ordering::Relaxed);
                return state.pv.take();
            }
            drop(state);
            if infinite {
                thread::park();
            } else {
                thread::park_timeout(remaining);
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(probe) = &self.active {
            probe.cancel.store(true, Ordering::Relaxed);
        }
        self.mailbox.lock().unwrap().shutdown = true;
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

fn wait_remaining(
    wait_ms: u64,
    limits: ClockLimits,
    go_start: Instant,
    turn_start: Instant,
    now: Instant,
) -> Duration {
    let Some(time) = limits.limits.time else {
        return Duration::ZERO;
    };
    let maximum = limits.clock.map_or(time, |clock| clock.maximum.min(clock.deadline));
    Duration::from_millis(wait_ms)
        .saturating_sub(now.duration_since(go_start))
        .min(maximum.saturating_sub(now.duration_since(turn_start)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_mcts::{ClockBudget, Limits};

    #[test]
    fn wait_is_capped_by_go_age_and_the_current_turn_clock() {
        let go_start = Instant::now();
        let ms = Duration::from_millis;
        let now = go_start + ms(100);
        let fixed: ClockLimits = Limits {
            time: Some(ms(500)),
            visits: 1,
        }
        .into();
        let remaining = |wait, limits, turn| wait_remaining(wait, limits, go_start, turn, now);
        assert_eq!(remaining(300, fixed, go_start), ms(200));
        assert_eq!(remaining(0, fixed, go_start), Duration::ZERO);
        let mut adaptive = fixed;
        adaptive.clock = Some(ClockBudget {
            maximum: ms(240),
            deadline: ms(180),
            base_time: ms(150),
            remaining: ms(500),
            minimum: Duration::ZERO,
            early_stop: false,
            compare_converging_lines: false,
            distribution: Default::default(),
            extend: false,
        });
        assert_eq!(remaining(300, adaptive, go_start), ms(80));
        adaptive.clock.as_mut().unwrap().deadline = ms(500);
        assert_eq!(remaining(300, adaptive, go_start), ms(140));
        assert_eq!(remaining(300, adaptive, go_start + ms(80)), ms(200));
        assert_eq!(
            remaining(
                300,
                Limits {
                    time: None,
                    visits: 1
                }
                .into(),
                go_start
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn cancelled_jobs_release_the_worker_for_the_next_go() -> Result<()> {
        let mut worker = Worker::new(&Config::default(), i32::MAX as u64, 16)?.unwrap();
        let mailbox = worker.mailbox.clone();
        let (position, history) = rshogi_dl_usi::parse_position(
            "position sfen 1pG1B4/Gs+P6/pP7/n1ls5/3k5/nL4+r1b/1+p1p+R4/1S7/2N5K b SP2gn2l11p 1",
        )?;
        let mut latency = Vec::new();
        for _ in 0..8 {
            worker.start(
                position.clone(),
                history.clone(),
                Instant::now(),
                Arc::default(),
                Arc::default(),
            );
            let probe = worker.active.as_ref().unwrap().clone();
            let deadline = Instant::now() + Duration::from_secs(2);
            while mailbox.lock().unwrap().next.is_some() {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            thread::sleep(Duration::from_millis(10));
            assert!(!probe.state.lock().unwrap().done);
            let start = Instant::now();
            assert!(
                worker
                    .finish(
                        &AtomicBool::new(true),
                        false,
                        300,
                        Limits {
                            time: Some(Duration::from_secs(1)),
                            visits: 1
                        }
                        .into(),
                        start,
                    )
                    .is_none()
            );
            while !probe.state.lock().unwrap().done {
                assert!(Instant::now() < deadline);
                thread::park_timeout(Duration::from_millis(10));
            }
            latency.push(start.elapsed());
        }
        eprintln!("df-pn cancellation to worker acknowledgement: {latency:?}");
        drop(worker);
        assert_eq!(Arc::strong_count(&mailbox), 1);
        Ok(())
    }
}
