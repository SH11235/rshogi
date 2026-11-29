//! 両玉のある対局局面用の単一スレッド df-pn。

use super::{
    Budget, EffectsPaused, Instant, MateLimits, MateMode, MateTable, Move, PieceType, Position,
    RootProof, Scratch, Searcher, check_mate_pv, configure, pv, root_proof, search,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// 対局中の詰み探索の結果。手順は次の探索まで借用できる。
pub enum GameMateResult<'a> {
    /// 検証済みの詰み手順。
    Mate(&'a [Move]),
    /// 不詰を証明した。
    NoMate,
    /// 停止要求または時間切れ。
    Interrupted,
    /// ノード上限・復元失敗または対象外の局面。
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
        let interrupted = || {
            stop.load(Ordering::Relaxed)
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
            cancel: None,
            shared_nodes: None,
            node_limit: limits.nodes,
            time_limit_ms: limits.time_ms,
            start,
            progress: &mut |_| {},
        };
        let result = {
            let paused = EffectsPaused::new(pos);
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
            Some(RootProof::Mate(_))
                if check_mate_pv(pos, &self.pv.line, false, &mut self.pv.keys, interrupted) =>
            {
                GameMateResult::Mate(&self.pv.line)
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
