use super::{
    Config, HandRepetitionMode, History, Interrupted, ProbeControl, TerminalRules, mate_rules_allow,
};
use anyhow::{Result, ensure};
use rshogi_core::bitboard::{Bitboard, between_bb, direct_of, king_effect, pawn_effect};
use rshogi_core::movegen::{
    ExtMoveBuffer, GenType, generate_non_king_evasions_all, generate_with_type,
};
use rshogi_core::position::Position;
use rshogi_core::types::{Move, Piece, PieceType, Square};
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
    control.time_ms()?;
    let probe = ShortMate {
        rules: config.terminal_rules(),
        control,
        rejected_by_rules: Cell::new(false),
        nodes: Cell::new(0),
        track_hand_repetition: !config.history_window_repetition
            && config.hand_repetition != HandRepetitionMode::Disabled,
    };
    let result = match config.leaf_mate_plies {
        1 => probe.attack::<1>(pos, history, depth),
        3 => probe.attack::<3>(pos, history, depth),
        5 => probe.attack::<5>(pos, history, depth),
        _ => unreachable!("validated leaf mate plies"),
    }?;
    control.time_ms()?;
    Ok((result, result.is_none() && !probe.rejected_by_rules.get()))
}

struct ShortMate<'a> {
    rules: TerminalRules,
    control: ProbeControl<'a>,
    rejected_by_rules: Cell<bool>,
    nodes: Cell<u32>,
    track_hand_repetition: bool,
}

#[derive(Default)]
struct CheckRefutations {
    king_escape: Option<Square>,
    captured: Option<Move>,
}

/// 時計と中断の確認の間隔（節点数）。確認は `clock_gettime` を伴い、5 手判定の 1 節点より重い。
const POLL_INTERVAL: u32 = 64;

impl ShortMate<'_> {
    fn poll(&self) -> std::result::Result<(), Interrupted> {
        let nodes = self.nodes.get().wrapping_add(1);
        self.nodes.set(nodes);
        if nodes.is_multiple_of(POLL_INTERVAL) {
            self.control.time_ms()?;
        }
        Ok(())
    }

    fn allowed(&self, pos: &Position, history: &History, depth: usize, mated: bool) -> bool {
        let allowed = mate_rules_allow(pos, history, depth, self.rules, mated, &|| {
            self.control.time_ms().is_err()
        });
        // この枝が別の履歴で詰みになる可能性があるのは、終局判定で棄却したときだけ。
        if !allowed {
            self.rejected_by_rules.set(true);
        }
        allowed
    }

    fn attack<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
    ) -> ProbeResult<Mate> {
        self.poll()?;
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
        let us = pos.side_to_move();
        let king = pos.king_square(us);
        let enemy_king = pos.king_square(!us);
        let blockers = pos.blockers_for_king(us);
        // 別の王手でも、前に逃れた升を合法性から調べ直す。
        let mut refutations = CheckRefutations::default();
        for mv in checks.iter().map(|ext| ext.mv) {
            // 王手駒を取って逃れた王手は、成・不成のもう片方も取った後が同じ盤面になるので調べ直さない。
            if PLIES == 3
                && !mv.is_drop()
                && refutations.captured.is_some_and(|previous| {
                    previous.from() == mv.from() && previous.to() == mv.to()
                })
            {
                continue;
            }
            if in_check && !pos.gives_check(mv) {
                continue;
            }
            // 生成器が自駒への移動と打ち歩詰めを除いている。
            let legal = if mv.is_drop() {
                true
            } else if mv.from() == king {
                pos.legal_king_step(mv.to())
            } else {
                mv.to() != enemy_king && !pos.discovered(mv.from(), mv.to(), king, blockers)
            };
            if legal
                && let Some(distance) =
                    self.play_check::<PLIES>(pos, history, depth, mv, &mut refutations)?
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
        if found.is_none() {
            return Ok(None);
        }
        self.verify_mate_in_one(pos, history, depth, found)
    }

    fn verify_mate_in_one(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        found: Move,
    ) -> ProbeResult<Mate> {
        pos.prepare_mate_check_info::<true>();
        if let Some(mv) = pos.to_move(found).filter(|mv| !mv.is_none())
            && pos.pseudo_legal(mv)
            && pos.is_legal(mv)
            && pos.gives_check(mv)
            && self
                .play_check::<1>(pos, history, depth, mv, &mut CheckRefutations::default())?
                .is_some()
        {
            return Ok(Some((mv, 1)));
        }
        Ok(None)
    }

    fn mate_after_quiet_evasion(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
    ) -> ProbeResult<Mate> {
        self.poll()?;
        #[cfg(test)]
        differential::ONE_PLY_WITH_LAZY_PINS.update(|count| count + 1);
        let found = pos.mate_1ply_with_lazy_pins();
        if found.is_none() {
            return Ok(None);
        }
        // この局面以降の履歴を参照するのは、見つかった詰み候補を検証するときだけ。
        history.push(pos);
        let result = self.verify_mate_in_one(pos, history, depth, found)?;
        Ok(result.filter(|_| self.allowed(pos, history, depth, false)))
    }

    fn play_check<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        mv: Move,
        refutations: &mut CheckRefutations,
    ) -> ProbeResult<u16> {
        let len = history.len();
        pos.do_move_for_short_mate(mv, true, self.track_hand_repetition);
        history.push(pos);
        let result = self.defend::<PLIES>(pos, history, depth + 1, mv, refutations);
        pos.undo_move_for_mate(mv);
        history.truncate(len);
        Ok(result?.map(|distance| distance + 1))
    }

    fn defend<const PLIES: u8>(
        &self,
        pos: &mut Position,
        history: &mut History,
        depth: usize,
        check: Move,
        refutations: &mut CheckRefutations,
    ) -> ProbeResult<u16> {
        self.poll()?;
        let mut evasions = Evasions::new(pos, refutations.king_escape);
        let mut moves = ExtMoveBuffer::new();
        let len = history.len();
        let mut longest = 0;
        while let Some(mv) = evasions.next_legal(pos, &mut moves) {
            if PLIES == 1 || pos.game_ply() >= self.rules.max_game_ply {
                return Ok(None);
            }
            let us = pos.side_to_move();
            let king_move = !mv.is_drop() && mv.from() == pos.king_square(us);
            let gives_check = if !evasions.check_info_ready && king_move && {
                let enemy_king = pos.king_square(!us);
                let direction = direct_of(enemy_king, mv.from());
                direction.is_none() || direction == direct_of(enemy_king, mv.to())
            } {
                #[cfg(test)]
                differential::KING_STEP_EVASIONS.update(|count| count + 1);
                // 合法な玉移動の逆王手は開き王手だけ。
                false
            } else {
                evasions.prepare_check_info(pos);
                pos.gives_check(mv)
            };
            pos.do_move_for_short_mate(mv, gives_check, self.track_hand_repetition);
            let result = if PLIES == 3 && !gives_check {
                self.mate_after_quiet_evasion(pos, history, depth + 1)
            } else if PLIES == 5 {
                history.push(pos);
                pos.prepare_mate_check_info::<true>();
                self.attack::<3>(pos, history, depth + 1)
            } else {
                history.push(pos);
                pos.prepare_mate_check_info::<true>();
                self.attack::<1>(pos, history, depth + 1)
            };
            pos.undo_move_for_mate(mv);
            history.truncate(len);
            let Some((_, distance)) = result? else {
                if king_move {
                    refutations.king_escape = Some(mv.to());
                }
                if PLIES == 3
                    && !check.is_drop()
                    && mv.to() == check.to()
                    && !self.rejected_by_rules.get()
                {
                    refutations.captured = Some(check);
                }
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
    preferred: Option<Square>,
    next: Option<usize>,
    check_info_ready: bool,
}

impl Evasions {
    fn new(pos: &Position, preferred: Option<Square>) -> Self {
        let us = pos.side_to_move();
        Self {
            king_targets: king_effect(pos.king_square(us)) & !pos.pieces_c(us),
            preferred,
            next: None,
            check_info_ready: false,
        }
    }

    fn prepare_check_info(&mut self, pos: &mut Position) {
        if !self.check_info_ready {
            pos.prepare_mate_check_info::<true>();
            self.check_info_ready = true;
        }
    }

    fn next_legal(&mut self, pos: &mut Position, moves: &mut ExtMoveBuffer) -> Option<Move> {
        let us = pos.side_to_move();
        while !self.king_targets.is_empty() {
            let to = if let Some(to) = self.preferred.take()
                && self.king_targets.contains(to)
            {
                self.king_targets ^= Bitboard::from_square(to);
                to
            } else {
                self.king_targets.pop()
            };
            if pos.legal_king_step(to) {
                return Some(Move::new_move_with_piece(
                    pos.king_square(us),
                    to,
                    false,
                    Piece::make(us, PieceType::King),
                ));
            }
        }
        if self.next.is_none() {
            let checkers = pos.checkers();
            if !self.check_info_ready
                && pos.hand(us).has(PieceType::Pawn)
                && !checkers.more_than_one()
                && let Some(checker) = checkers.lsb()
                && !(between_bb(pos.king_square(us), checker)
                    & pawn_effect(!us, pos.king_square(!us)))
                .is_empty()
            {
                // 合駒の歩が逆王手なら、応手生成中の打ち歩詰め判定がピンを読む。
                self.prepare_check_info(pos);
            }
            generate_non_king_evasions_all(pos, moves);
            if !moves.is_empty() {
                self.prepare_check_info(pos);
            }
        }
        let next = self.next.get_or_insert(0);
        for ext in &moves.as_slice()[*next..] {
            *next += 1;
            if ext.mv.is_drop() || pos.is_legal(ext.mv) {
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
    #[cfg(test)]
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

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
        // 手数上限で打ち切られた不詰めを、残り手数の異なる局面へ転用しない。
        if config.max_game_ply.saturating_sub(pos.game_ply()) < 5 {
            return Ok(probe(pos, history, config, depth, control)?.0);
        }
        let key = pos.key();
        let entry = self.slot(key);
        if entry.load(Relaxed) == key {
            control.time_ms()?;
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
mod differential;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_evasions_reject_a_pawn_drop_that_interposes_and_mates() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("9/9/6k2/3ss1n2/2B6/2r1K4/9/3ggg3/9 b p 1")?;
        let check = pos.to_move(Move::from_usi("7e6f").unwrap()).unwrap();
        assert!(pos.pseudo_legal(check) && pos.is_legal(check) && pos.gives_check(check));
        let mut regular = pos.clone();
        regular.do_move(check, true);
        assert!(regular.in_check());
        let forbidden = Move::from_usi("P*5e").unwrap();
        assert!(!regular.is_legal(forbidden));

        pos.do_move_for_short_mate(check, true, false);

        let mut evasions = Evasions::new(&pos, None);
        let mut moves = ExtMoveBuffer::new();
        while let Some(mv) = evasions.next_legal(&mut pos, &mut moves) {
            assert_ne!(mv.to_u16(), forbidden.to_u16());
        }
        assert!(evasions.check_info_ready);
        pos.undo_move_for_mate(check);
        Ok(())
    }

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
    fn refutation_cache_hit_returns_no_mate_and_respects_stop_and_ply_limit() -> Result<()> {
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

        control.stop.store(true, Relaxed);
        assert_eq!(cache.probe(&mut pos, &mut history, &config, 0, control), Err(Interrupted));
        control.stop.store(false, Relaxed);

        config.max_game_ply = 4;
        assert!(matches!(
            cache.probe(&mut pos, &mut history, &config, 0, control),
            Ok(Some((_, 1)))
        ));
        Ok(())
    }
}
