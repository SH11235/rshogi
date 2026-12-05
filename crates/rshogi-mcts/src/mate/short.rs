use super::{
    Config, HandRepetitionMode, History, Interrupted, ProbeControl, TerminalRules, mate_rules_allow,
};
use anyhow::{Result, ensure};
use rshogi_core::movegen::{
    ExtMoveBuffer, GenType, generate_king_evasions, generate_non_king_evasions_all,
    generate_with_type,
};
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
        track_hand_repetition: !config.dlshogi_repetition
            && config.hand_repetition != HandRepetitionMode::Disabled,
    };
    let result = match config.leaf_mate_plies {
        1 => probe.attack::<1>(pos, history, depth),
        3 => probe.attack::<3>(pos, history, depth),
        5 => probe.attack::<5>(pos, history, depth),
        _ => unreachable!("validated leaf mate plies"),
    }?;
    control.time_ms()?;
    Ok((result, result.is_none() && !probe.checked_rules.get()))
}

struct ShortMate<'a> {
    rules: TerminalRules,
    control: ProbeControl<'a>,
    checked_rules: Cell<bool>,
    track_hand_repetition: bool,
}

impl ShortMate<'_> {
    fn allowed(&self, pos: &Position, history: &History, depth: usize, mated: bool) -> bool {
        self.checked_rules.set(true);
        mate_rules_allow(pos, history, depth, self.rules, mated, &|| {
            self.control.time_ms().is_err()
        })
    }

    fn attack<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
    ) -> ProbeResult<Mate> {
        self.control.time_ms()?;
        if pos.game_ply() > self.rules.max_game_ply {
            return Ok(None);
        }
        let in_check = pos.in_check();
        if !in_check && PLIES == 1 {
            let result = self.mate_in_one(pos, history, depth)?;
            return Ok(result.filter(|_| self.allowed(pos, history, depth, false)));
        }

        let mut checks = ExtMoveBuffer::new();
        let kind = if in_check {
            GenType::EvasionsAll
        } else {
            GenType::ChecksAll
        };
        generate_with_type(pos, kind, &mut checks, None);
        for mv in checks.iter().map(|ext| ext.mv) {
            if (!in_check || pos.gives_check(mv))
                && pos.is_legal(mv)
                && let Some(distance) = self.play_check::<PLIES>(pos, history, depth, mv)?
            {
                if !self.allowed(pos, history, depth, false) {
                    return Ok(None);
                }
                // 王手生成は近接詰みも含むため、詰みが見つかったときだけ初手の優先順を確認する。
                if !in_check && let Some(preferred) = self.mate_in_one(pos, history, depth)? {
                    return Ok(Some(preferred));
                }
                return Ok(Some((mv, distance)));
            }
        }
        Ok(None)
    }

    fn mate_in_one(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
    ) -> ProbeResult<Mate> {
        let found = pos.mate_1ply();
        if let Some(mv) = pos.to_move(found).filter(|mv| !mv.is_none())
            && pos.pseudo_legal(mv)
            && pos.is_legal(mv)
            && pos.gives_check(mv)
            && self.play_check::<1>(pos, history, depth, mv)?.is_some()
        {
            return Ok(Some((mv, 1)));
        }
        Ok(None)
    }

    fn play_check<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        mv: Move,
    ) -> ProbeResult<u16> {
        let len = history.len();
        pos.do_move_for_mate(mv, true, self.track_hand_repetition);
        history.push(pos);
        let result = self.defend::<PLIES>(pos, history, depth + 1);
        pos.undo_move_for_mate(mv);
        history.truncate(len);
        Ok(result?.map(|distance| distance + 1))
    }

    fn defend<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
    ) -> ProbeResult<u16> {
        self.control.time_ms()?;
        let mut evasions = Evasions {
            moves: ExtMoveBuffer::new(),
            next: 0,
            king_only: true,
        };
        generate_king_evasions(pos, &mut evasions.moves);
        let len = history.len();
        let mut longest = 0;
        while let Some(mv) = evasions.next_legal(pos) {
            if PLIES == 1 || pos.game_ply() >= self.rules.max_game_ply {
                return Ok(None);
            }
            pos.do_move_for_mate(mv, pos.gives_check(mv), self.track_hand_repetition);
            history.push(pos);
            let result = if PLIES == 5 {
                self.attack::<3>(pos, history, depth + 1)
            } else {
                self.attack::<1>(pos, history, depth + 1)
            };
            pos.undo_move_for_mate(mv);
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

struct Evasions {
    moves: ExtMoveBuffer,
    next: usize,
    king_only: bool,
}

impl Evasions {
    fn next_legal(&mut self, pos: &Position) -> Option<Move> {
        loop {
            for ext in &self.moves.as_slice()[self.next..] {
                self.next += 1;
                if pos.is_legal(ext.mv) {
                    return Some(ext.mv);
                }
            }
            if !self.king_only {
                return None;
            }
            self.king_only = false;
            generate_non_king_evasions_all(pos, &mut self.moves);
        }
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
        Self {
            key: pos.key(),
            ply: pos.game_ply(),
            side: pos.side_to_move(),
            hands: [pos.hand(Color::Black), pos.hand(Color::White)],
            board: *pos.board_pieces(),
        }
    }

    fn matches(&self, pos: &Position) -> bool {
        self.key == pos.key()
            && self.ply == pos.game_ply()
            && self.side == pos.side_to_move()
            && self.hands == [pos.hand(Color::Black), pos.hand(Color::White)]
            && self.board == *pos.board_pieces()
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
