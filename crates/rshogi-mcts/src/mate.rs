//! 根と葉の df-pn と、対局ルール下での詰み手順の検証。

use super::*;
use rshogi_core::mate::dfpn::{GameMateResult, GameMateSolver, MateLimits, MateMode};

mod short;
pub use short::short_mate_for_game;

/// 対局の根で使う df-pn 探索器。
pub struct RootMateSearch {
    solver: GameMateSolver,
    config: Config,
    nodes: u64,
}

impl RootMateSearch {
    /// 指定サイズの置換表を確保する。ノード上限 0 は無制限。
    pub fn new(config: &Config, nodes: u64, hash_mb: usize) -> Result<Self> {
        Ok(Self {
            solver: GameMateSolver::new(hash_mb, Default::default())?,
            config: config.clone(),
            nodes,
        })
    }

    /// df-pn が証明し、対局ルールで PV を検証できた詰み手順を返す。時間上限 0 は無制限。
    pub fn probe(
        &mut self,
        position: &mut Position,
        history: &mut History,
        time_ms: u64,
        start: rshogi_core::mate::dfpn::Instant,
        stop: &AtomicBool,
    ) -> Option<&[Move]> {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        position.try_reserve_move_history(GameMateSolver::MAX_LINE_PLY).ok()?;
        let limits = MateLimits {
            nodes: self.nodes,
            time_ms,
        };
        let GameMateResult::Mate(pv) = self.solver.solve_from(position, &limits, stop, start)
        else {
            return None;
        };
        history.reserve(pv.len()).ok()?;
        mate_line_valid_until(position, history, pv, 0, &self.config, || {
            stop.load(Ordering::Acquire)
                || (time_ms != 0 && start.elapsed() >= Duration::from_millis(time_ms))
        })
        .then_some(pv)
    }
}

/// df-pn が証明した詰みの PV を対局履歴と終局ルールに照らして再生し、局面と履歴を元に戻す。
/// `start_depth` は探索の根から検証開始局面までの手数。
/// PV 外の応手に対する盤上の詰みは df-pn の証明に依存する。
pub fn mate_line_valid_for_game(
    pos: &mut Position,
    history: &mut History,
    line: &[Move],
    start_depth: usize,
    config: &Config,
) -> bool {
    mate_line_valid_until(pos, history, line, start_depth, config, || false)
}

/// 停止要求・期限を確認しながら対局用の PV を再生する。中断時も局面と履歴を戻す。
pub fn mate_line_valid_until(
    pos: &mut Position,
    history: &mut History,
    line: &[Move],
    start_depth: usize,
    config: &Config,
    interrupted: impl Fn() -> bool,
) -> bool {
    let admissible = |pos: &Position, history: &History, depth| {
        mate_rules_allow(pos, history, depth, config, &interrupted)
    };
    let Ok(plies) = i32::try_from(line.len()) else {
        return false;
    };
    // game_ply は次に指す手の番号。上限ちょうどの着手で詰ませられる。
    if start_depth >= history.len()
        || plies % 2 != 1
        || pos.game_ply().checked_add(plies - 1).is_none_or(|n| n > config.max_game_ply)
        || !history.matches(pos)
        || !admissible(pos, history, start_depth)
    {
        return false;
    }
    let original = history.len();
    let valid = line.iter().enumerate().all(|(i, &mv)| {
        let mut legal = MoveList::new();
        generate_legal_all(pos, &mut legal);
        let Some(&mv) = legal.iter().find(|m| m.raw() == mv.raw()) else {
            return false;
        };
        let check = pos.gives_check(mv);
        if i % 2 == 0 && !check {
            return false;
        }
        pos.do_move(mv, check);
        history.push(pos);
        admissible(pos, history, start_depth + i + 1)
    }) && {
        let mut replies = MoveList::new();
        generate_legal_all(pos, &mut replies);
        replies.is_empty()
    };
    for _ in original..history.len() {
        pos.undo_move(pos.state().last_move);
    }
    history.truncate(original);
    valid && !interrupted()
}

fn mate_rules_allow(
    pos: &Position,
    history: &History,
    depth: usize,
    config: &Config,
    interrupted: &impl Fn() -> bool,
) -> bool {
    !interrupted()
        && history.allows_mate_proof(if config.twofold_repetition { depth } else { 0 }, interrupted)
        && pos.declaration_win(config.entering_king_rule) == Move::NONE
        && (depth == 0
            || config.hand_repetition == HandRepetitionMode::Disabled
            || !matches!(
                pos.repetition_state(17),
                RepetitionState::Superior | RepetitionState::Inferior
            ))
}

#[derive(Clone, Copy)]
pub(super) struct ProbeControl<'a> {
    pub stop: &'a AtomicBool,
    pub clock: Option<(Instant, &'a ClockLimits)>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Interrupted;

impl ProbeControl<'_> {
    pub(super) fn time_ms(self) -> std::result::Result<u64, Interrupted> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(Interrupted);
        }
        let Some((start, limit)) = self.clock.and_then(|(start, budget)| {
            let time = budget.limits.time?;
            Some((start, budget.clock.map_or(time, |clock| time.min(clock.deadline))))
        }) else {
            return Ok(0);
        };
        let left = limit.saturating_sub(search_elapsed(start)).as_millis();
        if left == 0 {
            Err(Interrupted)
        } else {
            Ok(left.min(u64::MAX as u128) as u64)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Record {
    Unsearched,
    NoMate,
    NodeLimit(u32),
    Mate { first: Move, distance: u16 },
}

pub(super) struct LeafMateSearch {
    solver: Option<GameMateSolver>,
    pub(super) records: Vec<Record>,
}

impl LeafMateSearch {
    pub(super) fn new(budget: u32, plies: u8, capacity: usize) -> Result<Option<Self>> {
        ensure!(matches!(plies, 0 | 1 | 3 | 5), "invalid leaf mate plies");
        if budget == 0 && plies == 0 {
            return Ok(None);
        }
        let mut records = Vec::new();
        records.try_reserve_exact(capacity)?;
        Ok(Some(Self {
            solver: (budget != 0).then(|| GameMateSolver::new(1, MateMode::Speed)).transpose()?,
            records,
        }))
    }

    fn probe(
        &mut self,
        index: usize,
        pos: &mut Position,
        history: &mut History,
        config: &Config,
        depth: usize,
        control: ProbeControl<'_>,
    ) -> std::result::Result<Option<u16>, Interrupted> {
        if let Record::Mate { distance, .. } = self.records[index] {
            control.time_ms()?;
            return Ok(Some(distance));
        }
        if config.leaf_mate_plies != 0
            && let Some((first, distance)) = short::probe(pos, history, config, depth, control)?
        {
            self.records[index] = Record::Mate { first, distance };
            return Ok(Some(distance));
        }
        let Some(solver) = &mut self.solver else {
            return Ok(None);
        };
        let budget = config.leaf_dfpn_nodes_limit;
        let probe_start = rshogi_core::mate::dfpn::Instant::now();
        let time_ms = control.time_ms()?;
        match self.records[index] {
            Record::NoMate => return Ok(None),
            Record::NodeLimit(previous) if previous >= budget => return Ok(None),
            _ => (),
        }
        let limits = MateLimits {
            nodes: u64::from(budget),
            time_ms,
        };
        let result = solver.solve_from(pos, &limits, control.stop, probe_start);
        #[cfg(test)]
        if let Some(elapsed) = tests::AFTER_PROBE.get() {
            super::tests::ELAPSED.set(Some(elapsed));
        }
        control.time_ms()?;
        let record = match result {
            GameMateResult::Mate(line)
                if mate_line_valid_until(pos, history, line, depth, config, || {
                    control.time_ms().is_err()
                }) =>
            {
                Record::Mate {
                    first: line[0],
                    distance: line.len() as u16,
                }
            }
            GameMateResult::Interrupted => return Err(Interrupted),
            GameMateResult::NoMate => Record::NoMate,
            GameMateResult::Unknown => {
                if solver.nodes() >= limits.nodes {
                    Record::NodeLimit(budget)
                } else {
                    Record::Unsearched
                }
            }
            _ => Record::Unsearched,
        };
        control.time_ms()?;
        self.records[index] = record;
        Ok(if let Record::Mate { distance, .. } = record {
            Some(distance)
        } else {
            None
        })
    }
}

impl Search {
    pub(super) fn mate_move(&self, index: usize) -> Option<Move> {
        if let Record::Mate { first, .. } = self.leaf_mate.as_ref()?.records[index]
            && self.nodes[index].outcome == Some(Outcome::Win)
        {
            Some(first)
        } else {
            None
        }
    }

    pub(super) fn leaf_value(
        &mut self,
        index: usize,
        pos: &mut Position,
        history: &mut History,
        no_moves: bool,
        control: ProbeControl<'_>,
    ) -> std::result::Result<Option<f32>, Interrupted> {
        let terminal = self.set_terminal(index, pos, history, no_moves);
        if terminal.is_some() || index == 0 {
            return Ok(terminal);
        }
        let Some(mate) = &mut self.leaf_mate else {
            return Ok(None);
        };
        let Some(distance) =
            mate.probe(index, pos, history, &self.config, self.path.len(), control)?
        else {
            return Ok(None);
        };
        self.nodes[index].outcome = Some(Outcome::Win);
        if let Some(proofs) = &mut self.proofs {
            proofs[index].distance = distance;
        }
        Ok(Some(self.outcome_value(Outcome::Win, self.path.len())))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    thread_local! {
        pub(crate) static AFTER_PROBE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn no_mate_and_an_exhausted_budget_skip_only_the_applicable_probes() -> Result<()> {
        let mut mate = LeafMateSearch::new(1, 0, 2)?.unwrap();
        mate.records.resize(2, Record::Unsearched);
        let mut pos = Position::new();
        pos.set_sfen("8k/6S2/7G1/9/9/9/9/9/K8 b G 1")?;
        let mut history = History::new(&pos);
        let mut config = Config {
            leaf_dfpn_nodes_limit: 1,
            ..Config::default()
        };
        let control = ProbeControl {
            stop: &AtomicBool::new(false),
            clock: None,
        };
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control).unwrap(), None);
        assert!(matches!(mate.records[0], Record::NodeLimit(1)));
        let mut pawn = Position::new();
        pawn.set_sfen("8k/6S2/7G1/9/9/9/9/9/K8 b P 1")?;
        let mut pawn_history = History::new(&pawn);
        config.leaf_dfpn_nodes_limit = 10000;
        assert_eq!(mate.probe(1, &mut pawn, &mut pawn_history, &config, 0, control).unwrap(), None);
        assert!(matches!(mate.records[1], Record::NoMate));
        let previous_nodes = mate.solver.as_ref().unwrap().nodes();
        config.leaf_dfpn_nodes_limit = 1;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control).unwrap(), None);
        assert_eq!(mate.solver.as_ref().unwrap().nodes(), previous_nodes);
        config.leaf_dfpn_nodes_limit = 10000;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control).unwrap(), Some(1));
        let previous_nodes = mate.solver.as_ref().unwrap().nodes();
        assert_eq!(mate.probe(1, &mut pawn, &mut pawn_history, &config, 0, control).unwrap(), None);
        assert_eq!(mate.solver.as_ref().unwrap().nodes(), previous_nodes);
        Ok(())
    }
}
