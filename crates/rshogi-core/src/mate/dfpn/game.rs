//! 両玉のある対局局面用の df-pn。`GameMateSolver::solve_verified_from` は証明の木の全応手を対局ルールで確かめて採用し、`timed` は締切つきの並列の詰み探索から使う検証を持つ。

use super::{
    Budget, EffectsPaused, Instant, MateLimits, MateMode, MateTable, Move, PieceType, Position,
    RootProof, Scratch, Searcher, check_mate_pv, configure, pv, root_proof, search,
};
use std::sync::atomic::{AtomicBool, Ordering};

mod proof;
#[cfg(not(target_arch = "wasm32"))]
mod timed;

pub use proof::GameMateProof;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use timed::{GameMate, has_checking_move};

/// 対局中の詰み探索の結果。手順は次の探索まで借用できる。
pub enum GameMateResult<'a> {
    /// 検証済みの詰み手順。
    Mate(&'a [Move]),
    /// 不詰を証明した。
    NoMate,
    /// 停止要求または時間切れ。
    Interrupted,
    /// ノード上限・復元や検証の失敗、または対象外の局面。
    Unknown,
}

/// 置換表と手順の復元・検証領域を繰り返し使う対局用ソルバー。
pub struct GameMateSolver {
    mode: MateMode,
    table: MateTable,
    scratch: Scratch<Move>,
    pv: pv::PvBuffer<Move>,
    nodes: u64,
    clear_cursor: usize,
}

impl GameMateSolver {
    /// 手順の復元・検証で使う最大手数。
    pub const MAX_LINE_PLY: usize = search::MAX_DEPTH;

    /// 置換表を指定した MiB で確保する。
    pub fn new(hash_mb: usize, mode: MateMode) -> Result<Self, std::collections::TryReserveError> {
        Ok(Self {
            mode,
            table: MateTable::try_new(hash_mb, mode.proof_pieces())?,
            scratch: Scratch::new(),
            pv: pv::PvBuffer::new(Self::MAX_LINE_PLY, crate::movegen::MAX_MOVES),
            nodes: 0,
            clear_cursor: 0,
        })
    }

    /// 手順の復元を含む直前の探索ノード数。
    pub fn nodes(&self) -> u64 {
        self.nodes
    }

    /// 対局局面を探索し、入力局面を復元して結果を返す。
    pub fn solve(
        &mut self,
        pos: &mut Position,
        limits: &MateLimits,
        stop: &AtomicBool,
    ) -> GameMateResult<'_> {
        self.solve_from(pos, limits, stop, Instant::now())
    }

    /// 残り時間を計算した時点を起点として、対局局面を探索する。
    pub fn solve_from(
        &mut self,
        pos: &mut Position,
        limits: &MateLimits,
        stop: &AtomicBool,
        start: Instant,
    ) -> GameMateResult<'_> {
        self.solve_checked_from(
            pos,
            limits,
            (stop, None),
            start,
            None::<(&mut GameMateProof, fn(&Position, usize, bool) -> bool)>,
        )
    }

    /// 詰みを証明した後、置換表から復元できる証明木を全応手について検証する。
    ///
    /// `allowed` は各局面で、根からの手数と盤上の詰みの有無を受け取る。
    /// 全局面で許可された場合に、検証した枝のうち最長の手順を返す。
    /// 復元できない枝、許可されない局面、検証予算を超える木は `Unknown` になる。
    /// `pos` の着手履歴はあらかじめ `MAX_LINE_PLY` 手分を予約すると再確保を避けられる。
    pub fn solve_verified_from(
        &mut self,
        pos: &mut Position,
        limits: &MateLimits,
        stop: &AtomicBool,
        start: Instant,
        proof: &mut GameMateProof,
        allowed: impl FnMut(&Position, usize, bool) -> bool,
    ) -> GameMateResult<'_> {
        self.solve_verified_cancellable_from(pos, limits, (stop, None), start, proof, allowed)
    }

    /// 対局ルール付きの探索・検証を、停止または探索側の打ち切りで中断する。
    pub fn solve_verified_cancellable_from(
        &mut self,
        pos: &mut Position,
        limits: &MateLimits,
        signals: (&AtomicBool, Option<&AtomicBool>),
        start: Instant,
        proof: &mut GameMateProof,
        allowed: impl FnMut(&Position, usize, bool) -> bool,
    ) -> GameMateResult<'_> {
        self.solve_checked_from(pos, limits, signals, start, Some((proof, allowed)))
    }

    fn solve_checked_from(
        &mut self,
        pos: &mut Position,
        limits: &MateLimits,
        (stop, cancel): (&AtomicBool, Option<&AtomicBool>),
        start: Instant,
        verification: Option<(&mut GameMateProof, impl FnMut(&Position, usize, bool) -> bool)>,
    ) -> GameMateResult<'_> {
        let interrupted = || {
            stop.load(Ordering::Relaxed)
                || cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed))
                || (limits.time_ms != 0
                    && start.elapsed().as_millis() >= u128::from(limits.time_ms))
        };
        self.nodes = 0;
        if interrupted() {
            return GameMateResult::Interrupted;
        }
        let us = pos.side_to_move();
        if pos.pieces(us, PieceType::King).is_empty()
            || pos.pieces(!us, PieceType::King).is_empty()
            || !pos.attackers_to_c(pos.king_square(!us), us).is_empty()
        {
            return GameMateResult::Unknown;
        }
        if !self.table.clear_for_game(&mut self.clear_cursor, interrupted) {
            return GameMateResult::Interrupted;
        }
        let budget = Budget {
            stop,
            halt: None,
            cancel,
            shared_nodes: None,
            node_limit: limits.nodes,
            time_limit_ms: limits.time_ms,
            start,
            progress: &mut |_| {},
        };
        let result = {
            let paused = EffectsPaused::new(pos, true);
            match self.mode {
                MateMode::Speed => self.search::<false>(paused.0, budget),
                MateMode::Power => self.search::<true>(paused.0, budget),
            }
        };
        if interrupted() {
            return GameMateResult::Interrupted;
        }
        let result = match result {
            Some(RootProof::NoMate) => GameMateResult::NoMate,
            Some(RootProof::Mate(len)) => {
                let valid = if let Some((proof, mut allowed)) = verification {
                    proof.verify(
                        pos,
                        &self.table,
                        self.mode,
                        len,
                        &mut self.pv.line,
                        |pos, depth, mated| !interrupted() && allowed(pos, depth, mated),
                    )
                } else {
                    check_mate_pv(pos, &self.pv.line, false, &mut self.pv.keys, interrupted)
                };
                if valid {
                    GameMateResult::Mate(&self.pv.line)
                } else {
                    GameMateResult::Unknown
                }
            }
            _ => GameMateResult::Unknown,
        };
        if interrupted() {
            GameMateResult::Interrupted
        } else {
            result
        }
    }

    fn search<'a, const PIECES: bool>(
        &'a mut self,
        pos: &mut Position,
        budget: Budget<'a>,
    ) -> Option<RootProof> {
        let mut searcher =
            Searcher::<_, PIECES>::new(&self.table, &mut self.scratch, pos.side_to_move(), budget);
        configure(&mut searcher, self.mode);
        searcher.check_interval = 1;
        let result = root_proof(&mut searcher, pos).and_then(|proof| {
            if let RootProof::Mate(len) = proof
                && !pv::extract_pv(&mut searcher, pos, len, &mut self.pv).ok()?
            {
                return None;
            }
            Some(proof)
        });
        self.nodes = searcher.nodes();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mate_verification_respects_its_node_limit_and_restores_on_stop() {
        let mut pos = Position::new();
        pos.set_sfen("8k/9/7Rg/9/9/9/9/p8/4K4 b p 2").unwrap();
        let before = pos.to_sfen();
        let mut solver = GameMateSolver::new(1, MateMode::Speed).unwrap();
        let limits = MateLimits {
            nodes: 10_000,
            time_ms: 0,
        };
        let stop = AtomicBool::new(false);
        let mut proof = GameMateProof::new(256);
        let mut visited = 0;
        let mut probe =
            |proof: &mut GameMateProof, allowed: &mut dyn FnMut(&Position, usize, bool) -> bool| {
                let result = solver.solve_verified_from(
                    &mut pos,
                    &limits,
                    &stop,
                    Instant::now(),
                    proof,
                    allowed,
                );
                assert_eq!(pos.to_sfen(), before);
                match result {
                    GameMateResult::Mate(pv) => Some(pv.len()),
                    GameMateResult::Unknown => None,
                    _ => panic!("expected a mate or an incomplete verification"),
                }
            };
        assert_eq!(
            probe(&mut proof, &mut |_, _, _| {
                visited += 1;
                true
            }),
            Some(3)
        );
        assert!(visited > 4);
        assert_eq!(probe(&mut GameMateProof::new(visited - 1), &mut |_, _, _| true), None);
        assert_eq!(probe(&mut GameMateProof::new(visited), &mut |_, _, _| true), Some(3));

        let stopped = solver.solve_verified_from(
            &mut pos,
            &limits,
            &stop,
            Instant::now(),
            &mut proof,
            |_, ply, _| {
                if ply == 2 {
                    stop.store(true, Ordering::Relaxed);
                }
                true
            },
        );
        assert!(matches!(stopped, GameMateResult::Interrupted));
        assert_eq!(pos.to_sfen(), before);
        stop.store(false, Ordering::Relaxed);
        let retry = solver.solve_verified_from(
            &mut pos,
            &limits,
            &stop,
            Instant::now(),
            &mut proof,
            |_, _, _| true,
        );
        assert!(matches!(retry, GameMateResult::Mate(pv) if pv.len() == 3));
        assert_eq!(pos.to_sfen(), before);
    }
}
