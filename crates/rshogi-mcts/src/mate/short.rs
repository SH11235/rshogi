use super::{
    Config, HandRepetitionMode, History, Interrupted, ProbeControl, TerminalRules, mate_rules_allow,
};
use anyhow::{Result, ensure};
use rshogi_core::bitboard::{Bitboard, king_effect};
use rshogi_core::movegen::{
    ExtMoveBuffer, GenType, generate_non_king_evasions_all, generate_with_type,
};
use rshogi_core::position::Position;
use rshogi_core::types::{Move, Piece, PieceType};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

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
        let mut evasions = Evasions::new(pos);
        let mut moves = ExtMoveBuffer::new();
        let len = history.len();
        let mut longest = 0;
        while let Some(mv) = evasions.next_legal(pos, &mut moves) {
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
    king_targets: Bitboard,
    next: Option<usize>,
}

impl Evasions {
    fn new(pos: &Position) -> Self {
        let us = pos.side_to_move();
        Self {
            king_targets: king_effect(pos.king_square(us)) & !pos.pieces_c(us),
            next: None,
        }
    }

    fn next_legal(&mut self, pos: &Position, moves: &mut ExtMoveBuffer) -> Option<Move> {
        let us = pos.side_to_move();
        while !self.king_targets.is_empty() {
            let to = self.king_targets.pop();
            let mv = Move::new_move_with_piece(
                pos.king_square(us),
                to,
                false,
                Piece::make(us, PieceType::King),
            );
            if pos.is_legal(mv) {
                return Some(mv);
            }
        }
        let next = self.next.get_or_insert_with(|| {
            generate_non_king_evasions_all(pos, moves);
            0
        });
        for ext in &moves.as_slice()[*next..] {
            *next += 1;
            if pos.is_legal(ext.mv) {
                return Some(ext.mv);
            }
        }
        None
    }
}

const REFUTATION_SLOTS: usize = 1 << 19;

#[derive(Clone)]
pub(crate) struct RefutationCache(Arc<Vec<AtomicU64>>);

impl RefutationCache {
    pub(super) fn new() -> Result<Self> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(REFUTATION_SLOTS)?;
        // キー0は枠0、キー2は枠1を引く。空の枠0だけ2なら空枠はヒットしない。
        entries.push(AtomicU64::new(2));
        entries.resize_with(REFUTATION_SLOTS, || AtomicU64::new(0));
        Ok(Self(Arc::new(entries)))
    }

    fn slot(&self, key: u64) -> &AtomicU64 {
        &self.0[((key >> 1) as usize) % REFUTATION_SLOTS]
    }

    pub(super) fn probe(
        &self,
        pos: &mut Position,
        history: &mut History,
        config: &Config,
        depth: usize,
        control: ProbeControl<'_>,
    ) -> ProbeResult<Mate> {
        control.time_ms()?;
        // 手数上限で打ち切られた不詰めを、残り手数の異なる局面へ転用しない。
        if config.max_game_ply.saturating_sub(pos.game_ply()) < 5 {
            return Ok(probe(pos, history, config, depth, control)?.0);
        }
        let key = pos.key();
        let entry = self.slot(key);
        if entry.load(Relaxed) == key {
            return Ok(None);
        }
        let (mate, independent) = probe(pos, history, config, depth, control)?;
        // 履歴に依存しない不詰めだけを記録する。キー衝突は詰みの見逃しに限られる。
        if independent {
            entry.store(key, Relaxed);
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

        let cache = RefutationCache::new()?;
        assert_eq!(probe(&mut pos, &mut history, &config, 0, control), Ok((None, false)));
        assert_eq!(cache.probe(&mut pos, &mut history, &config, 0, control), Ok(None));
        assert_ne!(cache.slot(pos.key()).load(Relaxed), pos.key());

        let mut fresh = History::new(&pos);
        assert!(matches!(
            cache.probe(&mut pos, &mut fresh, &config, 0, control),
            Ok(Some((_, 3)))
        ));
        Ok(())
    }

    #[test]
    fn refutation_cache_key_collision_can_only_hide_mate() -> Result<()> {
        let mut config = Config {
            leaf_mate_plies: 5,
            ..Config::default()
        };
        let control = ProbeControl {
            cancel: None,
            interrupt: None,
            stop: &AtomicBool::new(false),
            clock: None,
        };
        let cache = RefutationCache::new()?;
        assert_ne!(cache.slot(0).load(Relaxed), 0);
        assert_ne!(cache.slot(2).load(Relaxed), 2);

        let mut pos = Position::new();
        pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
        let mut history = History::new(&pos);
        assert!(matches!(
            cache.probe(&mut pos, &mut history, &config, 0, control),
            Ok(Some((_, 1)))
        ));
        cache.slot(pos.key()).store(pos.key(), Relaxed);
        assert_eq!(cache.probe(&mut pos, &mut history, &config, 0, control), Ok(None));

        config.max_game_ply = 4;
        assert!(matches!(
            cache.probe(&mut pos, &mut history, &config, 0, control),
            Ok(Some((_, 1)))
        ));
        Ok(())
    }
}
