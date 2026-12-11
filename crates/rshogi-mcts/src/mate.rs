//! 根と葉の df-pn と、対局ルール下での詰みの検証。

use super::*;
use rshogi_core::mate::dfpn::{
    GameMateProof, GameMateResult, GameMateSolver, MateLimits, MateMode,
};

mod background;
mod short;
pub(super) use background::{BackgroundMate, write_shared_mates};
pub(super) use short::RefutationCache;

/// 5 手判定の反証キャッシュを作る。5 手以外では使わない。
pub(super) fn refutation_cache(plies: u8) -> Result<Option<RefutationCache>> {
    (plies == 5).then(RefutationCache::new).transpose()
}
pub use short::short_mate_for_game;

const ROOT_PROOF_NODES: usize = 16_384;
const LEAF_PROOF_NODES: usize = 256;

/// 対局の根で使う df-pn 探索器。
pub struct RootMateSearch {
    solver: GameMateSolver,
    proof: GameMateProof,
    rules: TerminalRules,
    nodes: u64,
}

impl RootMateSearch {
    /// 指定サイズの置換表を確保する。ノード上限 0 は無制限。
    pub fn new(config: &Config, nodes: u64, hash_mb: usize) -> Result<Self> {
        Ok(Self {
            solver: GameMateSolver::new(hash_mb, Default::default())?,
            proof: GameMateProof::new(ROOT_PROOF_NODES),
            rules: config.terminal_rules(),
            nodes,
        })
    }

    /// df-pn が証明し、全応手を対局ルール下で検証できた詰み手順を返す。時間上限 0 は無制限。
    pub fn probe(
        &mut self,
        position: &mut Position,
        history: &mut History,
        time_ms: u64,
        start: rshogi_core::mate::dfpn::Instant,
        stop: &AtomicBool,
    ) -> Option<&[Move]> {
        if stop.load(Ordering::Relaxed) || !history.matches(position) {
            return None;
        }
        position.try_reserve_move_history(GameMateSolver::MAX_LINE_PLY).ok()?;
        history.reserve(GameMateSolver::MAX_LINE_PLY).ok()?;
        let limits = MateLimits {
            nodes: self.nodes,
            time_ms,
        };
        let original = history.len();
        let result = self.solver.solve_verified_from(
            position,
            &limits,
            stop,
            start,
            &mut self.proof,
            proof_rules(history, 0, self.rules, || {
                stop.load(Ordering::Acquire)
                    || (time_ms != 0 && start.elapsed() >= Duration::from_millis(time_ms))
            }),
        );
        history.truncate(original);
        match result {
            GameMateResult::Mate(pv) => Some(pv),
            _ => None,
        }
    }
}

/// 指定された 1 本の詰み手順を対局履歴と終局ルールに照らして再生し、局面と履歴を元に戻す。
/// `start_depth` は探索の根から検証開始局面までの手数。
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
    let rules = config.terminal_rules();
    let admissible = |pos: &Position, history: &History, depth, mated| {
        mate_rules_allow(pos, history, depth, rules, mated, &interrupted)
    };
    if start_depth >= history.len()
        || line.len().is_multiple_of(2)
        || !history.matches(pos)
        || !admissible(pos, history, start_depth, false)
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
        let depth = start_depth + i + 1;
        if i + 1 == line.len() {
            let mut replies = MoveList::new();
            generate_legal_all(pos, &mut replies);
            replies.is_empty() && admissible(pos, history, depth, true)
        } else {
            admissible(pos, history, depth, false)
        }
    });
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
    rules: TerminalRules,
    mated: bool,
    interrupted: &impl Fn() -> bool,
) -> bool {
    terminal_outcome(rules, pos, history, depth, mated, interrupted).is_ok_and(|terminal| {
        if mated {
            terminal.outcome == Some(Outcome::Loss) && terminal.scope == TerminalScope::Position
        } else {
            terminal.outcome.is_none()
        }
    })
}

fn proof_rules<'a>(
    history: &'a mut History,
    start_depth: usize,
    rules: TerminalRules,
    interrupted: impl Fn() -> bool + 'a,
) -> impl FnMut(&Position, usize, bool) -> bool + 'a {
    let original = history.len();
    move |pos, ply, mated| {
        if ply != 0 {
            // 深さ優先で枝を移るときは、共通の祖先まで履歴を戻す。
            history.truncate(original + ply - 1);
            history.push(pos);
        }
        mate_rules_allow(pos, history, start_depth + ply, rules, mated, &interrupted)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ProbeControl<'a> {
    pub cancel: Option<&'a AtomicBool>,
    pub stop: &'a AtomicBool,
    pub clock: Option<(Instant, &'a ClockLimits)>,
    pub interrupt: Option<&'a dyn Fn() -> bool>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Interrupted;

impl ProbeControl<'_> {
    pub(super) fn time_ms(self) -> std::result::Result<u64, Interrupted> {
        if self.stop.load(Ordering::Relaxed) || self.interrupt.is_some_and(|interrupt| interrupt())
        {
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
    ShortNoMate,
    NoMate,
    NodeLimit(u32),
    Mate { first: Move, distance: u16 },
}

pub(super) struct LeafMateSearch {
    dfpn: Option<(GameMateSolver, GameMateProof)>,
    pub(super) refutations: Option<RefutationCache>,
    pub(super) records: Vec<Record>,
}

#[cfg(feature = "leaf-mate-bench")]
pub struct LeafMateBenchmark {
    search: LeafMateSearch,
    config: Config,
    stop: AtomicBool,
}

#[cfg(feature = "leaf-mate-bench")]
impl LeafMateBenchmark {
    /// ワーカーと同じ未探索葉の記録と、必要なら5手不詰めキャッシュを確保する。
    pub fn new(use_cache: bool) -> Result<Self> {
        let config = Config {
            leaf_mate_plies: 5,
            history_window_repetition: true,
            max_game_ply: 100_000,
            ..Config::default()
        };
        let mut search = LeafMateSearch::with_refutations(
            config.leaf_dfpn_nodes_limit,
            5,
            1,
            if use_cache {
                refutation_cache(5)?
            } else {
                None
            },
        )?
        .expect("five-ply leaf mate is enabled");
        search.records.push(Record::Unsearched);
        Ok(Self {
            search,
            config,
            stop: AtomicBool::new(false),
        })
    }

    /// SFENを開始局面として、計測前に着手と終局判定の履歴領域を確保する。
    pub fn prepare(pos: &mut Position) -> Result<History> {
        pos.try_reserve_move_history(5)?;
        let mut history = History::new(pos);
        history.reserve(5)?;
        Ok(history)
    }

    /// 未探索の葉を、期限なしで1回判定する。
    pub fn probe(&mut self, pos: &mut Position, history: &mut History) -> Option<(Move, u16)> {
        self.search.records[0] = Record::Unsearched;
        let control = ProbeControl {
            stop: &self.stop,
            cancel: None,
            clock: None,
            interrupt: None,
        };
        self.search
            .probe(0, pos, history, &self.config, 1, control)
            .expect("benchmark cannot be interrupted");
        match self.search.records[0] {
            Record::Mate { first, distance } => Some((first, distance)),
            _ => None,
        }
    }
}

impl LeafMateSearch {
    pub(super) fn new(budget: u32, plies: u8, capacity: usize) -> Result<Option<Self>> {
        ensure!(matches!(plies, 0 | 1 | 3 | 5), "invalid leaf mate plies");
        let refutations = (plies == 5).then(RefutationCache::new).transpose()?;
        Self::with_refutations(budget, plies, capacity, refutations)
    }

    /// 葉では調べず、別スレッドで証明した詰みの初手だけを記録する。
    pub(super) fn records_only(capacity: usize) -> Result<Self> {
        let mut records = Vec::new();
        records.try_reserve_exact(capacity)?;
        Ok(Self {
            dfpn: None,
            refutations: None,
            records,
        })
    }

    pub(super) fn with_refutations(
        budget: u32,
        plies: u8,
        capacity: usize,
        refutations: Option<RefutationCache>,
    ) -> Result<Option<Self>> {
        if budget == 0 && plies == 0 {
            return Ok(None);
        }
        let mut records = Vec::new();
        records.try_reserve_exact(capacity)?;
        Ok(Some(Self {
            dfpn: (budget != 0)
                .then(|| {
                    GameMateSolver::new(1, MateMode::Speed)
                        .map(|solver| (solver, GameMateProof::new(LEAF_PROOF_NODES)))
                })
                .transpose()?,
            refutations,
            records,
        }))
    }

    pub(super) fn probe(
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
        if config.leaf_mate_plies != 0 && matches!(self.records[index], Record::Unsearched) {
            let mate = match &self.refutations {
                Some(cache) => cache.probe(pos, history, config, depth, control)?,
                None => short::probe(pos, history, config, depth, control)?.0,
            };
            if let Some((first, distance)) = mate {
                self.records[index] = Record::Mate { first, distance };
                return Ok(Some(distance));
            }
            self.records[index] = Record::ShortNoMate;
        } else if self.dfpn.is_none() {
            control.time_ms()?;
            return Ok(None);
        }
        let Some((solver, proof)) = &mut self.dfpn else {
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
        let original = history.len();
        let result = solver.solve_verified_cancellable_from(
            pos,
            &limits,
            (control.stop, control.cancel),
            probe_start,
            proof,
            proof_rules(history, depth, config.terminal_rules(), || control.time_ms().is_err()),
        );
        history.truncate(original);
        #[cfg(test)]
        if let Some(elapsed) = tests::AFTER_PROBE.get() {
            super::tests::ELAPSED.set(Some(elapsed));
        }
        control.time_ms()?;
        let record = match result {
            GameMateResult::Mate(line) => Record::Mate {
                first: line[0],
                distance: line.len() as u16,
            },
            GameMateResult::Interrupted => return Err(Interrupted),
            GameMateResult::NoMate => Record::NoMate,
            GameMateResult::Unknown => {
                if solver.nodes() >= limits.nodes {
                    Record::NodeLimit(budget)
                } else if config.leaf_mate_plies != 0 {
                    Record::ShortNoMate
                } else {
                    Record::Unsearched
                }
            }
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
    use crate::tests::play;

    thread_local! {
        pub(crate) static AFTER_PROBE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn completed_short_refutation_survives_a_leaf_retry() -> Result<()> {
        let mut mate = LeafMateSearch::new(0, 3, 1)?.unwrap();
        mate.records.push(Record::Unsearched);
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        let config = Config {
            leaf_mate_plies: 3,
            ..Config::default()
        };
        let stop = AtomicBool::new(true);
        let checks = std::cell::Cell::new(0);
        let interrupt = || {
            checks.set(checks.get() + 1);
            false
        };
        let control = ProbeControl {
            interrupt: Some(&interrupt),
            stop: &stop,
            clock: None,
            cancel: None,
        };
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control), Err(Interrupted));
        assert!(matches!(mate.records[0], Record::Unsearched));

        stop.store(false, Ordering::Relaxed);
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control), Ok(None));
        assert!(matches!(mate.records[0], Record::ShortNoMate));

        checks.set(0);
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control), Ok(None));
        assert_eq!(checks.get(), 1);
        Ok(())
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
            cancel: None,
            interrupt: None,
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
        let previous_nodes = mate.dfpn.as_ref().unwrap().0.nodes();
        config.leaf_dfpn_nodes_limit = 1;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control).unwrap(), None);
        assert_eq!(mate.dfpn.as_ref().unwrap().0.nodes(), previous_nodes);
        config.leaf_dfpn_nodes_limit = 10000;
        assert_eq!(mate.probe(0, &mut pos, &mut history, &config, 0, control).unwrap(), Some(1));
        let previous_nodes = mate.dfpn.as_ref().unwrap().0.nodes();
        assert_eq!(mate.probe(1, &mut pawn, &mut pawn_history, &config, 0, control).unwrap(), None);
        assert_eq!(mate.dfpn.as_ref().unwrap().0.nodes(), previous_nodes);
        Ok(())
    }

    fn probe_both(
        pos: &mut Position,
        history: &mut History,
        config: &Config,
        depth: usize,
    ) -> Result<(Option<usize>, Option<u16>)> {
        let stop = AtomicBool::new(false);
        let before = pos.to_sfen();
        let saved = history.clone();
        let mut root = RootMateSearch::new(config, 10_000, 1)?;
        let root = root
            .probe(pos, history, 0, rshogi_core::mate::dfpn::Instant::now(), &stop)
            .map(<[Move]>::len);
        assert_eq!(pos.to_sfen(), before);
        assert!(history.continues(&saved) && saved.continues(history));

        let mut leaf = LeafMateSearch::new(10_000, 0, 1)?.unwrap();
        leaf.records.push(Record::Unsearched);
        pos.try_reserve_move_history(GameMateSolver::MAX_LINE_PLY)?;
        history.reserve(GameMateSolver::MAX_LINE_PLY)?;
        let leaf = leaf
            .probe(
                0,
                pos,
                history,
                config,
                depth,
                ProbeControl {
                    cancel: None,
                    interrupt: None,
                    stop: &stop,
                    clock: None,
                },
            )
            .unwrap();
        assert_eq!(pos.to_sfen(), before);
        assert!(history.continues(&saved) && saved.continues(history));
        Ok((root, leaf))
    }

    #[test]
    fn all_mate_probes_use_the_leaf_draw_limit_at_checkmate() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("9/6R1k/6N2/7G1/9/9/9/9/4K4 w G 10")?;
        let mut history = History::new(&pos);
        play(&mut pos, &mut history, "1b1a");
        let mut config = Config {
            max_game_ply: 11,
            leaf_dfpn_nodes_limit: 10_000,
            leaf_mate_plies: 1,
            ..Config::default()
        };
        let (mv, distance) = short_mate_for_game(&mut pos, &mut history, &config)?.unwrap();
        assert_eq!(distance, 1);
        for (history_window_repetition, cap, expected) in
            [(false, 11, true), (true, 11, false), (true, 12, true)]
        {
            config.history_window_repetition = history_window_repetition;
            config.max_game_ply = cap;
            assert_eq!(
                mate_line_valid_for_game(&mut pos, &mut history, &[mv], 0, &config),
                expected
            );
            assert_eq!(short_mate_for_game(&mut pos, &mut history, &config)?.is_some(), expected);
            let dfpn = Config {
                leaf_mate_plies: 0,
                ..config.clone()
            };
            assert_eq!(
                probe_both(&mut pos, &mut history, &dfpn, 1)?,
                (expected.then_some(1), expected.then_some(1))
            );
        }
        Ok(())
    }

    #[test]
    fn dfpn_rejects_fourfold_repetition_outside_the_pv() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("7k1/9/7G1/9/5g1+R1/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        for mv in ["2c2d", "2a1b", "2d2c", "1b2a"].into_iter().cycle().take(10) {
            play(&mut pos, &mut history, mv);
        }
        let config = Config {
            max_game_ply: 13,
            leaf_dfpn_nodes_limit: 10_000,
            ..Config::default()
        };
        let pv = ["2d2c", "1b1a", "2c2b"].map(|s| Move::from_usi(s).unwrap());
        assert!(mate_line_valid_for_game(&mut pos, &mut history, &pv, 0, &config));
        assert_eq!(probe_both(&mut pos, &mut history, &config, 1)?, (None, None));
        let mut fresh = History::new(&pos);
        assert_eq!(probe_both(&mut pos, &mut fresh, &config, 0)?, (Some(3), Some(3)));
        for mv in ["2d2c", "1b2a"] {
            play(&mut pos, &mut history, mv);
        }
        assert_eq!(history.outcome(), Some(Outcome::Draw));
        Ok(())
    }

    #[test]
    fn dfpn_rejects_twofold_repetition_outside_the_pv_at_a_leaf() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("7k1/9/7G1/9/5g1+R1/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        for mv in ["2c2d", "2a1b"] {
            play(&mut pos, &mut history, mv);
        }
        let mut config = Config {
            leaf_dfpn_nodes_limit: 10_000,
            ..Config::default()
        };
        assert_eq!(probe_both(&mut pos, &mut history, &config, 2)?, (Some(3), Some(3)));
        config.twofold_repetition = true;
        let pv = ["2d2c", "1b1a", "2c2b"].map(|s| Move::from_usi(s).unwrap());
        assert!(mate_line_valid_for_game(&mut pos, &mut history, &pv, 2, &config));
        assert_eq!(probe_both(&mut pos, &mut history, &config, 2)?, (Some(3), None));
        config.history_window_repetition = true;
        config.twofold_repetition = false;
        assert_eq!(probe_both(&mut pos, &mut history, &config, 2)?, (None, None));
        Ok(())
    }

    #[test]
    fn dfpn_rejects_hand_repetition_outside_the_pv() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("7k1/9/7G1/9/5g1+R1/9/9/9/4K4 b P 1")?;
        let mut history = History::new(&pos);
        for mv in [
            "P*4f", "4e4f", "5i4i", "4f4e", "4i5i", "2a1a", "2c2d", "1a1b",
        ] {
            play(&mut pos, &mut history, mv);
        }
        let mut config = Config {
            leaf_dfpn_nodes_limit: 10_000,
            ..Config::default()
        };
        assert_eq!(probe_both(&mut pos, &mut history, &config, 0)?, (Some(3), Some(3)));
        let pv = ["2d2c", "1b1a", "2c2b"].map(|s| Move::from_usi(s).unwrap());
        for mode in [HandRepetitionMode::LeafValue, HandRepetitionMode::Proven] {
            config.hand_repetition = mode;
            assert!(mate_line_valid_for_game(&mut pos, &mut history, &pv, 0, &config));
            assert_eq!(probe_both(&mut pos, &mut history, &config, 0)?, (None, None));
        }
        for mv in ["2d2c", "1b2a"] {
            play(&mut pos, &mut history, mv);
        }
        assert_eq!(pos.repetition_state(17), RepetitionState::Inferior);
        Ok(())
    }

    #[test]
    fn dfpn_rejects_a_try_outside_the_pv() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("K8/9/9/9/2+R6/9/3k5/2s1g1R2/9 b B 1")?;
        let mut history = History::new(&pos);
        let mut config = Config {
            leaf_dfpn_nodes_limit: 10_000,
            ..Config::default()
        };
        assert_eq!(probe_both(&mut pos, &mut history, &config, 0)?, (Some(9), Some(9)));
        config.entering_king_rule = EnteringKingRule::TryRule;
        let pv = [
            "B*1b", "6g5g", "7e5e", "5g6h", "3h5h", "6h7g", "1b7h+", "7g7f", "G*7g",
        ]
        .map(|s| Move::from_usi(s).unwrap());
        assert!(mate_line_valid_for_game(&mut pos, &mut history, &pv, 0, &config));
        assert_eq!(probe_both(&mut pos, &mut history, &config, 0)?, (None, None));
        for mv in ["B*1b", "6g6h", "7e7h"] {
            play(&mut pos, &mut history, mv);
        }
        assert_eq!(pos.declaration_win(EnteringKingRule::TryRule).to_usi(), "6h5i");
        Ok(())
    }

    #[test]
    fn dfpn_rejects_a_longer_defense_outside_the_pv_at_the_game_limit() -> Result<()> {
        let stop = AtomicBool::new(false);
        let limits = MateLimits {
            nodes: 10_000,
            time_ms: 0,
        };
        for (mode, sfen, old_len, longest) in [
            (MateMode::Power, "K8/9/9/9/6p2/1+R7/1R7/4kl3/9 b Sp 1", 11, 13),
            (MateMode::Speed, "K8/9/9/9/4p4/3k5/5B3/4G+R3/1S7 b S 1", 13, 15),
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen)?;
            let mut history = History::new(&pos);
            let mut config = Config {
                max_game_ply: old_len,
                leaf_dfpn_nodes_limit: 10_000,
                ..Config::default()
            };
            let mut solver = GameMateSolver::new(1, mode)?;
            let GameMateResult::Mate(old_pv) = solver.solve(&mut pos, &limits, &stop) else {
                panic!("expected an ordinary df-pn proof");
            };
            assert_eq!(old_pv.len(), old_len as usize);
            assert!(mate_line_valid_for_game(&mut pos, &mut history, old_pv, 0, &config));
            let (first, reply) = (old_pv[0], old_pv[1]);
            let GameMateResult::Mate(line) = solver.solve_verified_from(
                &mut pos,
                &limits,
                &stop,
                rshogi_core::mate::dfpn::Instant::now(),
                &mut GameMateProof::new(LEAF_PROOF_NODES),
                |_, _, _| true,
            ) else {
                panic!("expected a complete proof tree");
            };
            assert_eq!((line[0], line.len()), (first, longest));
            assert_ne!(line[1], reply);

            let probe = |pos: &mut Position, history: &mut History, config: &Config| {
                let (root, leaf) = probe_both(pos, history, config, 0)?;
                Ok::<_, anyhow::Error>(match mode {
                    MateMode::Power => root,
                    MateMode::Speed => leaf.map(usize::from),
                })
            };
            assert_eq!(probe(&mut pos, &mut history, &config)?, None);
            config.max_game_ply = longest as i32;
            assert_eq!(probe(&mut pos, &mut history, &config)?, Some(longest));
        }
        Ok(())
    }
}
