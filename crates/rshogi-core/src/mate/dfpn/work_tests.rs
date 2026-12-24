//! 作品の検証 ([`DfpnSolver::check_work`]) のテスト
//!
//! 正解役は、最短手順モードの正解役に「手順の前の局面に戻ったら不詰、先の局面に着いたら残りの手数で詰み」を
//! 加えた総当たり。

use std::sync::atomic::AtomicBool;

use rand::SeedableRng;
use rand_xoshiro::Xoshiro256PlusPlus;

use super::shortest_tests::{
    Judge, Rule, ref_clean, ref_defense, ref_is_futile, ref_mate, with_piece_returned,
};
use super::state::MateState;
use super::table::TableKey;
use super::tests::{
    checks_by_rules, position, pv_usi, random_kingless_position, random_tsume_position,
};
use super::verify::{check_mate_pv_by_rules, legal_moves_by_rules};
use super::*;
use crate::bitboard::between_bb;
use crate::types::{Color, Hand, PieceType, Square};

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
    // 指し手を生成する順が変わっても、種類は変わらない
    let mirrored_pv: Vec<Move> = check.pv.iter().map(|&mv| mirrored(mv)).collect();
    let mirror = solver
        .check_work(
            &mut position(&mirrored_sfen(sfen)),
            &mirrored_pv,
            &MateLimits::default(),
            20_000,
            &stop,
        )
        .expect("左右を反転した手順も詰み手順");
    if check.unchecked.is_empty() && mirror.unchecked.is_empty() {
        let unmirrored = findings(&mirror, mirrored);
        assert_eq!(findings(&check, |mv| mv), unmirrored, "{sfen} {}", pv_usi(&check.pv));
    }
    Some((pv, check))
}

/// 盤の左右を反転した SFEN
fn mirrored_sfen(sfen: &str) -> String {
    let (board, rest) = sfen.split_once(' ').unwrap();
    let rows: Vec<String> = board
        .split('/')
        .map(|row| {
            let mut squares = Vec::new();
            let mut promoted = "";
            for c in row.chars() {
                if c == '+' {
                    promoted = "+";
                } else {
                    squares.push(format!("{promoted}{c}"));
                    promoted = "";
                }
            }
            squares.into_iter().rev().collect()
        })
        .collect();
    format!("{} {rest}", rows.join("/"))
}

/// 左右を反転した手
fn mirrored(mv: Move) -> Move {
    let mirror = |sq: Square| sq.mirror();
    if mv.is_drop() {
        Move::new_drop(mv.drop_piece_type(), mirror(mv.to()))
    } else {
        Move::new_move(mirror(mv.from()), mirror(mv.to()), mv.is_promote())
    }
}

/// 別の詰まし方と変同を、手を `map` で写して並べ直したもの。最短の手順が何通りかあると余詰・迂回・手順前後は
/// 入れ替わりうるので、区別しない
fn findings(check: &WorkCheck, map: impl Fn(Move) -> Move) -> Vec<(usize, String, String)> {
    let alternatives = check.alternatives.iter().map(|a| {
        let kind = if a.kind.is_cook() {
            "Cook".to_string()
        } else {
            format!("{:?}", a.kind)
        };
        (a.ply, map(a.mv).to_usi(), kind)
    });
    let replies = check
        .same_len_replies
        .iter()
        .map(|r| (r.ply, map(r.reply).to_usi(), "変同".to_string()));
    let mut all: Vec<_> = alternatives.chain(replies).collect();
    all.sort();
    all
}

/// 手順と行き先か成・不成だけが違う王手の後、受け方がどう応じても手順と同じ詰まし方になるか。`pos` は、局面 `root`
/// (手順の残りは `rest`) からその王手を指した局面で、詰み手数は `plies`。`checker` は王手した駒の升、`returned` は
/// 取った駒のうち合駒に打った駒を受け方に返した局面
fn ref_like_main_line(
    judge: OffLine,
    root: &Position,
    rest: &[Move],
    pos: &mut Position,
    returned: &Position,
    checker: Square,
    plies: u32,
) -> bool {
    if plies as usize + 1 == rest.len() {
        return ref_follows_main_line(root, rest, returned, checker);
    }
    let defender = pos.side_to_move();
    let between = between_bb(pos.king_square(defender), checker);
    legal_moves_by_rules(pos).into_iter().all(|reply| {
        if ref_is_futile(judge, pos, reply, plies) {
            return true;
        }
        pos.do_move_with_missing_kings(reply);
        let ok = ref_mate(judge, pos, plies - 3)
            || between.contains(reply.to())
                && checks_by_rules(pos).into_iter().any(|capture| {
                    if capture.is_drop() || capture.from() != checker || capture.to() != reply.to()
                    {
                        return false;
                    }
                    let taken = pos.piece_on(reply.to()).piece_type().unpromote();
                    let mut returned = returned.clone();
                    returned.do_move_with_missing_kings(reply);
                    returned.do_move_with_missing_kings(capture);
                    let returned = if reply.is_drop() {
                        with_piece_returned(&returned, taken, defender)
                    } else {
                        returned
                    };
                    pos.do_move_with_missing_kings(capture);
                    let to = reply.to();
                    let ok = ref_defense(judge, pos, plies - 2)
                        && ref_like_main_line(judge, root, rest, pos, &returned, to, plies - 2);
                    pos.undo_move(capture);
                    ok
                });
        pos.undo_move(reply);
        ok
    })
}

/// 手順の局面と、手順の最初の手で動かした駒が升 `other` にある局面 `after` に、同じ手を指して同じ手で詰むか
fn ref_follows_main_line(root: &Position, rest: &[Move], after: &Position, other: Square) -> bool {
    let home = rest[0].to();
    let legal = |pos: &Position, mv: Move| {
        legal_moves_by_rules(&mut pos.clone()).into_iter().find(|m| m.raw() == mv.raw())
    };
    let (mut main, mut alt) = (root.clone(), after.clone());
    main.do_move_with_missing_kings(rest[0]);
    // 手順の最初に動かした駒が、まだ `home` (置き換えた側では `other`) にあるか
    let mut at_home = true;
    let in_alt = |mv: Move, at_home: bool, main: &Position, alt: &Position| {
        if !at_home || mv.is_drop() || mv.from() != home {
            return mv;
        }
        let is_promoted = |pos: &Position, sq| pos.piece_on(sq).piece_type().is_promoted();
        let promoting = Move::new_move(other, mv.to(), true);
        let catches_up = is_promoted(main, home) && legal(alt, promoting).is_some();
        if !is_promoted(alt, other) && (mv.is_promote() || catches_up) {
            promoting
        } else {
            Move::new_move(other, mv.to(), false)
        }
    };
    for &mv in &rest[1..rest.len() - 1] {
        let attacks = main.side_to_move() == root.side_to_move();
        let Some(same) = legal(
            &alt,
            if attacks {
                in_alt(mv, at_home, &main, &alt)
            } else {
                mv
            },
        ) else {
            return false;
        };
        let taken = [home, other].contains(&mv.to());
        if at_home && taken && home != other {
            return false;
        }
        at_home &= !(taken || attacks && !mv.is_drop() && mv.from() == home);
        main.do_move_with_missing_kings(mv);
        alt.do_move_with_missing_kings(same);
        if attacks && !alt.in_check() {
            return false;
        }
    }
    let mates = |pos: &Position, last: Move| {
        legal(pos, last).is_some_and(|last| {
            let mut pos = pos.clone();
            pos.do_move_with_missing_kings(last);
            pos.in_check() && ref_defense(Rule::Standard, &mut pos, 0)
        })
    };
    checks_by_rules(&mut main)
        .into_iter()
        .any(|last| mates(&main, last) && mates(&alt, in_alt(last, at_home, &main, &alt)))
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
                if let Some(a) = found.filter(|a| a.shortest && a.line.len() as u32 <= max_plies) {
                    let same_square = mv.to() == main.to();
                    let narrower = same_square
                        && main.is_promote()
                        && matches!(
                            pos.piece_on(mv.from()).piece_type(),
                            PieceType::Pawn | PieceType::Bishop | PieceType::Rook
                        );
                    let like_main = |pos: &mut Position| {
                        let len = a.line.len() as u32 - 1;
                        if !super::work::varies_one_choice(main, mv) || same_square && len + 1 != d
                        {
                            return false;
                        }
                        let root = pos.clone();
                        pos.do_move_with_missing_kings(mv);
                        let ok = ref_like_main_line(
                            judge,
                            &root,
                            &pv[i..],
                            pos,
                            &pos.clone(),
                            mv.to(),
                            len,
                        );
                        pos.undo_move(mv);
                        ok
                    };
                    let expected = if d == 1 {
                        Some(AlternativeKind::FinalMove)
                    } else if narrower || like_main(&mut pos) {
                        Some(if same_square {
                            AlternativeKind::Promotion
                        } else {
                            AlternativeKind::Placement
                        })
                    } else {
                        None
                    };
                    assert_eq!(
                        Some(a.kind).filter(|k| !k.is_cook()),
                        expected,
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
            "G*8c 9c9d 7d8d / 0:G*9b:Placement 2:8c8d:FinalMove 2:9f8e:FinalMove / ",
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
        // 合駒を取ると手順に戻る応手のほかに、同じ長さで戻らない応手がある
        (
            "8k/9/9/3N5/9/2+B6/9/9/9 b BGg 1",
            "B*3c 1a1b 7f2a 1b1c G*2d / 2:7f6g:Cook 4:2a2b:FinalMove 4:2a3a:FinalMove / 3:1b2a 3:1b2c",
        ),
        // 手順の最後の手では詰まないが、手順でも詰む別の手で詰む
        (
            "5S3/7k1/8P/8S/9/9/9/9/9 b 2Gp 1",
            "G*3b 2b1a G*1b / 0:G*2c:Placement 2:1c1b+:FinalMove 2:1c1b:FinalMove 2:3b2b:FinalMove \
             2:G*2a:FinalMove 2:G*2b:FinalMove / ",
        ),
        (
            "3S5/1k7/P8/S8/9/9/9/9/9 b 2Gp 1",
            "G*7b 8b9a G*8a / 0:G*8c:Placement 2:7b8b:FinalMove 2:9c9b+:FinalMove 2:9c9b:FinalMove \
             2:G*8b:FinalMove 2:G*9b:FinalMove / ",
        ),
        (
            "9/8K/7r1/9/9/9/9/9/9 w L2g 1",
            "G*1c 1b1a G*1b / 0:G*2b:Placement 2:1c1b:FinalMove 2:G*2a:FinalMove / ",
        ),
        // 遠くから打つと合駒が何通りも利き、どれを取っても手順の応手と最後の手に戻る
        (
            "8+B/9/6L1k/9/7L1/9/9/9/9 b L2s 1",
            "L*1e S*1d 1a2b / 0:L*1f:Placement 0:L*1g:Placement 0:L*1h:Placement 0:L*1i:Placement \
             2:1a1b:FinalMove / ",
        ),
        // 動かした合駒を取る。取った駒は手順の受け方の持駒に無い
        (
            "7k1/9/4n1+P2/9/9/9/9/9/7S1 b BL 1",
            "B*4c 2a1a L*1c / 0:B*5d:Placement 0:B*7f:Placement 0:B*8g:Placement 0:B*9h:Placement \
             2:L*1d:FinalMove 2:L*1e:FinalMove 2:L*1f:FinalMove 2:L*1g:FinalMove 2:L*1h:FinalMove \
             2:L*1i:FinalMove / 1:2a1b",
        ),
        // 手順でも別の手順でも、最後の L*1f に応手は合駒しか無いが、取り返せるので詰みではない
        (
            "9/7R1/8k/9/9/7P1/9/9/9 b GLs 1",
            "G*1b 1c1d 2b2e+ / 0:G*2c:Cook 2:L*1e:FinalMove 2:L*1f:FinalMove 2:L*1g:FinalMove \
             2:L*1h:FinalMove 2:L*1i:FinalMove / ",
        ),
        // 最後の 7c7a+ などには合駒できるが、取って返すとまた詰上りになる
        (
            "9/kL7/2R6/s8/R8/9/9/9/9 b SNs 1",
            "S*8c 9b9a 7c7a+ / 0:9e9d:Cook 0:N*8d:Cook 0:S*8a:Cook 0:S*9c:Placement \
             2:7c7a:FinalMove 2:8b8a+:FinalMove 2:8c9b+:FinalMove 2:9e9d:FinalMove / ",
        ),
        // 手順より後で成って、手順と同じ局面になる
        ("9/8k/5b3/8S/7+R1/9/9/9/K8 b s 1", "1d2c+ 1b1a 2c2b / 0:1d2c:Promotion / 1:1b2a"),
        (
            "8k/2B2rB2/9/7p1/9/9/9/9/9 b GSn 1",
            "G*2a 1a1b S*2c 1b1c 2c1d+ 1c1b 1d2c / 2:7b4e+:Cook 2:7b4e:Cook 4:2c1d:Promotion \
             6:7b4e+:FinalMove 6:7b4e:FinalMove / ",
        ),
    ];
    let mut compared = 0;
    for &(sfen, expected) in &cases {
        for mode in MateMode::ALL {
            let (_, check) = solve_and_check(sfen, mode, 1).expect("詰む局面");
            assert!(check.unchecked.is_empty(), "{sfen} {mode:?}: {:?}", check.unchecked);
            assert_eq!(summary(&check), expected, "{sfen} {mode:?}");
            if check.pv.len() as u32 <= ref_plies(&position(sfen)) {
                assert_matches_reference(sfen, &check);
                compared += 1;
            }
        }
    }
    assert!(
        compared * 3 >= cases.len() * MateMode::ALL.len() * 2,
        "照合した局面が少ない: {compared}"
    );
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

/// 解いた手順には予算内に調べきれない王手が残るが、変同の応手を選ぶと残らない
#[test]
fn lines_without_unchecked_checks_are_preferred() {
    let sfen = "9/9/9/9/5+R1Rg/9/5S1Lk/9/6S2 b 2b3g2s4n3l18p 1";
    let stop = AtomicBool::new(false);
    for mode in MateMode::ALL {
        let mut pos = position(sfen);
        let mut solver = solver_for(mode, 1);
        let MateResult::Mate(pv) = solver.solve(&mut pos, &MateLimits::default(), &stop, |_| {})
        else {
            panic!("詰む局面");
        };
        let check = solver
            .check_work(&mut pos, &pv, &MateLimits::default(), 3_000, &stop)
            .expect("解いた手順は詰み手順");
        assert_ne!(pv, check.pv, "{mode:?}");
        assert!(check.unchecked.is_empty() && check.settled, "{mode:?}: {check:?}");
        assert!(!check.alternatives.iter().any(|a| a.kind.is_cook()), "{mode:?}: {check:?}");
        assert!(check.same_len_replies.iter().any(|r| r.reply == pv[r.ply]), "{mode:?}");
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
        let first = &full.alternatives[0];
        assert!(shallow.unchecked.contains(&(first.ply, first.mv)), "{shallow:?}");
    }
}
