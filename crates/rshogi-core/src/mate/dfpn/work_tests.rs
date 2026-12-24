//! 作品の検証 ([`DfpnSolver::check_work`]) のテスト
//!
//! 正解役は、最短手順モードの正解役に「手順の前の局面に戻ったら不詰、先の局面に着いたら残りの手数で詰み」を
//! 加えた総当たり。

use std::sync::atomic::AtomicBool;

use rand::SeedableRng;
use rand_xoshiro::Xoshiro256PlusPlus;

use super::shortest_tests::{Judge, Rule, ref_clean, ref_defense, ref_is_futile, ref_mate};
use super::state::MateState;
use super::table::TableKey;
use super::tests::{
    checks_by_rules, position, pv_usi, random_kingless_position, random_tsume_position,
};
use super::verify::{check_mate_pv_by_rules, legal_moves_by_rules};
use super::*;
use crate::types::{Color, Hand, PieceType};

/// 正解役で調べる手数の上限 (手順の局面から)。受け方が何種類も駒を持つと、合駒の分岐で総当たりが終わらない
fn ref_plies(pos: &Position) -> u32 {
    let hand = pos.hand(!pos.side_to_move());
    let kinds = PieceType::HAND_PIECES.iter().filter(|&&pt| hand.count(pt) > 0).count();
    if kinds <= 1 { 5 } else { 3 }
}

/// 手順の `branch` 手目で手順を外れた先の数え方
#[derive(Clone, Copy)]
struct OffLine<'a> {
    /// 手順上の局面
    keys: &'a [TableKey],
    branch: usize,
    attacker: Color,
}

impl Judge for OffLine<'_> {
    fn recapturable_futile(self) -> bool {
        false
    }

    fn settled(self, pos: &Position, plies: u32) -> Option<bool> {
        let here = pos.table_key(self.attacker);
        let k = self.keys.iter().position(|p| p.board == here.board && p.hand == here.hand)?;
        Some(k > self.branch && (self.keys.len() - 1 - k) as u32 <= plies)
    }
}

/// 詰み手数 `d` の局面から、攻め方がどの最短の王手を選んでも、受け方の応手しだいで持駒が余らないか
fn ref_always_clean(pos: &mut Position, d: u32, or_node: bool, attacker: Color) -> bool {
    if or_node {
        return checks_by_rules(pos).into_iter().all(|mv| {
            pos.do_move_with_missing_kings(mv);
            let ok = !ref_defense(Rule::Standard, pos, d - 1)
                || ref_always_clean(pos, d - 1, false, attacker);
            pos.undo_move(mv);
            ok
        });
    }
    if d == 0 {
        return pos.hand(attacker) == Hand::EMPTY;
    }
    legal_moves_by_rules(pos)
        .into_iter()
        .any(|reply| ref_same_len_reply(pos, reply, d, attacker))
}

/// 詰み手数 `d` の受け方の局面で、応手 `reply` が無駄合いでなく最長か
fn ref_longest(pos: &mut Position, reply: Move, d: u32) -> bool {
    if ref_is_futile(Rule::Standard, pos, reply, d) {
        return false;
    }
    pos.do_move_with_missing_kings(reply);
    let longest = d < 4 || !ref_mate(Rule::Standard, pos, d - 3);
    pos.undo_move(reply);
    longest
}

/// 詰み手数 `d` の受け方の局面で、応手 `reply` の後も最長で、攻め方がどう詰ましても持駒が余らないか
fn ref_same_len_reply(pos: &mut Position, reply: Move, d: u32, attacker: Color) -> bool {
    if !ref_longest(pos, reply, d) {
        return false;
    }
    pos.do_move_with_missing_kings(reply);
    let ok = ref_always_clean(pos, d - 1, true, attacker);
    pos.undo_move(reply);
    ok
}

fn solver_for(mode: MateMode, threads: usize) -> DfpnSolver {
    let mut solver = DfpnSolver::with_mode(16, mode);
    solver.set_shortest(Some(ShortestMode::Tsume));
    solver.set_threads(threads);
    if threads > 1 {
        solver.parallel_from_the_start();
    }
    solver
}

/// 局面を解いた手順と、それを検証した結果。詰まなければ `None`
fn solve_and_check(sfen: &str, mode: MateMode, threads: usize) -> Option<(Vec<Move>, WorkCheck)> {
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: 2_000_000,
        time_ms: 0,
    };
    let mut pos = position(sfen);
    let mut solver = solver_for(mode, threads);
    let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
        return None;
    };
    let check = solver
        .check_work(&mut pos, &pv, &MateLimits::default(), 20_000, &stop)
        .expect("解いた手順は詰み手順");
    assert_eq!(pos.to_sfen(), position(sfen).to_sfen(), "局面を元に戻さない");
    assert!(check.complete, "{sfen}");
    assert_eq!(check.pv.len(), pv.len(), "{sfen}: {}", pv_usi(&check.pv));
    // 作意とみなした手順から始めても、同じ結果になる
    let again = solver
        .check_work(&mut pos, &check.pv, &MateLimits::default(), 20_000, &stop)
        .expect("作意とみなした手順は詰み手順");
    if check.unchecked.is_empty() && again.unchecked.is_empty() {
        assert_eq!(summary(&again), summary(&check), "{sfen} {}", pv_usi(&pv));
        assert!(check.settled && again.settled, "{sfen}");
    }
    Some((pv, check))
}

/// 手順 `line` の最初の駒が、次の応手の駒を続けて取った回数
fn ref_leading_captures(line: &[Move]) -> usize {
    (1..line.len() / 2 + 1)
        .take_while(|&n| {
            let (before, reply, capture) = (line[2 * n - 2], line[2 * n - 1], line[2 * n]);
            !capture.is_drop() && capture.from() == before.to() && capture.to() == reply.to()
        })
        .count()
}

/// 検証の結果を正解役と比べる。戻り値は (別の詰まし方, 変同) の数
fn assert_matches_reference(sfen: &str, check: &WorkCheck) -> (usize, usize) {
    let pv = &check.pv[..];
    let mut pos = position(sfen);
    pos.clear_checkers_without_king();
    let attacker = pos.side_to_move();
    let max_plies = ref_plies(&pos);
    let mut keys = vec![pos.table_key(attacker)];
    let mut walk = pos.clone();
    for &mv in pv {
        walk.do_move_with_missing_kings(mv);
        keys.push(walk.table_key(attacker));
    }
    assert_eq!(check.leftover, walk.hand(attacker) != Hand::EMPTY, "{sfen}");
    let label =
        |i: usize, mv: Move| format!("{sfen} {}: {} 手目 {}", pv_usi(pv), i + 1, mv.to_usi());

    let (mut others, mut same_len) = (0, 0);
    for (i, &main) in pv.iter().enumerate() {
        let d = (pv.len() - i) as u32;
        let is_unchecked = |mv: Move| check.unchecked.contains(&(i, mv));
        if i % 2 == 0 {
            let judge = OffLine {
                keys: &keys,
                branch: i,
                attacker,
            };
            let checks = checks_by_rules(&mut pos);
            for a in check.alternatives.iter().filter(|a| a.ply == i) {
                assert!(checks.iter().any(|m| m.raw() == a.mv.raw()) && a.mv != main);
                assert_eq!(a.line[0], a.mv);
                assert!(check_mate_pv_by_rules(&pos, &a.line, true), "{}", label(i, a.mv));
            }
            for mv in checks.into_iter().filter(|m| m.raw() != main.raw()) {
                pos.do_move_with_missing_kings(mv);
                let expected = (0..max_plies)
                    .step_by(2)
                    .find(|&n| ref_defense(judge, &mut pos, n))
                    .map(|n| n as usize + 1);
                pos.undo_move(mv);
                let found =
                    check.alternatives.iter().find(|a| a.ply == i && a.mv.raw() == mv.raw());
                match (found, expected) {
                    (Some(a), Some(len)) if a.shortest => {
                        assert_eq!(a.line.len(), len, "{} {}", label(i, mv), pv_usi(&a.line))
                    }
                    (Some(a), Some(len)) => assert!(a.line.len() >= len, "{}", label(i, mv)),
                    (Some(a), None) => {
                        assert!(
                            !a.shortest || a.line.len() as u32 > max_plies,
                            "{} {}",
                            label(i, mv),
                            pv_usi(&a.line)
                        )
                    }
                    (None, Some(len)) => {
                        assert!(is_unchecked(mv), "{}: {len} 手で詰む別の手順", label(i, mv))
                    }
                    (None, None) => {}
                }
                if let Some(a) = found.filter(|a| a.shortest) {
                    assert_eq!(a.kind == AlternativeKind::FinalMove, d == 1);
                    assert!(
                        a.kind != AlternativeKind::Placement
                            || a.line.len() <= d as usize + 2 * ref_leading_captures(&a.line),
                        "{} {}",
                        label(i, mv),
                        pv_usi(&a.line)
                    );
                }
                others += usize::from(found.is_some());
            }
        } else if !check.leftover && !is_unchecked(main) {
            let main_clean = ref_same_len_reply(&mut pos, main, d, attacker);
            for reply in legal_moves_by_rules(&mut pos) {
                if reply.raw() == main.raw() || is_unchecked(reply) {
                    continue;
                }
                let expected = if main_clean {
                    ref_same_len_reply(&mut pos, reply, d, attacker)
                } else {
                    // 余らせられない応手があれば、手順はそちらを選んでいる
                    assert!(
                        !ref_same_len_reply(&mut pos, reply, d, attacker),
                        "{}",
                        label(i, reply)
                    );
                    ref_longest(&mut pos, reply, d) && {
                        pos.do_move_with_missing_kings(reply);
                        let ok = ref_clean(Rule::Standard, &mut pos, d - 1, true, attacker);
                        pos.undo_move(reply);
                        ok
                    }
                };
                let found = check
                    .same_len_replies
                    .iter()
                    .any(|r| r.ply == i && r.reply.raw() == reply.raw());
                assert_eq!(found, expected, "変同 {}", label(i, reply));
                same_len += usize::from(found);
            }
        }
        pos.do_move_with_missing_kings(main);
    }
    (others, same_len)
}

fn assert_random_positions_match_reference(seed: u64, count: usize, threads: usize) {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    let (mut tested, mut mates, mut others, mut same_len) = (0, 0, 0, 0);
    while tested < count {
        let pos = if tested % 2 == 0 {
            random_tsume_position(&mut rng)
        } else {
            random_kingless_position(&mut rng)
        };
        let Some(pos) = pos else { continue };
        tested += 1;
        let sfen = pos.to_sfen();
        for mode in MateMode::ALL {
            let Some((_, check)) = solve_and_check(&sfen, mode, threads) else {
                continue;
            };
            if check.pv.len() as u32 > ref_plies(&pos) {
                continue;
            }
            let (o, s) = assert_matches_reference(&sfen, &check);
            mates += 1;
            others += o;
            same_len += s;
        }
    }
    assert!(
        mates * 6 >= count && others >= count && same_len * 20 >= count,
        "調べた局面が少ない: 詰み {mates}、別の詰まし方 {others}、変同 {same_len}"
    );
}

#[test]
fn work_check_matches_reference_on_random_positions() {
    assert_random_positions_match_reference(0x5807_0031, 120, 1);
}

#[test]
fn work_check_with_threads_matches_reference() {
    assert_random_positions_match_reference(0x5807_0032, 60, 2);
}

/// 検証の結果を「手順 / 別の詰まし方 / 変同」の文字列にする (別の詰まし方は `添字:手:種類`、変同は `添字:応手`)
fn summary(check: &WorkCheck) -> String {
    let alternatives: Vec<String> = check
        .alternatives
        .iter()
        .map(|a| format!("{}:{}:{:?}", a.ply, a.mv.to_usi(), a.kind))
        .collect();
    let replies: Vec<String> = check
        .same_len_replies
        .iter()
        .map(|r| format!("{}:{}", r.ply, r.reply.to_usi()))
        .collect();
    format!("{} / {} / {}", pv_usi(&check.pv), alternatives.join(" "), replies.join(" "))
}

#[test]
fn alternatives_are_classified() {
    let cases = [
        (
            "9/9/k8/2+B6/9/+L1+n6/9/9/4K4 b G 1",
            "G*8c 9c9d 7d8d / 0:G*9b:Cook 2:8c8d:FinalMove 2:9f8e:FinalMove / ",
        ),
        (
            "8G/9/Kp+b6/9/9/9/9/9/9 w Lsn 1",
            "N*8a 9c9b S*9a 9b8a 7c8b / 0:S*8b:Transposition / ",
        ),
        (
            "8k/9/9/6G1B/9/9/9/9/9 b 2Gsp 1",
            "G*1b 1a1b 1d2c+ 1b1a G*1b / 0:G*2b:Transposition 2:3d2c:Cook 4:G*2b:FinalMove / 3:1b2a",
        ),
        (
            "9/6+S1k/9/6p2/8+L/9/9/9/6K2 b 2G 1",
            "G*2b 1b1c G*1b / 0:G*1a:Detour 2:G*1d:FinalMove 2:G*2c:FinalMove 2:G*2d:FinalMove / ",
        ),
        // 遠くから打つと、合駒を取って手順の局面に合流する
        (
            "8+B/9/6L1k/9/7L1/9/9/9/9 b Lsp 1",
            "L*1e S*1d 1a2b / 0:L*1f:Placement 0:L*1g:Placement 0:L*1h:Placement 0:L*1i:Placement \
             2:1a1b:FinalMove / 1:P*1d",
        ),
        // 取った合駒の升が手順の升と違い、手順の局面には着かない
        (
            "8k/7p1/3N2N2/9/9/9/9/9/9 b GLsn 1",
            "L*1c N*1b G*2a / 0:L*1d:Placement 0:L*1e:Placement 0:L*1f:Placement 0:L*1g:Placement \
             0:L*1h:Placement 0:L*1i:Placement / 1:S*1b",
        ),
        // 手順の応手には手順のとおりに詰むが、ほかの応手で延びる
        (
            "9/7kB/9/9/5N3/9/9/9/9 b 2G 1",
            "G*2c 2b1a G*2a / 0:G*3c:Cook 2:1b2a+:FinalMove 2:G*2b:FinalMove / 1:2b3a",
        ),
        // 手順でも合駒を取って進み、遠くから打つと取る合駒が増える
        (
            "7lk/4L2l1/9/9/7N1/9/9/9/9 b SL2g 1",
            "L*1c G*1b 1c1b+ 1a1b G*1c 1b1a S*1b / 0:L*1d:Placement 0:L*1e:Placement \
             0:L*1f:Placement 0:L*1g:Placement 0:L*1h:Placement 0:L*1i:Placement 2:1c1b:Promotion / ",
        ),
        (
            "7pk/7l1/9/9/9/5B3/9/9/9 b GL2s 1",
            "L*1c S*1b 1c1b+ 1a1b G*1c 1b1a S*1b / 0:L*1d:Placement 0:L*1e:Placement \
             0:L*1f:Placement 0:L*1g:Placement 0:L*1h:Placement 0:L*1i:Placement 2:1c1b:Promotion / ",
        ),
        (
            "8k/8s/9/7B+N/9/9/9/9/9 b G 1",
            "2d3c+ 1a2a G*2b / 0:2d3c:Promotion 2:3c4c:FinalMove 2:G*3b:FinalMove / ",
        ),
        (
            "9/8K/7r1/9/9/9/9/9/9 w L2g 1",
            "G*1c 1b1a G*1b / 0:G*2b:Placement 2:1c1b:FinalMove 2:G*2a:FinalMove / ",
        ),
    ];
    for (sfen, expected) in cases {
        for mode in MateMode::ALL {
            let (_, check) = solve_and_check(sfen, mode, 1).expect("詰む局面");
            assert!(check.unchecked.is_empty(), "{sfen} {mode:?}: {:?}", check.unchecked);
            assert_eq!(summary(&check), expected, "{sfen} {mode:?}");
        }
    }
}

#[test]
fn same_length_replies_are_chosen_to_avoid_cooks() {
    let sfen = "3k5/9/9/3B1G3/9/9/9/9/1K7 b 2G 1";
    for mode in MateMode::ALL {
        let (pv, check) = solve_and_check(sfen, mode, 1).expect("詰む局面");
        assert_ne!(pv, check.pv, "{mode:?}");
        assert_eq!(
            summary(&check),
            "G*5b 6a7b G*7c 7b7a 7c8b / 4:5b6b:FinalMove / 1:6a5b 3:7b8a",
            "{mode:?}"
        );
    }
}

/// 攻め方が駒を余らせられる応手は、余らせられない応手があれば作意に選ばず、変同にも数えない
#[test]
fn replies_that_let_the_attacker_keep_a_piece_are_avoided() {
    let cases = [
        (
            "8r/3k1s3/9/9/1B7/9/9/9/9 b 2G 1",
            "G*6c 6b6a G*6b / 2:8e9d:FinalMove 2:G*7b:FinalMove / 1:6b7a",
        ),
        (
            "5k3/6L2/3P+s1R2/9/9/9/9/9/9 b Gp 1",
            "3b3a+ 4a5b G*6b 5b4b 3c3b+ / 4:3a3b:FinalMove / ",
        ),
        (
            "+L1k1B4/9/9/9/9/9/9/9/6K2 b GS 1",
            "S*6b 7a8b 6b7c 8b8c G*8d / 0:S*7b:Cook 4:7c8d+:FinalMove / 3:8b9a 3:8b9c",
        ),
    ];
    for (sfen, expected) in cases {
        for mode in MateMode::ALL {
            let (pv, check) = solve_and_check(sfen, mode, 1).expect("詰む局面");
            assert_ne!(pv, check.pv, "{sfen} {mode:?}");
            assert_eq!(summary(&check), expected, "{sfen} {mode:?}");
            assert_matches_reference(sfen, &check);
        }
    }
}

/// 初手の打ち場所違いは、2 手目の応手しだいで余詰にも非限定にもなる
#[test]
fn replies_after_a_cook_can_turn_it_into_a_dual() {
    let sfen = "7pk/9/9/7B1/9/9/9/9/9 b RGsn 1";
    for mode in MateMode::ALL {
        let (pv, check) = solve_and_check(sfen, mode, 1).expect("詰む局面");
        assert_ne!(pv, check.pv, "{mode:?}");
        assert_eq!(
            summary(&check),
            "R*1c N*1b 1c1b+ 1a1b G*1c 1b1a N*2c / 0:R*1d:Placement 0:R*1e:Placement \
             0:R*1f:Placement 0:R*1g:Placement 0:R*1h:Placement 0:R*1i:Placement 2:1c1b:Promotion \
             6:2d3c+:FinalMove 6:2d3c:FinalMove / 1:1a2b 1:S*1b",
            "{mode:?}"
        );
    }
}

#[test]
fn check_work_reports_what_it_could_not_check() {
    let sfen = "9/9/k8/2+B6/9/+L1+n6/9/9/4K4 b G 1";
    let stop = AtomicBool::new(false);
    for mode in MateMode::ALL {
        let (pv, full) = solve_and_check(sfen, mode, 1).expect("詰む局面");
        let mut pos = position(sfen);
        let mut check = |pv: &[Move], nodes: u64, per_move: u64| {
            let limits = MateLimits { nodes, time_ms: 0 };
            // 解いていない探索器でも、手順だけから調べられる
            solver_for(mode, 1).check_work(&mut pos, pv, &limits, per_move, &stop)
        };
        assert!(check(&pv[..1], 0, 0).is_none(), "詰んでいない手順");
        assert_eq!(check(&pv, 0, 0).map(|c| summary(&c)), Some(summary(&full)));

        let limited = check(&pv, 100, 0).unwrap();
        assert!(!limited.complete && !limited.settled && limited.nodes == 101, "{limited:?}");

        let shallow = check(&pv, 0, 1).unwrap();
        assert!(shallow.complete);
        let cook = full.alternatives.iter().find(|a| a.kind.is_cook()).unwrap();
        assert!(shallow.unchecked.contains(&(cook.ply, cook.mv)), "{shallow:?}");
    }
}
