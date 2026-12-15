use anyhow::Result;
use rshogi_core::position::Position;
use rshogi_core::types::Move;
use rshogi_mcts::{ClockLimits, Config, History, RootMateSearch};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

pub(super) const DEFAULT_HASH_MIB: usize = 2048;

struct Probe {
    cancel: Arc<AtomicBool>,
    state: Mutex<ProbeState>,
    started: Instant,
}

struct ProbeState {
    result: Option<Result<Option<Vec<Move>>>>,
    waiter: Thread,
    mcts_stop: Option<Arc<AtomicBool>>,
}

impl Probe {
    fn complete(&self, result: Result<Option<Vec<Move>>>) {
        let mut state = self.state.lock().unwrap();
        state.result = Some(result.map(|pv| {
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            if pv.is_some()
                && let Some(stop) = &state.mcts_stop
            {
                stop.store(true, Ordering::Relaxed);
            }
            pv
        }));
        state.waiter.unpark();
    }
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
    pub(super) fn new(config: &Config, nodes: u64, hash_mb: usize) -> Result<Self> {
        let mut search = RootMateSearch::new(config, nodes, hash_mb)?;
        Self::spawn(move |mut position, mut history, cancel| {
            search
                .probe(
                    &mut position,
                    &mut history,
                    0,
                    rshogi_core::mate::dfpn::Instant::now(),
                    cancel,
                )
                .map(<[Move]>::to_vec)
        })
    }

    pub(super) fn spawn(
        mut search: impl FnMut(Position, History, &AtomicBool) -> Option<Vec<Move>> + Send + 'static,
    ) -> Result<Self> {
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
                        position,
                        history,
                        probe,
                    }) = job
                    else {
                        thread::park();
                        continue;
                    };
                    match catch_unwind(AssertUnwindSafe(|| {
                        search(position, history, &probe.cancel)
                    })) {
                        Ok(pv) => probe.complete(Ok(pv)),
                        Err(_) => {
                            let next = {
                                let mut inbox = inbox.lock().unwrap();
                                inbox.shutdown = true;
                                inbox.next.take()
                            };
                            probe.complete(Err(anyhow::anyhow!("root df-pn worker panicked")));
                            if let Some(job) = next {
                                job.probe
                                    .complete(Err(anyhow::anyhow!("root df-pn worker panicked")));
                            }
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            mailbox,
            thread: Some(thread),
            active: None,
        })
    }

    #[cfg(test)]
    pub(super) fn thread_id(&self) -> thread::ThreadId {
        self.thread.as_ref().unwrap().thread().id()
    }

    pub(super) fn start(
        &mut self,
        position: Position,
        history: History,
        started: Instant,
        cancel: Arc<AtomicBool>,
        mcts_stop: Option<Arc<AtomicBool>>,
    ) -> Result<()> {
        let mut mailbox = self.mailbox.lock().unwrap();
        anyhow::ensure!(!mailbox.shutdown, "root df-pn worker panicked");
        let probe = Arc::new(Probe {
            cancel,
            state: Mutex::new(ProbeState {
                result: None,
                waiter: thread::current(),
                mcts_stop,
            }),
            started,
        });
        self.active = Some(probe.clone());
        // 未着手の中断済みジョブは、次の go で置き換えられる。
        mailbox.next = Some(Job {
            position,
            history,
            probe,
        });
        self.thread.as_ref().unwrap().thread().unpark();
        Ok(())
    }

    pub(super) fn resume(&self, mcts_stop: Arc<AtomicBool>) {
        if let Some(probe) = &self.active {
            let mut state = probe.state.lock().unwrap();
            if matches!(state.result, Some(Ok(Some(_)))) {
                mcts_stop.store(true, Ordering::Relaxed);
            }
            state.waiter = thread::current();
            state.mcts_stop = Some(mcts_stop);
        }
    }

    pub(super) fn finish(
        &mut self,
        stop: &AtomicBool,
        infinite: bool,
        wait_ms: u64,
        limits: ClockLimits,
        turn_start: Instant,
    ) -> Result<Option<Vec<Move>>> {
        let Some(probe) = self.active.take() else {
            return Ok(None);
        };
        loop {
            let mut state = probe.state.lock().unwrap();
            let remaining =
                wait_remaining(wait_ms, limits, probe.started, turn_start, Instant::now());
            if state.result.is_some()
                || stop.load(Ordering::Acquire)
                || (!infinite && remaining.is_zero())
            {
                probe.cancel.store(true, Ordering::Relaxed);
                return state.result.take().unwrap_or(Ok(None));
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
            if thread.join().is_err() {
                eprintln!("root df-pn worker panicked during shutdown");
            }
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
            lcb_early_stop: false,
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
        let (started, running) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let mut first = true;
        let timeout = Duration::from_secs(5);
        let mut worker = Worker::spawn(move |_, _, cancel| {
            if std::mem::take(&mut first) {
                started.send(()).unwrap();
                released.recv_timeout(timeout).unwrap();
                assert!(cancel.load(Ordering::Relaxed));
            }
            Some(vec![Move::NONE])
        })?;
        let (position, history) = rshogi_dl_usi::parse_position("position startpos")?;
        let start = Instant::now();
        let limits = Limits {
            time: Some(timeout),
            visits: 1,
        }
        .into();
        worker.start(position.clone(), history.clone(), start, Arc::default(), None)?;
        running.recv_timeout(timeout)?;
        assert!(worker.finish(&AtomicBool::new(true), false, 0, limits, start)?.is_none());
        worker.start(position, history, start, Arc::default(), None)?;
        release.send(())?;
        assert_eq!(
            worker.finish(&AtomicBool::new(false), false, 5000, limits, start)?,
            Some(vec![Move::NONE])
        );
        Ok(())
    }

    #[test]
    fn panic_notifies_the_waiter_and_rejects_later_jobs() -> Result<()> {
        let (started, running) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let timeout = Duration::from_secs(5);
        let mut worker = Worker::spawn(move |_, _, _| {
            started.send(()).unwrap();
            released.recv_timeout(timeout).unwrap();
            panic!("injected df-pn panic");
        })?;
        let (position, history) = rshogi_dl_usi::parse_position("position startpos")?;
        let start = Instant::now();
        let limits = Limits {
            time: Some(timeout),
            visits: 1,
        }
        .into();
        worker.start(position.clone(), history.clone(), start, Arc::default(), None)?;
        running.recv_timeout(timeout)?;
        assert!(worker.finish(&AtomicBool::new(true), false, 0, limits, start)?.is_none());
        worker.start(position.clone(), history.clone(), start, Arc::default(), None)?;
        release.send(())?;
        let error = worker.finish(&AtomicBool::new(false), false, 5000, limits, start).unwrap_err();
        assert_eq!(error.to_string(), "root df-pn worker panicked");
        let error = worker.start(position, history, start, Arc::default(), None).unwrap_err();
        assert_eq!(error.to_string(), "root df-pn worker panicked");
        Ok(())
    }

    #[test]
    fn deferred_proof_stops_mcts_only_on_resume() -> Result<()> {
        let mut worker = Worker::spawn(|_, _, _| Some(vec![Move::NONE]))?;
        let (position, history) = rshogi_dl_usi::parse_position("position startpos")?;
        let start = Instant::now();
        worker.start(position, history, start, Arc::default(), None)?;
        let probe = worker.active.as_ref().unwrap();
        let deadline = start + Duration::from_secs(5);
        while probe.state.lock().unwrap().result.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "root df-pn did not complete");
            thread::park_timeout(remaining);
        }
        let state = probe.state.lock().unwrap();
        assert!(matches!(state.result, Some(Ok(Some(_)))));
        assert!(state.mcts_stop.is_none());
        drop(state);
        let mcts_stop = Arc::new(AtomicBool::new(false));
        worker.resume(mcts_stop.clone());
        assert!(mcts_stop.load(Ordering::Relaxed));
        Ok(())
    }
}
