use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::declaration::{DeclarationOptions, DeclarationResult, DeclarationSearch};
use crate::mate::dfpn::{DfpnSolver, HELPER_STACK_SIZE, MateMode};
use crate::position::Position;
use crate::time::Instant;
use crate::types::Move;

/// 証明した勝ち。`plies` は勝ちが決まるまでの手数の上限。
pub(super) struct GameWin {
    pub first: Move,
    pub plies: u16,
}

/// 対局中に探索部と並行して勝ちを証明する探索。
pub(super) trait GameSolver: Send + Sized + 'static {
    type Config: Clone + Send + 'static;
    const THREAD_NAME: &'static str;

    fn threads(config: &Self::Config) -> usize;

    /// 前の探索の状態を、設定が合えば引き継ぐ。
    fn prepare(previous: Option<(Self::Config, Self)>, config: &Self::Config) -> Self;

    fn solve(
        &mut self,
        config: &Self::Config,
        pos: &mut Position,
        max_moves: i32,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Option<GameWin>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct MateConfig {
    pub threads: usize,
    pub hash_mb: usize,
    pub mode: MateMode,
}

impl GameSolver for DfpnSolver {
    type Config = MateConfig;
    const THREAD_NAME: &'static str = "game-mate";

    fn threads(config: &MateConfig) -> usize {
        config.threads
    }

    fn prepare(previous: Option<(MateConfig, Self)>, config: &MateConfig) -> Self {
        let mut solver = previous
            .filter(|(previous, _)| {
                previous.hash_mb == config.hash_mb && previous.mode == config.mode
            })
            .map_or_else(
                || DfpnSolver::with_mode(config.hash_mb, config.mode),
                |(_, solver)| solver,
            );
        solver.set_threads(config.threads);
        solver
    }

    fn solve(
        &mut self,
        _config: &MateConfig,
        pos: &mut Position,
        max_moves: i32,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Option<GameWin> {
        let mate = self.solve_game(pos, max_moves, deadline, cancel)?;
        Some(GameWin {
            first: mate.first,
            plies: mate.plies,
        })
    }
}

impl GameSolver for DeclarationSearch {
    type Config = DeclarationOptions;
    const THREAD_NAME: &'static str = "game-declaration";

    fn threads(config: &DeclarationOptions) -> usize {
        config.threads
    }

    fn prepare(previous: Option<(DeclarationOptions, Self)>, _config: &DeclarationOptions) -> Self {
        previous.map(|(_, solver)| solver).unwrap_or_default()
    }

    fn solve(
        &mut self,
        config: &DeclarationOptions,
        pos: &mut Position,
        max_moves: i32,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Option<GameWin> {
        let options = DeclarationOptions {
            max_moves,
            ..config.clone()
        };
        let side = pos.side_to_move();
        let DeclarationResult::Win { line, plies } =
            self.search(pos, side, &options, Some(deadline), cancel, &mut |_| {})
        else {
            return None;
        };
        let first = *line.first()?;
        // 宣言は指し手の次の手番で行うので、詰みと同じく手番側が勝ちを決める手までを数える。
        Some(GameWin {
            first,
            plies: plies | 1,
        })
    }
}

struct ResultSlot {
    closed: bool,
    win: Option<GameWin>,
}

impl ResultSlot {
    fn publish(&mut self, win: GameWin, deadline: Instant, main_stop: &AtomicBool) {
        if !self.closed
            && Instant::now() < deadline
            && main_stop
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            self.win = Some(win);
        }
    }
}

struct Job<S: GameSolver> {
    threads: usize,
    cancel: Arc<AtomicBool>,
    slot: Arc<Mutex<ResultSlot>>,
    thread: JoinHandle<Option<(S::Config, S)>>,
}

pub(super) struct GameProofSearch<S: GameSolver> {
    job: Option<Job<S>>,
    solver: Option<(S::Config, S)>,
}

impl<S: GameSolver> Default for GameProofSearch<S> {
    fn default() -> Self {
        Self {
            job: None,
            solver: None,
        }
    }
}

impl<S: GameSolver> GameProofSearch<S> {
    pub(super) fn reap(&mut self) {
        if self.job.as_ref().is_some_and(|job| job.thread.is_finished())
            && let Some(job) = self.job.take()
        {
            self.solver = job.thread.join().ok().flatten();
        }
    }

    pub(super) fn busy_threads(&self) -> usize {
        self.job.as_ref().map_or(0, |job| job.threads)
    }

    /// 前の探索の状態。探索中は `None`。
    pub(super) fn idle_solver(&self) -> Option<&S> {
        self.solver.as_ref().map(|(_, solver)| solver)
    }

    pub(super) fn drain(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Release);
            self.solver = job.thread.join().ok().flatten();
        }
    }

    /// 探索を止め、前の探索から持ち越すものも捨てる。
    pub(super) fn discard(&mut self) {
        self.drain();
        self.solver = None;
    }

    pub(super) fn start(
        &mut self,
        config: S::Config,
        pos: &Position,
        max_moves: i32,
        deadline: Instant,
        main_stop: Arc<AtomicBool>,
    ) -> bool {
        if self.job.is_some() || main_stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return false;
        }
        let mut pos = pos.clone();
        let cached = self.solver.take();
        let slot = Arc::new(Mutex::new(ResultSlot {
            closed: false,
            win: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_slot = Arc::clone(&slot);
        let worker_cancel = Arc::clone(&cancel);
        let threads = S::threads(&config);
        let thread = thread::Builder::new()
            .name(S::THREAD_NAME.into())
            .stack_size(HELPER_STACK_SIZE)
            .spawn(move || {
                if worker_cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                    return cached;
                }
                let mut solver = S::prepare(cached, &config);
                if let Some(win) =
                    solver.solve(&config, &mut pos, max_moves, deadline, &worker_cancel)
                {
                    worker_slot.lock().unwrap().publish(win, deadline, &main_stop);
                }
                Some((config, solver))
            });
        let Ok(thread) = thread else {
            return false;
        };
        self.job = Some(Job {
            threads,
            cancel,
            slot,
            thread,
        });
        true
    }

    pub(super) fn finish(&mut self) -> Option<GameWin> {
        let result = self.job.as_ref().and_then(|job| {
            let mut slot = job.slot.lock().unwrap();
            slot.closed = true;
            job.cancel.store(true, Ordering::Release);
            slot.win.take()
        });
        self.reap();
        result
    }
}

impl<S: GameSolver> Drop for GameProofSearch<S> {
    fn drop(&mut self) {
        self.finish();
        self.drain();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn publishes_only_before_cancellation_or_deadline() {
        let mut slot = ResultSlot {
            closed: false,
            win: None,
        };
        let stop = AtomicBool::new(true);
        let future = Instant::now() + Duration::from_secs(10);
        let result = || GameWin {
            first: Move::NONE,
            plies: 1,
        };

        slot.publish(result(), future, &stop);
        assert!(slot.win.is_none());

        stop.store(false, Ordering::Release);
        slot.publish(result(), Instant::now(), &stop);
        assert!(slot.win.is_none());
        assert!(!stop.load(Ordering::Acquire));

        slot.closed = true;
        slot.publish(result(), future, &stop);
        assert!(slot.win.is_none());
        assert!(!stop.load(Ordering::Acquire));

        slot.closed = false;
        slot.publish(result(), future, &stop);
        assert!(slot.win.is_some());
        assert!(stop.load(Ordering::Acquire));
    }

    #[test]
    fn worker_delivers_a_verified_move_once() {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/4P4/9/9/9/9/9/4K4 b G 1").unwrap();
        let mut mates = GameProofSearch::<DfpnSolver>::default();
        let stop = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(mates.start(
            MateConfig {
                threads: 1,
                hash_mb: 1,
                mode: MateMode::Power
            },
            &pos,
            512,
            deadline,
            Arc::clone(&stop)
        ));
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(mates.finish().unwrap().first.to_usi(), "G*5b");
        assert!(mates.finish().is_none());
        mates.drain();
        assert_eq!(mates.busy_threads(), 0);
    }
}
