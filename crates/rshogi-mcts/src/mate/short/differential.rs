use super::*;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::types::EnteringKingRule;
use std::collections::HashSet;

const ROOTS: &str = include_str!("endgame.sfen");

thread_local! {
    pub(super) static UNALIGNED_KING_EVASIONS: Cell<usize> = const { Cell::new(0) };
    pub(super) static ONE_PLY_WITH_LAZY_PINS: Cell<usize> = const { Cell::new(0) };
}

// ビット n は、受け方が最長を選ぶときに攻め方が選択できる n 手詰めを表す。
fn brute_force_attacks(pos: &mut Position, plies: u8, restrict_one_ply: bool) -> u8 {
    let only_move = (restrict_one_ply && plies == 1 && !pos.in_check()).then(|| pos.mate_1ply());
    let mut legal = MoveList::new();
    generate_legal_all(pos, &mut legal);
    let mut distances = 0;
    for &mv in legal.iter() {
        if only_move.is_some_and(|only| only != mv) || !pos.gives_check(mv) {
            continue;
        }
        pos.do_move(mv, true);
        distances |= brute_force_after_check(pos, plies, restrict_one_ply);
        pos.undo_move(mv);
    }
    distances
}

fn brute_force_after_check(pos: &mut Position, plies: u8, restrict_one_ply: bool) -> u8 {
    let mut evasions = MoveList::new();
    generate_legal_all(pos, &mut evasions);
    if evasions.is_empty() {
        return 1 << 1;
    }
    if plies == 1 {
        return 0;
    }
    let mut distances = 0;
    let mut longest_minimum = 0;
    for &reply in evasions.iter() {
        pos.do_move(reply, pos.gives_check(reply));
        let after_reply = brute_force_attacks(pos, plies - 2, restrict_one_ply) << 2;
        pos.undo_move(reply);
        if after_reply == 0 {
            return 0;
        }
        distances |= after_reply;
        longest_minimum = longest_minimum.max(after_reply.trailing_zeros());
    }
    // どの応手にも n 手以内で詰められ、少なくとも一つの応手で n 手を選べる。
    distances & (u8::MAX << longest_minimum)
}

fn compare_derived_positions(paths: u64) -> Result<()> {
    UNALIGNED_KING_EVASIONS.set(0);
    ONE_PLY_WITH_LAZY_PINS.set(0);
    let stop = AtomicBool::new(false);
    let control = ProbeControl {
        cancel: None,
        interrupt: None,
        stop: &stop,
        clock: None,
    };
    let mut config = Config {
        hand_repetition: HandRepetitionMode::Disabled,
        entering_king_rule: EnteringKingRule::None,
        ..Config::default()
    };

    let mut seen = HashSet::new();
    let mut compared = 0;
    let mut mates = [0; 3];
    let mut one_ply_differences = [0; 3];
    let mut longer_choices = [0; 3];
    let mut compare = |pos: &mut Position| {
        let sfen = pos.to_sfen();
        if !seen.insert(sfen.clone()) {
            return;
        }
        compared += 1;
        let mut history = History::new(pos);
        for (index, plies) in [1, 3, 5].into_iter().enumerate() {
            config.leaf_mate_plies = plies;
            let actual = probe(pos, &mut history, &config, 0, control).unwrap().0;
            let expected = brute_force_attacks(pos, plies, false);
            if let Some((mv, distance)) = actual {
                let mut legal = MoveList::new();
                generate_legal_all(pos, &mut legal);
                assert!(
                    legal.iter().any(|&legal_move| legal_move == mv) && pos.gives_check(mv),
                    "{plies} ply: {sfen}, {mv:?}"
                );
                pos.do_move(mv, true);
                let possible = brute_force_after_check(pos, plies, false);
                pos.undo_move(mv);
                assert!(
                    (1..=u16::from(plies)).contains(&distance) && possible & (1 << distance) != 0,
                    "{plies} ply: {sfen}, {mv:?} in {distance}, possible distances {possible:#08b}"
                );
                mates[index] += 1;
                longer_choices[index] +=
                    usize::from(u32::from(distance) > expected.trailing_zeros());
            } else if expected != 0 {
                // 1手枠の非王手局面では近接詰みの候補だけを試す仕様を、通常着手の局面で確認する。
                assert_eq!(
                    brute_force_attacks(pos, plies, true),
                    0,
                    "{plies} ply: {sfen}, missed mate {expected:#08b}"
                );
                one_ply_differences[index] += 1;
            }
            assert_eq!(pos.to_sfen(), sfen);
            assert_eq!(history.len(), 1);
            assert!(history.matches(pos));
        }
    };

    for sfen in [
        "7Pk/6R2/9/9/9/9/9/9/4K4 b G 1",
        "8k/6G2/9/9/6R2/9/9/9/4K4 b - 1",
    ] {
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
        compare(&mut pos);
    }
    for sfen in ROOTS.lines() {
        let mut root = Position::new();
        root.set_sfen(sfen)?;
        compare(&mut root);
        for path in 0..paths {
            let mut pos = root.clone();
            let mut seed = root.key().wrapping_add(path + 1);
            for ply in 1..=6 {
                let mut legal = MoveList::new();
                generate_legal_all(&pos, &mut legal);
                if legal.is_empty() {
                    break;
                }
                let mut tactical = MoveList::new();
                if path % 2 == 0 {
                    for &mv in legal.iter() {
                        if pos.piece_on(mv.to()).is_some() || pos.gives_check(mv) {
                            tactical.push(mv);
                        }
                    }
                }
                let choices = if tactical.is_empty() {
                    &legal
                } else {
                    &tactical
                };
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let mv = choices[(seed >> 32) as usize % choices.len()];
                pos.do_move(mv, pos.gives_check(mv));
                if ply >= 2 {
                    compare(&mut pos);
                }
            }
        }
    }
    assert!(UNALIGNED_KING_EVASIONS.get() > 0);
    assert!(ONE_PLY_WITH_LAZY_PINS.get() > 0);
    assert!(mates.into_iter().all(|count| count > 0));
    assert!(one_ply_differences[0] > 0);
    eprintln!(
        "compared {compared} positions, mates {mates:?}, restricted one-ply misses {one_ply_differences:?}, longer choices {longer_choices:?}; king evasions {}, one-ply calls with lazy pins {}",
        UNALIGNED_KING_EVASIONS.get(),
        ONE_PLY_WITH_LAZY_PINS.get()
    );
    Ok(())
}

#[test]
fn short_probe_matches_full_legal_move_search() -> Result<()> {
    compare_derived_positions(8)
}

#[test]
#[ignore = "各根から64経路の派生局面を照合する"]
fn short_probe_matches_full_legal_move_search_large() -> Result<()> {
    compare_derived_positions(64)
}
