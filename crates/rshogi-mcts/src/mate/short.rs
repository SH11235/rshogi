use super::{Config, History, Interrupted, ProbeControl, TerminalRules, mate_rules_allow};
use anyhow::{Result, ensure};
use rshogi_core::movegen::{ExtMoveBuffer, GenType, generate_with_type};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Hand, Move, Piece, Square};
use std::cell::Cell;
use std::sync::atomic::AtomicBool;

type Mate = (Move, u16);
type ProbeResult<T> = std::result::Result<Option<T>, Interrupted>;

/// 両玉のある対局局面で、`config.leaf_mate_plies` 手以内の詰みの初手と手数を調べる。
/// `history` はその局面までの対局履歴。探索後は局面と履歴を元に戻す。
pub fn short_mate_for_game(
    pos: &mut Position,
    history: &mut History,
    config: &Config,
) -> Result<Option<(Move, u16)>> {
    let plies = config.leaf_mate_plies;
    ensure!(matches!(plies, 0 | 1 | 3 | 5), "invalid leaf mate plies");
    ensure!(history.matches(pos), "history does not end at the root position");
    if plies == 0 {
        return Ok(None);
    }
    pos.try_reserve_move_history(usize::from(plies))?;
    history.reserve(usize::from(plies))?;
    let control = ProbeControl {
        cancel: None,
        interrupt: None,
        stop: &AtomicBool::new(false),
        clock: None,
    };
    Ok(probe(pos, history, config, 0, control).ok().and_then(|(mate, _)| mate))
}

pub(super) fn probe(
    pos: &mut Position,
    history: &mut History,
    config: &Config,
    depth: usize,
    control: ProbeControl<'_>,
) -> std::result::Result<(Option<Mate>, bool), Interrupted> {
    let probe = ShortMate {
        rules: config.terminal_rules(),
        control,
        checked_rules: Cell::new(false),
    };
    let result = probe.attack(pos, history, depth, config.leaf_mate_plies)?;
    control.time_ms()?;
    Ok((result, result.is_none() && !probe.checked_rules.get()))
}

struct ShortMate<'a> {
    rules: TerminalRules,
    control: ProbeControl<'a>,
    checked_rules: Cell<bool>,
}

impl ShortMate<'_> {
    fn allowed(&self, pos: &Position, history: &History, depth: usize, mated: bool) -> bool {
        self.checked_rules.set(true);
        mate_rules_allow(pos, history, depth, self.rules, mated, &|| {
            self.control.time_ms().is_err()
        })
    }

    fn attack(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        plies: u8,
    ) -> ProbeResult<Mate> {
        self.control.time_ms()?;
        if pos.game_ply() > self.rules.max_game_ply {
            return Ok(None);
        }
        let in_check = pos.in_check();
        if !in_check {
            let found = pos.mate_1ply();
            if let Some(mv) = pos.to_move(found).filter(|mv| !mv.is_none())
                && pos.pseudo_legal(mv)
                && pos.is_legal(mv)
                && pos.gives_check(mv)
                && self.play_check(pos, history, depth, mv, 1)?.is_some()
            {
                return Ok(self.allowed(pos, history, depth, false).then_some((mv, 1)));
            }
            if plies == 1 {
                return Ok(None);
            }
        }

        let mut checks = ExtMoveBuffer::new();
        let kind = if in_check {
            GenType::EvasionsAll
        } else {
            GenType::ChecksAll
        };
        generate_with_type(pos, kind, &mut checks, None);
        for mv in checks.iter().map(|ext| ext.mv) {
            if pos.is_legal(mv)
                && (!in_check || pos.gives_check(mv))
                && let Some(distance) = self.play_check(pos, history, depth, mv, plies)?
            {
                return Ok(self.allowed(pos, history, depth, false).then_some((mv, distance)));
            }
        }
        Ok(None)
    }

    fn play_check(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        mv: Move,
        plies: u8,
    ) -> ProbeResult<u16> {
        let len = history.len();
        pos.do_move(mv, true);
        history.push(pos);
        let result = self.defend(pos, history, depth + 1, plies - 1);
        pos.undo_move(mv);
        history.truncate(len);
        Ok(result?.map(|distance| distance + 1))
    }

    fn defend(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        plies: u8,
    ) -> ProbeResult<u16> {
        self.control.time_ms()?;
        let mut evasions = ExtMoveBuffer::new();
        generate_with_type(pos, GenType::EvasionsAll, &mut evasions, None);
        let len = history.len();
        let mut longest = 0;
        for mv in evasions.iter().map(|ext| ext.mv) {
            if !pos.is_legal(mv) {
                continue;
            }
            if plies == 0 || pos.game_ply() >= self.rules.max_game_ply {
                return Ok(None);
            }
            pos.do_move(mv, pos.gives_check(mv));
            history.push(pos);
            let result = self.attack(pos, history, depth + 1, plies - 1);
            pos.undo_move(mv);
            history.truncate(len);
            let Some((_, distance)) = result? else {
                return Ok(None);
            };
            longest = longest.max(distance + 1);
        }
        // 盤上の応手で逃れている枝では、対局履歴を走査する必要がない。
        Ok(self.allowed(pos, history, depth, longest == 0).then_some(longest))
    }
}

const REFUTATION_SLOTS: usize = 1 << 15;

#[derive(Clone, Copy)]
struct Refutation {
    key: u64,
    ply: i32,
    side: Color,
    hands: [Hand; 2],
    board: [Piece; Square::NUM],
}

impl Refutation {
    fn new(pos: &Position) -> Self {
        let mut board = [Piece::NONE; Square::NUM];
        for square in pos.occupied().iter() {
            board[square.index()] = pos.piece_on(square);
        }
        Self {
            key: pos.key(),
            ply: pos.game_ply(),
            side: pos.side_to_move(),
            hands: [pos.hand(Color::Black), pos.hand(Color::White)],
            board,
        }
    }

    fn matches(&self, pos: &Position) -> bool {
        self.key == pos.key()
            && self.ply == pos.game_ply()
            && self.side == pos.side_to_move()
            && self.hands == [pos.hand(Color::Black), pos.hand(Color::White)]
            && self.board == Self::new(pos).board
    }
}

pub(super) struct RefutationCache(Vec<Option<Refutation>>);

impl RefutationCache {
    pub(super) fn new() -> Result<Self> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(REFUTATION_SLOTS)?;
        entries.resize(REFUTATION_SLOTS, None);
        Ok(Self(entries))
    }

    pub(super) fn probe(
        &mut self,
        pos: &mut Position,
        history: &mut History,
        config: &Config,
        depth: usize,
        control: ProbeControl<'_>,
    ) -> ProbeResult<Mate> {
        control.time_ms()?;
        let entry = &mut self.0[((pos.key() >> 1) as usize) % REFUTATION_SLOTS];
        if entry.as_ref().is_some_and(|old| old.matches(pos)) {
            return Ok(None);
        }
        let (mate, independent) = probe(pos, history, config, depth, control)?;
        // 終局規則を照合した枝が一つでもあれば、履歴の異なる同一局面へ不詰めを転用しない。
        if independent {
            *entry = Some(Refutation::new(pos));
        }
        Ok(mate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refutation_cache_does_not_store_mate_blocked_by_repetition() -> Result<()> {
        let config = Config {
            leaf_mate_plies: 5,
            max_game_ply: 13,
            ..Config::default()
        };
        let control = ProbeControl {
            cancel: None,
            interrupt: None,
            stop: &AtomicBool::new(false),
            clock: None,
        };
        let mut pos = Position::new();
        pos.set_sfen("7k1/9/7G1/9/5g1+R1/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        for mv in ["2c2d", "2a1b", "2d2c", "1b2a"].into_iter().cycle().take(10) {
            let mv = pos.to_move(Move::from_usi(mv).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
        }

        let mut cache = RefutationCache::new()?;
        assert_eq!(probe(&mut pos, &mut history, &config, 0, control), Ok((None, false)));
        assert_eq!(cache.probe(&mut pos, &mut history, &config, 0, control), Ok(None));
        let slot = ((pos.key() >> 1) as usize) % REFUTATION_SLOTS;
        assert!(cache.0[slot].is_none());

        let mut fresh = History::new(&pos);
        assert!(matches!(
            cache.probe(&mut pos, &mut fresh, &config, 0, control),
            Ok(Some((_, 3)))
        ));
        Ok(())
    }

    #[test]
    fn refutation_cache_checks_board_when_position_hash_collides() -> Result<()> {
        let config = Config {
            leaf_mate_plies: 5,
            ..Config::default()
        };
        let control = ProbeControl {
            cancel: None,
            interrupt: None,
            stop: &AtomicBool::new(false),
            clock: None,
        };
        let mut cache = RefutationCache::new()?;
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        assert_eq!(cache.probe(&mut pos, &mut history, &config, 0, control), Ok(None));
        let slot = ((pos.key() >> 1) as usize) % REFUTATION_SLOTS;
        let refuted_board = cache.0[slot].expect("board-only refutation").board;

        pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
        history = History::new(&pos);
        let slot = ((pos.key() >> 1) as usize) % REFUTATION_SLOTS;
        cache.0[slot] = Some(Refutation {
            board: refuted_board,
            ..Refutation::new(&pos)
        });
        let mate = cache.probe(&mut pos, &mut history, &config, 0, control);
        assert!(matches!(mate, Ok(Some((_, 1)))));
        Ok(())
    }
}
