//! 葉の df-pn と、対局ルール下での詰み手順の検証。

use super::*;
use rshogi_core::mate::dfpn::{DfpnSolver, MateLimits, MateMode, MateResult};

/// df-pn の手順が対局履歴と終局ルールの下でも詰みを証明するか判定し、局面と履歴を元に戻す。
/// df-pn は変化木を返さないため、受け方に手順外の合法応手がある証明は採用しない。
pub fn mate_line_valid_for_game(
    pos: &mut Position,
    history: &mut History,
    line: &[Move],
    config: &Config,
) -> bool {
    let Ok(plies) = i32::try_from(line.len()) else {
        return false;
    };
    // game_ply は次に指す手の番号。上限ちょうどの着手で詰ませられる。
    if plies % 2 != 1
        || pos.game_ply().checked_add(plies - 1).is_none_or(|n| n > config.max_game_ply)
        || !history.matches(pos)
        || history.outcome().is_some()
        || pos.declaration_win(config.entering_king_rule) != Move::NONE
    {
        return false;
    }
    let original = history.len();
    let valid = line.iter().enumerate().all(|(i, &mv)| {
        let mut legal = MoveList::new();
        generate_legal_all(pos, &mut legal);
        if !legal.as_slice().contains(&mv) {
            return false;
        }
        let check = pos.gives_check(mv);
        if (i % 2 == 0 && !check) || (i % 2 == 1 && legal.len() != 1) {
            return false;
        }
        pos.do_move(mv, check);
        history.push(pos);
        history.outcome().is_none()
            && pos.declaration_win(config.entering_king_rule) == Move::NONE
            && (!config.twofold_repetition || history.tree_repetition(history.len() - 1).is_none())
            && (config.hand_repetition == HandRepetitionMode::Disabled
                || !matches!(
                    pos.repetition_state(17),
                    RepetitionState::Superior | RepetitionState::Inferior
                ))
    }) && {
        let mut replies = MoveList::new();
        generate_legal_all(pos, &mut replies);
        replies.is_empty()
    };
    for &mv in line[..history.len() - original].iter().rev() {
        pos.undo_move(mv);
    }
    history.truncate(original);
    valid
}

#[derive(Clone, Copy)]
pub(super) enum Record {
    Unsearched,
    NoMate,
    NodeLimit(u32),
    Mate { first: Move, distance: u16 },
}

pub(super) struct LeafMateSearch {
    solver: DfpnSolver,
    pub(super) records: Vec<Record>,
}

impl LeafMateSearch {
    pub(super) fn new(budget: u32, capacity: usize) -> Result<Option<Self>> {
        if budget == 0 {
            return Ok(None);
        }
        let mut records = Vec::new();
        records.try_reserve_exact(capacity)?;
        Ok(Some(Self {
            solver: DfpnSolver::with_mode(1, MateMode::Speed),
            records,
        }))
    }

    fn probe(
        &mut self,
        index: usize,
        pos: &mut Position,
        history: &mut History,
        config: &Config,
        stop: &AtomicBool,
    ) -> Option<u16> {
        let budget = config.leaf_dfpn_nodes_limit;
        match self.records[index] {
            Record::Mate { distance, .. } => return Some(distance),
            Record::NoMate => return None,
            Record::NodeLimit(previous) if previous >= budget => return None,
            _ => (),
        }
        let limits = MateLimits {
            nodes: u64::from(budget),
            time_ms: 0,
        };
        match self.solver.solve(pos, &limits, stop, |_| {}) {
            MateResult::Mate(line) if mate_line_valid_for_game(pos, history, &line, config) => {
                let distance = u16::try_from(line.len()).ok()?;
                self.records[index] = Record::Mate {
                    first: line[0],
                    distance,
                };
                return Some(distance);
            }
            MateResult::NoMate => self.records[index] = Record::NoMate,
            MateResult::Unknown if self.solver.nodes() >= limits.nodes => {
                self.records[index] = Record::NodeLimit(budget)
            }
            _ => (),
        }
        None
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
        stop: &AtomicBool,
    ) -> Option<f32> {
        self.set_terminal(index, pos, history, no_moves).or_else(|| {
            if index == 0 {
                return None;
            }
            let distance =
                self.leaf_mate.as_mut()?.probe(index, pos, history, &self.config, stop)?;
            self.nodes[index].outcome = Some(Outcome::Win);
            if let Some(proofs) = &mut self.proofs {
                proofs[index].distance = distance;
            }
            Some(self.outcome_value(Outcome::Win, self.path.len()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_mate_and_an_exhausted_budget_skip_only_the_applicable_probes() -> Result<()> {
        let mut mate = LeafMateSearch::new(1, 2)?.unwrap();
        mate.records.resize(2, Record::Unsearched);
        let mut pos = Position::new();
        pos.set_sfen("8k/6S2/7G1/9/9/9/9/9/K8 b G 1")?;
        let mut history = History::new(&pos);
        let mut config = Config {
            leaf_dfpn_nodes_limit: 1,
            ..Config::default()
        };
        let stop = AtomicBool::new(false);
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, &stop), None);
        assert!(matches!(mate.records[0], Record::NodeLimit(1)));
        let mut pawn = Position::new();
        pawn.set_sfen("8k/6S2/7G1/9/9/9/9/9/K8 b P 1")?;
        let mut pawn_history = History::new(&pawn);
        config.leaf_dfpn_nodes_limit = 10000;
        assert_eq!(mate.probe(1, &mut pawn, &mut pawn_history, &config, &stop), None);
        assert!(matches!(mate.records[1], Record::NoMate));
        let previous_nodes = mate.solver.nodes();
        config.leaf_dfpn_nodes_limit = 1;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, &stop), None);
        assert_eq!(mate.solver.nodes(), previous_nodes);
        config.leaf_dfpn_nodes_limit = 10000;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, &stop), Some(1));
        let previous_nodes = mate.solver.nodes();
        assert_eq!(mate.probe(1, &mut pawn, &mut pawn_history, &config, &stop), None);
        assert_eq!(mate.solver.nodes(), previous_nodes);
        Ok(())
    }
}
