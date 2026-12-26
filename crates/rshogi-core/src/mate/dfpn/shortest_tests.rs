//! 最短手順モードのテスト
//!
//! 正解役は、正解手順の定義 (最短手数・受け方は最長・無駄合いは数えない・同手数なら駒余りの無い方) を
//! そのまま書いた総当たり。合法手は指し手生成を使わない [`legal_moves_by_rules`] で求める。

use std::sync::atomic::AtomicBool;

use rand::{Rng, SeedableRng};
use rand_xoshiro::Xoshiro256PlusPlus;

use super::state::MateState;
use super::tests::{
    ZUKOU_001, board_sfen, brute_mate_by_rules, checks_by_rules, has_illegal_pieces, position,
    pv_usi, random_kingless_position, random_tsume_position, worth_solving,
};
use super::verify::{check_mate_pv_by_rules, legal_moves_by_rules};
use super::*;
use crate::types::{Color, Hand, PieceType};

fn solve_shortest(pos: &mut Position, mode: MateMode, nodes: u64) -> MateResult {
    solve_counting(pos, mode, ShortestMode::Tsume, nodes)
}

fn solve_counting(
    pos: &mut Position,
    mode: MateMode,
    shortest: ShortestMode,
    nodes: u64,
) -> MateResult {
    solve_by_rule(Rule::Standard, pos, mode, shortest, nodes)
}

fn solve_by_rule(
    rule: Rule,
    pos: &mut Position,
    mode: MateMode,
    shortest: ShortestMode,
    nodes: u64,
) -> MateResult {
    let stop = AtomicBool::new(false);
    let limits = MateLimits { nodes, time_ms: 0 };
    let mut solver = DfpnSolver::with_mode(16, mode);
    solver.set_shortest(Some(shortest));
    solver.set_recapturable_futile(rule == Rule::RecapturableFutile);
    solver.solve(pos, &limits, &stop, |_| {})
}

fn shortest_len(sfen: &str, shortest: ShortestMode, nodes: u64) -> usize {
    let mut lens = Vec::new();
    for mode in MateMode::ALL {
        let mut pos = position(sfen);
        let MateResult::Mate(pv) = solve_counting(&mut pos, mode, shortest, nodes) else {
            panic!("{sfen} {mode:?} {shortest:?}: 詰みを返さない");
        };
        let futile_end = shortest == ShortestMode::Tsume;
        assert!(
            check_mate_pv_by_rules(&pos, &pv, futile_end),
            "{sfen} {mode:?} {shortest:?}: {}",
            pv_usi(&pv)
        );
        lens.push(pv.len());
    }
    assert_eq!(lens[0], lens[1], "{sfen} {shortest:?}: Speed と Power で手数が違う");
    lens[0]
}

// ---------------------------------------------------------------------------
// 正解役 (総当たり)
// ---------------------------------------------------------------------------

/// 正解役の数え方
pub(super) trait Judge: Copy {
    /// 取り返せる合駒も、ほかの条件を満たせば無駄合い
    fn recapturable_futile(self) -> bool;

    /// 局面が `plies` 手以内に詰むかを、読まずに決める局面なら `Some`
    fn settled(self, _pos: &Position, _plies: u32) -> Option<bool> {
        None
    }
}

/// 受け方が取り返せる合駒の扱い
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    /// 必ず有効な合駒 (既定)
    Standard,
    /// ほかの条件を満たせば無駄合い
    RecapturableFutile,
}

impl Judge for Rule {
    fn recapturable_futile(self) -> bool {
        self == Rule::RecapturableFutile
    }
}

const RULES: [Rule; 2] = [Rule::Standard, Rule::RecapturableFutile];

/// `plies` 手以内に詰ませたい受け方の局面 `pos` (王手されている) の応手 `mv` が無駄合いか: 駒打ちの合駒を
/// 王手している駒が取り (成・不成のどちらか)、受け方がその駒を取り返せず (`Judge::recapturable_futile` でなければ)、
/// 取った駒を受け方の持駒に戻した局面 M の詰み手数が、駒打ち以外の応手の詰み手数 + 1 の最大
/// (無ければ 0) 以下。M が `plies` 手以内に詰まなければ無駄合いとしない
pub(super) fn ref_is_futile(rule: impl Judge, pos: &mut Position, mv: Move, plies: u32) -> bool {
    let checkers = pos.checkers();
    if !mv.is_drop() || checkers.count() != 1 {
        return false;
    }
    let checker = checkers.lsb().unwrap();
    let defender = pos.side_to_move();
    pos.do_move_with_missing_kings(mv);
    let captures: Vec<Move> = checks_by_rules(pos)
        .into_iter()
        .filter(|m| !m.is_drop() && m.from() == checker && m.to() == mv.to())
        .collect();
    let mut returned_len: Option<u32> = None;
    for cap in captures {
        pos.do_move_with_missing_kings(cap);
        let recapture = legal_moves_by_rules(pos).iter().any(|r| !r.is_drop() && r.to() == mv.to());
        let mut returned = with_piece_returned(pos, mv.drop_piece_type(), defender);
        pos.undo_move(cap);
        if !rule.recapturable_futile() && recapture {
            continue;
        }
        let len = (0..=plies).step_by(2).find(|&n| ref_defense(rule, &mut returned, n));
        returned_len = match (returned_len, len) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    pos.undo_move(mv);
    let Some(len) = returned_len else {
        return false;
    };
    if len == 0 {
        return true;
    }
    // 駒打ち以外の応手で、詰み手数が len − 1 以上 (len − 3 手以内に詰まない) のものがあるか
    legal_moves_by_rules(pos).into_iter().any(|r| {
        if r.is_drop() {
            return false;
        }
        if len < 4 {
            return true;
        }
        pos.do_move_with_missing_kings(r);
        let mated = ref_mate(rule, pos, len - 3);
        pos.undo_move(r);
        !mated
    })
}

/// `pos` から攻め方の持駒の `pt` を 1 枚、受け方 `defender` の持駒に移した局面 (SFEN で作り直す)
pub(super) fn with_piece_returned(pos: &Position, pt: PieceType, defender: Color) -> Position {
    let mut hands = [pos.hand(Color::Black), pos.hand(Color::White)];
    hands[(!defender).index()] = hands[(!defender).index()].sub(pt);
    hands[defender.index()] = hands[defender.index()].add(pt);
    let sfen = pos.to_sfen();
    let mut fields: Vec<String> = sfen.split_whitespace().map(str::to_string).collect();
    fields[2] = hand_sfen(hands);
    position(&fields.join(" "))
}

fn hand_sfen(hands: [Hand; 2]) -> String {
    const ORDER: [(PieceType, char); 7] = [
        (PieceType::Rook, 'R'),
        (PieceType::Bishop, 'B'),
        (PieceType::Gold, 'G'),
        (PieceType::Silver, 'S'),
        (PieceType::Knight, 'N'),
        (PieceType::Lance, 'L'),
        (PieceType::Pawn, 'P'),
    ];
    let mut out = String::new();
    for (i, hand) in hands.iter().enumerate() {
        for (pt, c) in ORDER {
            let n = hand.count(pt);
            if n > 1 {
                out.push_str(&n.to_string());
            }
            if n > 0 {
                out.push(if i == 0 { c } else { c.to_ascii_lowercase() });
            }
        }
    }
    if out.is_empty() { "-".to_string() } else { out }
}

/// 攻め方の手番の `pos` が、無駄合いを数えない手数で `plies` 手以内に詰むか
pub(super) fn ref_mate(rule: impl Judge, pos: &mut Position, plies: u32) -> bool {
    if let Some(mated) = rule.settled(pos, plies) {
        return mated;
    }
    if plies == 0 {
        return false;
    }
    for mv in checks_by_rules(pos) {
        pos.do_move_with_missing_kings(mv);
        let mated = ref_defense(rule, pos, plies - 1);
        pos.undo_move(mv);
        if mated {
            return true;
        }
    }
    false
}

/// 受け方の手番の `pos` が `plies` 手以内に詰むか (無駄合いは詰みとして数えない)
pub(super) fn ref_defense(rule: impl Judge, pos: &mut Position, plies: u32) -> bool {
    if let Some(mated) = rule.settled(pos, plies) {
        return mated;
    }
    for mv in legal_moves_by_rules(pos) {
        if ref_is_futile(rule, pos, mv, plies) {
            continue;
        }
        if plies == 0 {
            return false;
        }
        pos.do_move_with_missing_kings(mv);
        let mated = ref_mate(rule, pos, plies - 1);
        pos.undo_move(mv);
        if !mated {
            return false;
        }
    }
    true
}

/// 最短の詰み手数 (`max` 手以内に詰まなければ `None`)
fn ref_len(rule: Rule, pos: &mut Position, max: u32) -> Option<u32> {
    (1..=max).step_by(2).find(|&n| ref_mate(rule, pos, n))
}

/// 詰み手数 `d` の局面から、両者が正解手順の候補を選んで詰上りで攻め方の持駒が空になる手順があるか
pub(super) fn ref_clean(
    rule: Rule,
    pos: &mut Position,
    d: u32,
    or_node: bool,
    attacker: Color,
) -> bool {
    if or_node {
        for mv in checks_by_rules(pos) {
            pos.do_move_with_missing_kings(mv);
            let ok = ref_defense(rule, pos, d - 1) && ref_clean(rule, pos, d - 1, false, attacker);
            pos.undo_move(mv);
            if ok {
                return true;
            }
        }
        return false;
    }
    if d == 0 {
        return pos.hand(attacker) == Hand::EMPTY;
    }
    for mv in legal_moves_by_rules(pos) {
        if ref_is_futile(rule, pos, mv, d) {
            continue;
        }
        pos.do_move_with_missing_kings(mv);
        let longest = d < 4 || !ref_mate(rule, pos, d - 3);
        let ok = longest && ref_clean(rule, pos, d - 1, true, attacker);
        pos.undo_move(mv);
        if ok {
            return true;
        }
    }
    false
}

/// 手順の最後の局面で攻め方の持駒が空か
fn ends_clean(pos: &Position, pv: &[Move]) -> bool {
    let attacker = pos.side_to_move();
    let mut pos = pos.clone();
    pos.clear_checkers_without_king();
    for &mv in pv {
        pos.do_move_with_missing_kings(mv);
    }
    pos.hand(attacker) == Hand::EMPTY
}

/// 手順の各手が定義どおりか: 攻め方の手の後は残りの手数で詰み、受け方の手は無駄合いでなく残りの手数より
/// 短く詰まない (最長)。最後の局面の応手はすべて無駄合い
fn assert_pv_follows_definition(rule: Rule, sfen: &str, pv: &[Move]) {
    let mut pos = position(sfen);
    pos.clear_checkers_without_king();
    let len = pv.len() as u32;
    for (i, &mv) in pv.iter().enumerate() {
        let rest = len - i as u32;
        if i % 2 == 1 {
            assert!(!ref_is_futile(rule, &mut pos, mv, rest), "{sfen}: {} 手目は無駄合い", i + 1);
        }
        pos.do_move_with_missing_kings(mv);
        if i % 2 == 0 {
            assert!(ref_defense(rule, &mut pos, rest - 1), "{sfen}: {} 手目の後に詰まない", i + 1);
        } else if rest >= 4 {
            assert!(
                !ref_mate(rule, &mut pos, rest - 3),
                "{sfen}: {} 手目より長い応手がある",
                i + 1
            );
        }
    }
    for reply in legal_moves_by_rules(&mut pos) {
        assert!(
            ref_is_futile(rule, &mut pos, reply, 0),
            "{sfen}: 詰上りに無駄合いでない応手 {}",
            reply.to_usi()
        );
    }
}

/// 最短手順モードの手順が正解役と同じ手数で、駒余りの有無も一致することを、両方のモードで確かめる
fn assert_matches_reference(sfen: &str, expected_len: u32) {
    assert_matches_reference_by_rule(Rule::Standard, sfen, expected_len);
}

fn assert_matches_reference_by_rule(rule: Rule, sfen: &str, expected_len: u32) {
    let mut pos = position(sfen);
    pos.clear_checkers_without_king();
    assert_eq!(
        ref_len(rule, &mut pos, expected_len),
        Some(expected_len),
        "{sfen}: 正解役の手数"
    );
    let attacker = pos.side_to_move();
    let clean = ref_clean(rule, &mut pos, expected_len, true, attacker);
    for mode in MateMode::ALL {
        let mut pos = position(sfen);
        let MateResult::Mate(pv) =
            solve_by_rule(rule, &mut pos, mode, ShortestMode::Tsume, 5_000_000)
        else {
            panic!("{sfen} {mode:?} {rule:?}: 詰みを返さない");
        };
        assert!(
            check_mate_pv_by_rules(&pos, &pv, true),
            "{sfen} {mode:?} {rule:?}: {}",
            pv_usi(&pv)
        );
        assert_eq!(pv.len() as u32, expected_len, "{sfen} {mode:?} {rule:?}: {}", pv_usi(&pv));
        assert_eq!(
            ends_clean(&pos, &pv),
            clean,
            "{sfen} {mode:?} {rule:?}: 駒余り {}",
            pv_usi(&pv)
        );
        assert_pv_follows_definition(rule, sfen, &pv);
    }
}

// ---------------------------------------------------------------------------
// 手作りの局面
// ---------------------------------------------------------------------------

#[test]
fn futile_interpositions_are_not_counted() {
    // ▲9一飛まで。受け方の歩の合駒は、飛車が取ると同じ形で詰むので無駄合い
    let sfen = "8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1";
    assert_matches_reference(sfen, 1);
    let mut pos = position(sfen);
    let MateResult::Mate(pv) = solve_shortest(&mut pos, MateMode::Power, 100_000) else {
        panic!("{sfen}");
    };
    // 成・不成のどちらでも詰む
    assert!(matches!(pv_usi(&pv).as_str(), "9i9a" | "9i9a+"), "{}", pv_usi(&pv));
    // 無駄合いを数えると 7 手より長い (受け方の歩の合駒を数える)
    let mut pos = position("8k/9/9/6R1p/9/9/9/9/9 b GSp 1");
    assert!(!brute_mate_by_rules(&mut pos, 5));
    assert_matches_reference("8k/9/9/6R1p/9/9/9/9/9 b GSp 1", 5);
}

#[test]
fn positions_without_interpositions_match_the_reference() {
    // 受け方が持駒を持たない局面 (総当たりが重くならないよう駒の少ない局面)
    for (sfen, len) in [
        ("4k4/9/4P4/9/9/9/9/9/9 b G 1", 1),
        ("9/4k1g2/2G3R2/9/4G4/9/9/9/K8 b R 1", 3),
        ("5k3/9/5gR2/9/9/9/9/9/5K3 b GS 1", 3),
        ("1k7/1s7/3R5/N8/9/9/9/9/9 b 2G 1", 5),
    ] {
        assert_matches_reference(sfen, len);
    }
}

#[test]
fn effective_interpositions_are_counted() {
    // 最短の王手の後に、無駄合いでない合駒が最長の応手としてある。2 局面目は、後手の竜の王手 △9一竜 への ▲9二香を
    // 竜で取ると玉に竜を取り返されるので有効な合駒
    for sfen in [
        "9/8k/9/6+R+L1/9/9/9/9/9 b LPsp 1",
        "8+r/9/K8/2+r6/9/9/9/9/9 w L2g 1",
    ] {
        assert_matches_reference(sfen, 3);
        let mut pos = position(sfen);
        pos.clear_checkers_without_king();
        let mut effective = false;
        for mv in checks_by_rules(&mut pos) {
            pos.do_move_with_missing_kings(mv);
            if ref_defense(Rule::Standard, &mut pos, 2) {
                effective |= legal_moves_by_rules(&mut pos)
                    .into_iter()
                    .any(|r| r.is_drop() && !ref_is_futile(Rule::Standard, &mut pos, r, 2));
            }
            pos.undo_move(mv);
        }
        assert!(effective, "{sfen}");
    }
}

/// 取り返されて詰みが長くなる合駒は有効な合駒として数える。
/// - 7 手詰: ▲6四竜への△4四歩などは ▲同竜 △同玉と竜を取り返されて詰みが長くなる (無駄合いとすると 5 手)
/// - 9 手詰 (2 局面): ▲3一飛 (▲7一飛) への唯一の応手△2一金 (△2一香) は ▲同飛成 △同玉と取り返される。
///   取り返された後の詰みの手数で受け方の局面の手数が決まるので、無駄合いにすると手順が作れない
#[test]
fn recaptured_interpositions_are_counted() {
    for (sfen, len) in [
        ("ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1", 7),
        ("8k/7pp/9/6P2/5B3/9/9/9/9 b RGNg 1", 9),
        ("8k/7pp/9/9/5B3/9/9/9/9 b RGNl 1", 9),
    ] {
        for mode in MateMode::ALL {
            let mut pos = position(sfen);
            let MateResult::Mate(pv) = solve_shortest(&mut pos, mode, 5_000_000) else {
                panic!("{sfen} {mode:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pv.len(), len, "{sfen} {mode:?}: {}", pv_usi(&pv));
        }
    }
}

#[test]
fn same_length_replies_prefer_no_leftover_pieces() {
    // 受け方の最長の応手のうち、詰上りで攻め方の持駒が余るものと余らないものがある
    for (sfen, len) in [
        ("9/1k7/9/2+B6/9/9/9/9/4K4 b GS 1", 3),
        ("9/8k/6G2/8B/9/9/9/9/2K6 b GS 1", 3),
        ("9/9/5k3/3+R5/6G+R1/9/9/9/8K b B 1", 5),
        ("8r/9/6k2/5L3/4+R1S2/7S1/9/9/9 b GSl 1", 5),
    ] {
        assert_matches_reference(sfen, len);
    }
}

/// 乱択局面で、最短手順モードの手数と駒余りの有無が正解役と一致する
#[test]
fn shortest_mode_matches_reference_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0001);
    let (mut tested, mut mates) = (0, 0);
    while tested < 300 {
        let pos = if tested % 2 == 0 {
            random_tsume_position(&mut rng)
        } else {
            random_kingless_position(&mut rng)
        };
        let Some(mut pos) = pos else { continue };
        tested += 1;
        pos.clear_checkers_without_king();
        let sfen = pos.to_sfen();
        let references = RULES.map(|rule| (rule, ref_len(rule, &mut pos, 5)));
        if !worth_solving(tested, references.iter().any(|(_, len)| len.is_some())) {
            continue;
        }
        for ((rule, reference), mode) in
            references.into_iter().flat_map(|r| MateMode::ALL.map(|mode| (r, mode)))
        {
            let mut pos = position(&sfen);
            match (solve_by_rule(rule, &mut pos, mode, ShortestMode::Tsume, 2_000_000), reference) {
                (MateResult::Mate(pv), Some(len)) => {
                    assert!(
                        check_mate_pv_by_rules(&pos, &pv, true),
                        "{sfen} {mode:?} {rule:?}: {}",
                        pv_usi(&pv)
                    );
                    assert_eq!(pv.len() as u32, len, "{sfen} {mode:?} {rule:?}: {}", pv_usi(&pv));
                    let mut root = position(&sfen);
                    root.clear_checkers_without_king();
                    let attacker = root.side_to_move();
                    let clean = ref_clean(rule, &mut root, len, true, attacker);
                    assert_eq!(
                        ends_clean(&pos, &pv),
                        clean,
                        "{sfen} {mode:?} {rule:?}: 駒余り {}",
                        pv_usi(&pv)
                    );
                    assert_pv_follows_definition(rule, &sfen, &pv);
                }
                (MateResult::Mate(pv), None) => {
                    assert!(
                        pv.len() > 5,
                        "{sfen} {mode:?} {rule:?}: 正解役は 5 手以内に詰まない {}",
                        pv_usi(&pv)
                    );
                }
                (other, Some(len)) => {
                    panic!("{sfen} {mode:?} {rule:?}: {len} 手で詰むのに {other:?}")
                }
                (_, None) => {}
            }
        }
        mates += usize::from(references[0].1.is_some());
    }
    assert!(mates >= 30, "詰みの局面が少なすぎる: {mates}");
}

/// 作意推定モードは小さい局面では予算内に縮めきれるので、正解役と同じ手数の正しい手順を返す
#[test]
fn estimate_mode_matches_reference_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0003);
    let (mut tested, mut mates) = (0, 0);
    while tested < 300 {
        let pos = if tested % 2 == 0 {
            random_tsume_position(&mut rng)
        } else {
            random_kingless_position(&mut rng)
        };
        let Some(mut pos) = pos else { continue };
        tested += 1;
        pos.clear_checkers_without_king();
        let sfen = pos.to_sfen();
        let references = RULES.map(|rule| (rule, ref_len(rule, &mut pos, 5)));
        if !worth_solving(tested, references.iter().any(|(_, len)| len.is_some())) {
            continue;
        }
        for ((rule, reference), mode) in
            references.into_iter().flat_map(|r| MateMode::ALL.map(|mode| (r, mode)))
        {
            let mut pos = position(&sfen);
            match (
                solve_by_rule(rule, &mut pos, mode, ShortestMode::Estimate, 2_000_000),
                reference,
            ) {
                (MateResult::Mate(pv), Some(len)) => {
                    assert!(
                        check_mate_pv_by_rules(&pos, &pv, true),
                        "{sfen} {mode:?} {rule:?}: {}",
                        pv_usi(&pv)
                    );
                    assert_eq!(pv.len() as u32, len, "{sfen} {mode:?} {rule:?}: {}", pv_usi(&pv));
                }
                (MateResult::Mate(pv), None) => {
                    assert!(
                        pv.len() > 5,
                        "{sfen} {mode:?} {rule:?}: 正解役は 5 手以内に詰まない {}",
                        pv_usi(&pv)
                    );
                }
                (other, Some(len)) => {
                    panic!("{sfen} {mode:?} {rule:?}: {len} 手で詰むのに {other:?}")
                }
                (_, None) => {}
            }
        }
        mates += usize::from(references[0].1.is_some());
    }
    assert!(mates >= 30, "詰みの局面が少なすぎる: {mates}");
}

/// 並列に解いても (手順を求める段階は 1 スレッド)、1 スレッドと同じ手数になる
#[test]
fn shortest_mode_with_threads_matches_single_thread() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0002);
    let mut mates = 0;
    while mates < 8 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let MateResult::Mate(single) = solve_shortest(&mut pos, MateMode::Power, 2_000_000) else {
            continue;
        };
        mates += 1;
        for mode in MateMode::ALL {
            let stop = AtomicBool::new(false);
            let mut solver = DfpnSolver::with_mode(16, mode);
            solver.set_shortest(Some(ShortestMode::Tsume));
            solver.set_threads(4);
            solver.parallel_from_the_start();
            let limits = MateLimits {
                nodes: 2_000_000,
                time_ms: 0,
            };
            let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
                panic!("{} {mode:?}", pos.to_sfen());
            };
            assert_eq!(pv.len(), single.len(), "{} {mode:?}: {}", pos.to_sfen(), pv_usi(&pv));
        }
    }
}

/// 作意推定を複数スレッドで解いても、小さい局面では正解役と同じ手数の正しい手順を返す
#[test]
fn estimate_mode_with_threads_matches_reference() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0004);
    let mut mates = 0;
    while mates < 20 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let Some(len) = ref_len(Rule::Standard, &mut pos, 5) else {
            continue;
        };
        mates += 1;
        for mode in MateMode::ALL {
            let mut pos = position(&sfen);
            let stop = AtomicBool::new(false);
            let mut solver = DfpnSolver::with_mode(16, mode);
            solver.set_shortest(Some(ShortestMode::Estimate));
            solver.set_threads(4);
            solver.parallel_from_the_start();
            let limits = MateLimits {
                nodes: 2_000_000,
                time_ms: 0,
            };
            let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
                panic!("{sfen} {mode:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pv.len() as u32, len, "{sfen} {mode:?}: {}", pv_usi(&pv));
        }
    }
}

/// 手順を求める段階でノード数の上限に達したら Unknown で、局面は元に戻る
#[test]
fn shortest_mode_stops_at_the_node_limit() {
    // 判定は上限内に終わるが、最短手順を求める段階は上限を超える
    let sfen = "ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1";
    let mut pos = position(sfen);
    let before = pos.to_sfen();
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: 20_000,
        time_ms: 0,
    };
    let judged = DfpnSolver::with_mode(16, MateMode::Power).solve(&mut pos, &limits, &stop, |_| {});
    assert!(matches!(judged, MateResult::Mate(_)), "判定は上限内に終わる: {judged:?}");
    assert_eq!(solve_shortest(&mut pos, MateMode::Power, 20_000), MateResult::Unknown);
    assert_eq!(pos.to_sfen(), before);
}

/// 制限を変えて解いても、正解手順 (手数と駒余りの有無) か Unknown のどちらかを返す。
/// 無駄合いの判定や駒余りの比較の途中で制限に達しても、確かめ切れていない手順を返さない
#[test]
fn shortest_mode_returns_the_solution_or_unknown_under_limits() {
    for (sfen, len) in [
        ("ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1", 7),
        ("9/9/5k3/3+R5/6G+R1/9/9/9/8K b B 1", 5),
        ("8k/7pp/9/6P2/5B3/9/9/9/9 b RGNg 1", 9),
    ] {
        for mode in MateMode::ALL {
            let stop = AtomicBool::new(false);
            let mut solver = DfpnSolver::with_mode(16, mode);
            solver.set_shortest(Some(ShortestMode::Tsume));
            let mut pos = position(sfen);
            let MateResult::Mate(full) =
                solver.solve(&mut pos, &MateLimits::default(), &stop, |_| {})
            else {
                panic!("{sfen} {mode:?}");
            };
            assert_eq!(full.len(), len, "{sfen} {mode:?}: {}", pv_usi(&full));
            let clean = ends_clean(&pos, &full);
            let total = solver.nodes();
            for i in 1..16 {
                let limits = MateLimits {
                    nodes: total * i / 16,
                    time_ms: 0,
                };
                match solver.solve(&mut pos, &limits, &stop, |_| {}) {
                    MateResult::Mate(pv) => {
                        assert_eq!(pv.len(), len, "{sfen} {mode:?} {limits:?}: {}", pv_usi(&pv));
                        assert_eq!(ends_clean(&pos, &pv), clean, "{sfen} {mode:?} {limits:?}");
                    }
                    MateResult::Unknown => {}
                    other => panic!("{sfen} {mode:?} {limits:?}: {other:?}"),
                }
            }
        }
    }
}

/// 無駄合いを数えない詰みは、持駒違いの局面に流用される置換表に書かず、最短手順モードの表に局面の完全一致で
/// だけ書く (攻め方の持駒が多い局面では他の応手が短くなり、無駄合いだった合駒が有効になって長くなりうる)
#[test]
fn futility_counted_mates_are_not_shared_across_hands() {
    use super::search::{Budget, NodeArgs, Scratch, Searcher, ShortestTables};
    use super::state::MateState;
    use super::table::MateTable;
    use crate::time::Instant;

    // ▲9一飛の後: 受け方の応手は無駄合いの歩打ちだけなので、無駄合いを数えなければ 0 手で詰み
    let mut pos = position("8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1");
    let attacker = pos.side_to_move();
    MateState::do_move(&mut pos, Move::from_usi("9i9a").unwrap());
    let stop = AtomicBool::new(false);
    let mut progress = |_| {};
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit: 0,
        time_limit_ms: 0,
        start: Instant::now(),
        progress: &mut progress,
    };
    let table = MateTable::new(1, true);
    let tables = ShortestTables::new();
    let mut scratch = Scratch::new();
    let mut searcher = Searcher::<_, true>::new(&table, &mut scratch, attacker, budget);
    searcher.enable_shortest(true, &tables);
    let result = searcher.search(&mut pos, NodeArgs::unbounded(0, false, 0), &mut 0).unwrap();
    assert!(result.is_proven());
    let key = pos.table_key(attacker);
    assert_eq!(tables.mate_len(key.key), Some(0));
    for hand in [key.hand, key.hand.add(PieceType::Gold)] {
        let probed = table.probe::<true>(super::table::TableKey { hand, ..key });
        assert!(probed.is_none_or(|v| v.pn != 0), "{hand:?}: {probed:?}");
    }
}

/// 合駒を取った駒を受け方が取り返せるなら、詰み手数が同じでも有効な合駒。▲9一竜への△2一歩は、▲同竜を
/// △同玉と取り返せる (取って歩を戻した局面は 2 手で詰み、合駒以外の△1二玉も 2 手で詰むが、無駄合いにしない)。
/// 取り返せる合駒も無駄合いになりうる定義では無駄合いになる。同じ表で定義を替えても、前の判定は残らない
#[test]
fn recapturable_interpositions_are_effective_unless_counted_as_futile() {
    let sfen = "g7k/RP7/6G2/8P/9/9/9/9/4K4 b p 1";
    let mut pos = position(sfen);
    let attacker = pos.side_to_move();
    MateState::do_move(&mut pos, Move::from_usi("9b9a+").unwrap());
    let drop = Move::from_usi("P*2a").unwrap();
    let drop = legal_moves_by_rules(&mut pos)
        .into_iter()
        .find(|m| m.raw() == drop.raw())
        .unwrap();
    let tables = ShortestTables::new();
    for rule in [Rule::Standard, Rule::RecapturableFutile, Rule::Standard] {
        let futile = rule == Rule::RecapturableFutile;
        assert_matches_reference_by_rule(rule, sfen, 3);
        // 攻め方の玉が無くても同じ
        assert_matches_reference_by_rule(rule, "g7k/RP7/6G2/8P/9/9/9/9/9 b p 1", 3);
        assert_eq!(ref_is_futile(rule, &mut pos, drop, 2), futile, "{rule:?}");
        with_tsume_searcher(rule, attacker, &tables, |searcher| {
            let len = searcher.futile_drop(&mut pos, drop, 2).unwrap().map(|(_, len)| len);
            assert_eq!(len, futile.then_some(2), "{rule:?}");
        });
    }
}

/// 取り返されて詰みが長くなる合駒と、唯一の応手になる取り返せる合駒は、どちらの定義でも無駄合いでない。
/// 取って駒を戻した局面が上限内に詰むので、上限で詰まないためではなく、手数の比較で有効と判定される
#[test]
fn interpositions_lengthened_by_recapture_are_effective_in_both_rules() {
    fn check<S: MateState<Mv = Move>>(
        st: &mut S,
        attacker: Color,
        drop: Move,
        capture: Move,
        limit: u16,
    ) {
        let mut slot = None;
        st.do_move(drop);
        st.do_move(capture);
        assert!(st.can_recapture(drop));
        assert!(st.captured_piece_returned_into(attacker, &mut slot));
        st.undo_move(capture);
        st.undo_move(drop);
        let mut returned = slot.unwrap();
        for rule in RULES {
            let tables = ShortestTables::new();
            with_tsume_searcher(rule, attacker, &tables, |searcher| {
                let args = NodeArgs::unbounded(0, false, limit);
                let result = searcher.search(&mut returned, args, &mut 0).unwrap();
                assert!(result.is_proven(), "{rule:?}");
                assert_eq!(searcher.futile_drop(st, drop, limit).unwrap(), None, "{rule:?}");
            });
        }
    }
    for (sfen, checking, drop, capture, limit) in [
        (
            "ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1",
            "6b6d+",
            "P*4d",
            "6d4d",
            12,
        ),
        ("8k/7pp/9/6P2/5B3/9/9/9/9 b RGNg 1", "R*3a", "G*2a", "3a2a+", 8),
        ("8k/7pp/9/9/5B3/9/9/9/9 b RGNl 1", "R*7a", "L*2a", "7a2a+", 8),
    ] {
        let mut pos = position(sfen);
        pos.clear_checkers_without_king();
        let attacker = pos.side_to_move();
        let line = [checking, drop, capture].map(|usi| {
            let mv = legal_moves_by_rules(&mut pos)
                .into_iter()
                .find(|m| m.to_usi() == usi)
                .unwrap_or_else(|| panic!("{sfen} {usi}"));
            pos.do_move_with_missing_kings(mv);
            mv
        });
        pos.undo_move(line[2]);
        pos.undo_move(line[1]);
        for rule in RULES {
            assert!(!ref_is_futile(rule, &mut pos, line[1], 6), "{sfen} {rule:?}");
        }
        let mut root = position(sfen);
        if root.pieces(attacker, PieceType::King).is_empty() {
            let mut st = NoAttackerKing::new(root);
            st.do_move(line[0]);
            check(&mut st, attacker, line[1], line[2], limit);
        } else {
            MateState::do_move(&mut root, line[0]);
            check(&mut root, attacker, line[1], line[2], limit);
        }
    }
}

/// 最短手順を求める段階 (無駄合いの判定で別の局面を解いている間も) も進捗を知らせ、ノード数は増え続ける
#[test]
fn shortest_mode_reports_monotonic_progress() {
    // 最短手順を求め終わるまで時間制限より十分長くかかる局面 (85 手詰) を、時間制限で打ち切る
    let mut pos = position(
        "1lnpGpBs1/lg1g3p1/p2+N4l/1S1P2k2/2Sn5/Pp2pn1K1/GPp+pR1pP1/+p2+ps3p/1B1LP1R2 b P 5",
    );
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: 0,
        time_ms: 3_500,
    };
    let mut solver = DfpnSolver::with_mode(16, MateMode::Power);
    solver.set_shortest(Some(ShortestMode::Tsume));
    let mut reported = Vec::new();
    solver.solve(&mut pos, &limits, &stop, |p| reported.push((p.elapsed_ms, p.nodes)));
    assert!(reported.len() >= 2, "{reported:?}");
    assert!(reported.windows(2).all(|w| w[0].1 < w[1].1), "{reported:?}");
    // 部分探索に入れ子で入っても、通知の間隔は探索全体で約 1 秒
    assert!(reported.windows(2).all(|w| w[1].0 >= w[0].0 + 900), "{reported:?}");
}

/// 無駄合いの判定で別の局面を解いている間も、進捗をこの探索のノード数に足して知らせる
#[test]
fn futility_checks_forward_progress() {
    use super::search::{Budget, NodeArgs, Scratch, Searcher, ShortestTables};
    use super::state::MateState;
    use super::table::MateTable;
    use crate::time::Instant;

    // 85 手詰の途中の受け方の局面。上限 20 手での合駒の判定で、合駒を取って戻した局面などを別に解く
    let mut pos = position(
        "1l1p1p3/l1k2+R3/p1gNS+P2+P/1S7/2Sn5/Pp2pn1K1/GPp+p3P1/+p2+ps3p/1B1LP4 w Lrb2gn2p 70",
    );
    let attacker = !pos.side_to_move();
    let stop = AtomicBool::new(false);
    let mut reported = Vec::new();
    let mut progress = |p: MateProgress| reported.push(p.nodes);
    // 開始を過去にして、最初に数えるノードで進捗を知らせる時刻を過ぎているようにする
    let start = Instant::now().checked_sub(std::time::Duration::from_secs(5)).unwrap();
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit: 0,
        time_limit_ms: 0,
        start,
        progress: &mut progress,
    };
    let table = MateTable::new(16, true);
    let tables = ShortestTables::new();
    let mut scratch = Scratch::new();
    let mut searcher = Searcher::<_, true>::new(&table, &mut scratch, attacker, budget);
    configure(&mut searcher, MateMode::Power);
    searcher.enable_shortest(true, &tables);
    // この探索で先にノードを数えておき、進捗がそれに部分探索の分を足した値になることを確かめる
    searcher.search(&mut pos, NodeArgs::unbounded(0, false, 0), &mut 0).unwrap();
    let before = searcher.nodes();
    assert!(before > 0);
    // 部分探索の最初に数えるノードで知らせる
    searcher.set_next_progress(0);
    let mut drops = Vec::new();
    MateState::generate(&pos, false, &mut drops);
    drops.retain(|m| m.is_drop());
    for mv in drops {
        searcher.futile_drop(&mut pos, mv, 20).unwrap();
    }
    let nodes = searcher.nodes();
    // 最初の通知はこの探索自身から、それより後は部分探索から (この探索で数えた分より多い)
    assert!(reported.len() >= 2, "{reported:?}");
    assert_eq!(reported[0], before);
    assert!(
        reported[1..].iter().all(|&n| before < n && n <= nodes),
        "{reported:?} / {before}..{nodes}"
    );
}

/// 全応手を数える最短手順は合駒も受け方の手として数えるので、詰将棋のルールより長くなりうる
#[test]
fn all_mode_counts_every_interposition() {
    for (sfen, tsume, all) in [
        // ▲1七飛の 1 筋の合駒はどれも同飛と取って詰む無駄合いだが、全応手では合駒を続けて逃れる
        (
            "l7k/r4+B1P1/p1ns1P1G1/5sp2/2Ppp4/1pp6/PP1PP1gpb/2GS+s3R/LNK6 b 3Pg2n2lp 117",
            1,
            11,
        ),
        ("8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1", 1, 5),
        ("g7k/RP7/6G2/8P/9/9/9/9/4K4 b p 1", 3, 3),
        ("ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1", 7, 7),
    ] {
        assert_eq!(shortest_len(sfen, ShortestMode::Tsume, 5_000_000), tsume, "{sfen}");
        assert_eq!(shortest_len(sfen, ShortestMode::All, 5_000_000), all, "{sfen}");
    }
}

/// 全応手を数える数え方では、無駄合いの判定 (別の局面を解く) をしない
#[test]
fn all_mode_does_not_search_futility() {
    use super::search::{Budget, Scratch, Searcher, ShortestTables};
    use super::state::MateState;
    use super::table::MateTable;
    use crate::time::Instant;

    // ▲9一飛の後の歩の合駒は、詰将棋のルールでは無駄合い
    let mut pos = position("8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1");
    let attacker = pos.side_to_move();
    MateState::do_move(&mut pos, Move::from_usi("9i9a").unwrap());
    let drop = Move::from_usi("P*5a").unwrap();
    let drop = legal_moves_by_rules(&mut pos)
        .into_iter()
        .find(|m| m.raw() == drop.raw())
        .unwrap();
    let stop = AtomicBool::new(false);
    let mut progress = |_| {};
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit: 0,
        time_limit_ms: 0,
        start: Instant::now(),
        progress: &mut progress,
    };
    let table = MateTable::new(1, true);
    let tables = ShortestTables::new();
    let mut scratch = Scratch::new();
    let mut searcher = Searcher::<_, true>::new(&table, &mut scratch, attacker, budget);
    searcher.enable_shortest(false, &tables);
    assert_eq!(searcher.futile_drop(&mut pos, drop, 4).unwrap(), None);
    assert_eq!(searcher.nodes(), 0);
    searcher.enable_shortest(true, &tables);
    assert!(searcher.futile_drop(&mut pos, drop, 4).unwrap().is_some());
    assert!(searcher.nodes() > 0);
}

/// 乱択局面で、全応手を数える最短手順の手数が総当たり (すべての応手を数える) の最短手数と一致する
#[test]
fn all_mode_matches_brute_force_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0003);
    let (mut tested, mut mates) = (0, 0);
    while tested < 200 {
        let pos = if tested % 2 == 0 {
            random_tsume_position(&mut rng)
        } else {
            random_kingless_position(&mut rng)
        };
        let Some(mut pos) = pos else { continue };
        tested += 1;
        pos.clear_checkers_without_king();
        let sfen = pos.to_sfen();
        let brute = (1..=5).step_by(2).find(|&n| brute_mate_by_rules(&mut pos, n));
        for mode in MateMode::ALL {
            let mut pos = position(&sfen);
            match (solve_counting(&mut pos, mode, ShortestMode::All, 2_000_000), brute) {
                (MateResult::Mate(pv), Some(len)) => {
                    assert!(
                        check_mate_pv_by_rules(&pos, &pv, false),
                        "{sfen} {mode:?}: {}",
                        pv_usi(&pv)
                    );
                    assert_eq!(pv.len() as u32, len, "{sfen} {mode:?}: {}", pv_usi(&pv));
                }
                (MateResult::Mate(pv), None) => {
                    assert!(
                        pv.len() > 5,
                        "{sfen} {mode:?}: 総当たりは 5 手以内に詰まない {}",
                        pv_usi(&pv)
                    );
                }
                (other, Some(len)) => panic!("{sfen} {mode:?}: {len} 手で詰むのに {other:?}"),
                (_, None) => {}
            }
        }
        mates += usize::from(brute.is_some());
    }
    assert!(mates >= 20, "詰みの局面が少なすぎる: {mates}");
}

/// 全応手を数える手数は、詰将棋のルールの手数以上 (既知の長手数の局面。release で手動実行)
#[test]
#[ignore]
fn all_mode_is_not_shorter_than_tsume_on_long_mates() {
    let kingless = ZUKOU_001.replace("2N5K", "2N6");
    for sfen in [
        "2p1kS1nl/1+L1g2+P2/3p1p3/4p2p1/3+blNp2/+Rb4P2/3PP4/3G1G3/3K1L+r2 w g3s2n8p 128",
        "ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1",
        "1lnpGpBs1/lg1g3p1/p2+N4l/1S1P2k2/2Sn5/Pp2pn1K1/GPp+pR1pP1/+p2+ps3p/1B1LP1R2 b P 5",
        ZUKOU_001,
        kingless.as_str(),
    ] {
        let tsume = shortest_len(sfen, ShortestMode::Tsume, 0);
        let all = shortest_len(sfen, ShortestMode::All, 0);
        assert!(all >= tsume, "{sfen}: 全応手 {all} / 詰将棋 {tsume}");
    }
}

/// 将棋図巧 第 1 番 (作意 69 手)。攻め方の玉がある既存の局面と、玉を除いた原図の両方 (release で手動実行)
#[test]
#[ignore]
fn solves_zukou_001_in_its_intended_length() {
    let kingless = ZUKOU_001.replace("2N5K", "2N6");
    for sfen in [ZUKOU_001, kingless.as_str()] {
        for mode in MateMode::ALL {
            let mut pos = position(sfen);
            let MateResult::Mate(pv) = solve_shortest(&mut pos, mode, 0) else {
                panic!("{sfen} {mode:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pv.len(), 69, "{sfen} {mode:?}: {}", pv_usi(&pv));
        }
    }
}

/// 作意推定も将棋図巧 第 1 番で作意の手順を返す。推定は置換表に残った証明の手数を頼りに選ぶので、表が小さいと
/// 外れやすい (16 MB では受け方が短く詰む応手を選んだ 49 手になる) (release で手動実行)
#[test]
#[ignore]
fn estimate_mode_finds_zukou_001_intended_length() {
    let kingless = ZUKOU_001.replace("2N5K", "2N6");
    for sfen in [ZUKOU_001, kingless.as_str()] {
        for mode in MateMode::ALL {
            let mut pos = position(sfen);
            let stop = AtomicBool::new(false);
            let mut solver = DfpnSolver::with_mode(64, mode);
            solver.set_shortest(Some(ShortestMode::Estimate));
            let MateResult::Mate(pv) = solver.solve(
                &mut pos,
                &MateLimits {
                    nodes: 0,
                    time_ms: 0,
                },
                &stop,
                |_| {},
            ) else {
                panic!("{sfen} {mode:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pv.len(), 69, "{sfen} {mode:?}: {}", pv_usi(&pv));
        }
    }
}

/// 作意 27 手の江戸期の作品。作意推定の 1 巡目は受け方が短く詰む応手を選んだ 19 手になり、選び直しで作意に戻る。
/// 選び直しで前の手順の手数を子の詰み手数の上限に使うと、手順を作れずに 1 巡目の手順が残る。縮める試みの予算を
/// 3 万ノードに下げても 19 手になる (release で手動実行)
#[test]
#[ignore]
fn estimate_mode_rechooses_past_a_short_reply() {
    let sfen = "9/9/9/9/9/4SppPg/4+p3+B/4G3g/5k+rrS b BGS2Ps4n4l12p 1";
    let mut pos = position(sfen);
    let stop = AtomicBool::new(false);
    let mut solver = DfpnSolver::with_mode(64, MateMode::Power);
    solver.set_shortest(Some(ShortestMode::Estimate));
    let MateResult::Mate(pv) = solver.solve(
        &mut pos,
        &MateLimits {
            nodes: 0,
            time_ms: 0,
        },
        &stop,
        |_| {},
    ) else {
        panic!("{sfen}");
    };
    assert!(check_mate_pv_by_rules(&pos, &pv, true), "{}", pv_usi(&pv));
    assert_eq!(pv.len(), 27, "{}", pv_usi(&pv));
}

/// 正解手順 (5 手) は駒余りで終わるが、2 手目に別の応手を選ぶと 3 手で駒余りなしに詰む (変長駒余りの候補)
#[test]
fn leftover_variations_find_shorter_clean_lines() {
    let sfen = "9/5k3/6Ps1/6G2/9/9/9/9/8K b 2G 1";
    let mut pos = position(sfen);
    pos.clear_checkers_without_king();
    let attacker = pos.side_to_move();
    assert_eq!(ref_len(Rule::Standard, &mut pos, 5), Some(5));
    assert!(!ref_clean(Rule::Standard, &mut pos, 5, true, attacker));
    for mode in MateMode::ALL {
        let stop = AtomicBool::new(false);
        let limits = MateLimits {
            nodes: 2_000_000,
            time_ms: 0,
        };
        let mut solver = DfpnSolver::with_mode(16, mode);
        solver.set_shortest(Some(ShortestMode::Tsume));
        let mut pos = position(sfen);
        let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
            panic!("{mode:?}");
        };
        assert_eq!(pv.len(), 5, "{mode:?}: {}", pv_usi(&pv));
        let leftover_pv = pv.clone();
        let check = solver.leftover_variations(&mut pos, &pv, &limits, 100_000, &stop);
        assert!(check.complete && check.unchecked == 0, "{mode:?}: {check:?}");
        let first = check.variations.clone();
        assert!(!check.variations.is_empty(), "{mode:?}: {}", pv_usi(&pv));
        for v in &check.variations {
            assert_eq!((v.ply, v.len), (1, 3), "{mode:?}: {v:?}");
            let mut line = position(sfen);
            line.clear_checkers_without_king();
            line.do_move_with_missing_kings(pv[0]);
            assert!(!ref_is_futile(Rule::Standard, &mut line, v.reply, 4), "{mode:?}: {v:?}");
            assert_ne!(v.reply, pv[1], "{mode:?}");
            line.do_move_with_missing_kings(v.reply);
            assert_eq!(ref_len(Rule::Standard, &mut line, 1), Some(1), "{mode:?}: {v:?}");
            assert!(ref_clean(Rule::Standard, &mut line, 1, true, attacker), "{mode:?}: {v:?}");
        }
        // 駒余りなしで終わる手順には候補を探さない
        let mut clean = position("4k4/9/4P4/9/9/9/9/9/9 b G 1");
        let MateResult::Mate(pv) = solver.solve(&mut clean, &limits, &stop, |_| {}) else {
            panic!("{mode:?}");
        };
        let check = solver.leftover_variations(&mut clean, &pv, &limits, 100_000, &stop);
        assert!(check.complete && check.variations.is_empty(), "{mode:?}: {check:?}");
        // 別の局面を解いた後でも (置換表を作り直して) 同じ候補を返す
        let mut pos = position(sfen);
        let again = solver.leftover_variations(&mut pos, &leftover_pv, &limits, 100_000, &stop);
        assert_eq!(again.variations, first, "{mode:?}");
        assert!(again.complete, "{mode:?}");
        // 全体の制限で打ち切ったら、途中までの結果として返す
        let tight = MateLimits {
            nodes: 1,
            time_ms: 0,
        };
        let mut pos = position(sfen);
        let solved_nodes = solver.nodes();
        let check = solver.leftover_variations(&mut pos, &leftover_pv, &tight, 0, &stop);
        assert_eq!(solver.nodes(), solved_nodes, "{mode:?}");
        assert!(!check.complete, "{mode:?}: {check:?}");
        assert_eq!(pos.to_sfen(), position(sfen).to_sfen(), "{mode:?}: 局面を戻す");
    }
}

/// Tsume は最短の手順を返す前に、推定した手順とその手数以内で詰む証明を順に知らせる。どちらも詰み手順で、
/// 最短の手順はそれより長くない
#[test]
fn tsume_mode_reports_lines_before_shortest() {
    // 攻め方の玉が無い局面も同じ経路で知らせる
    for (sfen, mode) in [
        "9/5k3/6Ps1/6G2/9/9/9/9/8K b 2G 1",
        "9/5k3/6Ps1/6G2/9/9/9/9/9 b 2G 1",
    ]
    .into_iter()
    .flat_map(|sfen| MateMode::ALL.map(|mode| (sfen, mode)))
    {
        let stop = AtomicBool::new(false);
        let limits = MateLimits {
            nodes: 2_000_000,
            time_ms: 0,
        };
        let mut solver = DfpnSolver::with_mode(16, mode);
        solver.set_shortest(Some(ShortestMode::Tsume));
        let mut pos = position(sfen);
        let mut lines = Vec::new();
        let result = solver.solve_with_lines(
            &mut pos,
            &limits,
            &stop,
            |_| {},
            |line| lines.push((line.kind, line.pv.to_vec(), line.at.nodes)),
        );
        let MateResult::Mate(pv) = result else {
            panic!("{mode:?}");
        };
        let kinds: Vec<_> = lines.iter().map(|(k, ..)| *k).collect();
        assert_eq!(kinds, [MateLineKind::Estimated, MateLineKind::Bounded], "{mode:?}");
        let proven = solver.proven_at().expect("詰みを証明している").nodes;
        let at = [proven, lines[0].2, lines[1].2, solver.nodes()];
        assert!(proven > 0 && at.is_sorted(), "{mode:?} {at:?}");
        for (kind, line, _) in &lines {
            assert!(
                check_mate_pv_by_rules(&pos, line, true),
                "{sfen} {mode:?} {kind:?}: {}",
                pv_usi(line)
            );
            assert!(pv.len() <= line.len(), "{mode:?} {kind:?}: {}", pv_usi(line));
        }

        solver.set_shortest(Some(ShortestMode::All));
        let mut called = false;
        solver.solve_with_lines(&mut pos, &limits, &stop, |_| {}, |_| called = true);
        assert!(!called, "{mode:?}");
    }
}

/// 探索深さの上限で打ち切った読みに頼った手順は、最短の結果として返さず、根から詰む手順として知らせる。
/// 2 局面目は歩の合駒がどれも無駄合いで 1 手詰めだが、無駄合いの判定が深さで打ち切られると 3 手以上に見える
#[test]
fn depth_limited_shortening_is_not_reported_as_shortest() {
    use super::search::{
        Budget, MAX_DEPTH, NO_LEN_LIMIT, NodeArgs, Scratch, Searcher, ShortestTables,
    };
    use super::table::MateTable;
    use crate::time::Instant;

    let mut withheld = 0;
    for (sfen, shortest, expected) in [
        ("9/5k3/6Ps1/6G2/9/9/9/9/8K b 2G 1", ShortestMode::All, 5),
        ("9/5k3/6Ps1/6G2/9/9/9/9/8K b 2G 1", ShortestMode::Tsume, 5),
        ("8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1", ShortestMode::All, 5),
        ("8k/6S2/7G1/9/9/9/9/9/R3K4 b 2p 1", ShortestMode::Tsume, 1),
    ] {
        // `None` は深さの上限を下げない
        for depth_limit in (1..16).map(Some).chain([None]) {
            let mut pos = position(sfen);
            let attacker = pos.side_to_move();
            let stop = AtomicBool::new(false);
            let mut progress = |_| {};
            let budget = Budget {
                stop: &stop,
                halt: None,
                cancel: None,
                shared_nodes: None,
                node_limit: 2_000_000,
                time_limit_ms: 0,
                start: Instant::now(),
                progress: &mut progress,
            };
            let table = MateTable::new(16, true);
            let tables = ShortestTables::new();
            let mut scratch = Scratch::new();
            let mut searcher = Searcher::<_, true>::new(&table, &mut scratch, attacker, budget);
            let judged = searcher
                .search(&mut pos, NodeArgs::unbounded(0, true, NO_LEN_LIMIT), &mut 0)
                .unwrap();
            assert!(judged.is_proven(), "{sfen}");
            let mut bounded = Vec::new();
            // 根の上限は MAX_DEPTH から入れ子の呼び出しの 3 手分を引いた値
            let lowered = depth_limit.map_or(0, |limit| MAX_DEPTH - 3 - limit);
            let pv = searcher
                .below_plies(lowered, |s| {
                    shortest::shortest_pv(s, &mut pos, &tables, shortest, &mut |kind, pv, _| {
                        if kind == MateLineKind::Bounded {
                            bounded.push(pv.to_vec());
                        }
                    })
                })
                .unwrap();
            let label = format!("{sfen} {shortest:?} depth_limit={depth_limit:?}");
            if depth_limit.is_none() {
                assert!(pv.is_some(), "{label}");
            }
            if let Some(pv) = &pv {
                assert_eq!(pv.len(), expected, "{label}: {}", pv_usi(pv));
            } else if let Some(line) = bounded.last() {
                withheld += 1;
                assert!(line.len() >= expected, "{label}: {}", pv_usi(line));
                assert!(
                    check_mate_pv_by_rules(&pos, line, shortest == ShortestMode::Tsume),
                    "{label}: {}",
                    pv_usi(line)
                );
            }
        }
    }
    assert!(withheld > 0, "深さで打ち切って手順だけを知らせる場合を通っていない");
}

fn with_tsume_searcher<S: MateState<Mv = Move>, R>(
    rule: Rule,
    attacker: Color,
    tables: &ShortestTables,
    f: impl FnOnce(&mut Searcher<'_, S, true>) -> R,
) -> R {
    with_limited_tsume_searcher(rule, attacker, tables, 5_000_000, f)
}

fn with_limited_tsume_searcher<S: MateState<Mv = Move>, R>(
    rule: Rule,
    attacker: Color,
    tables: &ShortestTables,
    node_limit: u64,
    f: impl FnOnce(&mut Searcher<'_, S, true>) -> R,
) -> R {
    let table = MateTable::new(1, true);
    let mut scratch = Scratch::new();
    let stop = AtomicBool::new(false);
    let mut quiet = |_| {};
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit,
        time_limit_ms: 0,
        start: Instant::now(),
        progress: &mut quiet,
    };
    let mut searcher = Searcher::new(&table, &mut scratch, attacker, budget);
    configure(&mut searcher, MateMode::Power);
    searcher.count_recapturable_as_futile(rule == Rule::RecapturableFutile);
    searcher.enable_shortest(true, tables);
    f(&mut searcher)
}

/// 乱択局面から進めた局面に正しい下界と誤った下界を仮説として置き、全件を確かめられたら、無駄合いを
/// 数えない正解役でも全件が正しい
#[test]
fn verified_hypotheses_agree_with_the_reference() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0101);
    let (mut held, mut refuted, mut drops) = (0, 0, 0);
    let tables = ShortestTables::new();
    let mut tested = 0;
    while tested < 600 {
        let pos = match tested % 3 {
            0 => random_tsume_position(&mut rng),
            1 => random_kingless_position(&mut rng),
            _ => random_interposition_position(&mut rng),
        };
        let Some(mut pos) = pos else { continue };
        pos.clear_checkers_without_king();
        // 根ごとに定義を替え、同じ表で前の定義の値が残らないことも確かめる
        let rule = RULES[tested / 3 % 2];
        tested += 1;
        let attacker = pos.side_to_move();
        let root = pos.to_sfen();
        // 根から進めた (手数, 下界, 手順) の仮説
        let mut hypotheses: Vec<(Vec<Move>, u16)> = Vec::new();
        for _ in 0..rng.random_range(1..=6) {
            let mut line = Vec::new();
            for ply in 0..rng.random_range(0..=3) {
                let moves = if ply % 2 == 0 {
                    checks_by_rules(&mut pos)
                } else {
                    legal_moves_by_rules(&mut pos)
                };
                if moves.is_empty() {
                    break;
                }
                let mv = moves[rng.random_range(0..moves.len())];
                pos.do_move_with_missing_kings(mv);
                line.push(mv);
            }
            let bound = if line.len() % 2 == 0 {
                [1, 3][rng.random_range(0..2)]
            } else {
                [0, 2, 4][rng.random_range(0..3)]
            };
            let mated = |pos: &mut Position, bound| {
                if line.len() % 2 == 0 {
                    ref_mate(rule, pos, bound)
                } else {
                    ref_defense(rule, pos, bound)
                }
            };
            // 詰みは少ないので、誤った下界はすべて、正しい下界は半分を残す
            let keep = mated(&mut pos, bound) || rng.random_range(0..2) == 0;
            for &mv in line.iter().rev() {
                pos.undo_move(mv);
            }
            if keep {
                hypotheses.push((line, bound as u16));
            }
        }
        let all_true = hypotheses.iter().all(|(line, bound)| {
            for &mv in line {
                pos.do_move_with_missing_kings(mv);
            }
            let mated = if line.len() % 2 == 0 {
                ref_mate(rule, &mut pos, u32::from(*bound))
            } else {
                drops += usize::from(legal_moves_by_rules(&mut pos).iter().any(|m| m.is_drop()));
                ref_defense(rule, &mut pos, u32::from(*bound))
            };
            for &mv in line.iter().rev() {
                pos.undo_move(mv);
            }
            !mated
        });
        let mut root = position(&root);
        let verified = if root.pieces(attacker, PieceType::King).is_empty() {
            verify_all(rule, &mut NoAttackerKing::new(root), &tables, attacker, &hypotheses)
        } else {
            verify_all(rule, &mut root, &tables, attacker, &hypotheses)
        };
        assert_eq!(verified, all_true, "{} {rule:?} {hypotheses:?}", pos.to_sfen());
        if verified {
            held += 1;
        } else {
            refuted += 1;
        }
    }
    assert!(held > 200 && refuted > 20 && drops > 20, "{held} {refuted} {drops}");
}

/// すべての仮説を置いてから 1 件ずつ読み、すべて確かめられたか
fn verify_all<S: MateState<Mv = Move>>(
    rule: Rule,
    st: &mut S,
    tables: &ShortestTables,
    attacker: Color,
    hypotheses: &[(Vec<Move>, u16)],
) -> bool {
    with_tsume_searcher(rule, attacker, tables, |searcher| {
        let mut at_each = |f: &mut dyn FnMut(&mut S, bool, u16)| {
            for (line, bound) in hypotheses {
                for &mv in line {
                    st.do_move(mv);
                }
                f(st, line.len() % 2 == 0, *bound);
                for &mv in line.iter().rev() {
                    st.undo_move(mv);
                }
            }
        };
        tables.begin_hypotheses();
        at_each(&mut |st, _, bound| assert!(tables.pin(searcher.position_key(st), bound)));
        let mut verified = true;
        at_each(&mut |st, or_node, bound| {
            let args = NodeArgs::unbounded(0, or_node, bound);
            let r = searcher.search(st, args, &mut 0).unwrap();
            verified &= r.is_disproven() && !r.depth_limited;
        });
        verified
    })
}

/// 最短でない詰み手順の仮説は崩れ、崩れた後の表から正しい最短の手数が求まる
#[test]
fn hypotheses_from_a_longer_line_are_discarded() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0102);
    let tables = ShortestTables::new();
    let mut discarded = 0;
    for _ in 0..6_000 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        // 不詰の局面を解くと時間がかかるので、先に正解役で短手数の詰みがある局面だけに絞る。
        let Some(len) = ref_len(Rule::Standard, &mut pos, 5) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let mut solver = DfpnSolver::new(1);
        let limits = MateLimits {
            nodes: 100_000,
            time_ms: 0,
        };
        let stop = AtomicBool::new(false);
        let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
            continue;
        };
        if pv.len() <= len as usize {
            continue;
        }
        let attacker = pos.side_to_move();
        with_tsume_searcher(Rule::Standard, attacker, &tables, |searcher| {
            let key = searcher.position_key(&pos);
            let args = NodeArgs::unbounded(0, true, pv.len() as u16);
            assert!(searcher.search(&mut pos, args, &mut 0).unwrap().is_proven());
            let before = tables.mate_len(key);
            assert!(
                !shortest::disprove_by_hypotheses(searcher, &mut pos, &tables, &pv).unwrap(),
                "{sfen}: 詰み手数 {len} に対し {}",
                pv_usi(&pv)
            );
            assert_eq!(tables.pinned(key), None);
            assert!(tables.mate_len(key).is_none() || tables.mate_len(key) == before);
            let shortest = shortest::descend(searcher, &mut pos, pv.len() as u16).unwrap();
            assert_eq!((u32::from(shortest.len), shortest.exact), (len, true), "{sfen}");
        });
        assert_eq!(pos.to_sfen(), sfen);
        discarded += 1;
    }
    assert!(discarded > 20, "{discarded}");
}

/// 最短手順モードで解き、解く途中で仮説の全件を確かめた回数、崩れて捨てた回数、上限に達して捨てた回数を添えて返す
fn solve_counting_hypotheses(
    solver: &mut DfpnSolver,
    pos: &mut Position,
    nodes: u64,
) -> (MateResult, (usize, usize, usize)) {
    shortest::HYPOTHESIS_OUTCOMES.set((0, 0, 0));
    solver.set_shortest(Some(ShortestMode::Tsume));
    let stop = AtomicBool::new(false);
    let result = solver.solve(pos, &MateLimits { nodes, time_ms: 0 }, &stop, |_| {});
    (result, shortest::HYPOTHESIS_OUTCOMES.get())
}

/// 解く途中で仮説の全件を確かめても、仮説が崩れて捨てても、正解役と同じ手数を返す
#[test]
fn solver_matches_reference_through_hypotheses() {
    // 推定した手順に最短でない所があり、仮説が崩れる局面
    let mut sfens: Vec<String> = [
        "k8/9/+r8/R8/9/9/9/9/5K3 b L 1",
        "9/6k2/8+r/6N1R/8B/9/9/9/2K6 b 2G 1",
        "6K1S/4g3+b/9/9/9/9/9/9/9 w SPb 1",
        "8G/9/1k7/9/1BG+R5/2R+L5/9/9/9 b Lsp 1",
        "9/3k5/5R3/5R3/9/9/9/9/9 b B 1",
        "k8/9/l8/+R8/9/9/9/9/7K1 b R 1",
        "9/9/2k6/3R5/9/+B8/9/9/1K7 b G 1",
        "k8/9/+b1+R6/9/9/9/9/9/4K4 b R 1",
        "7KR/8+n/6+psg/9/9/9/9/9/9 w SPb 1",
        "8+R/9/k8/9/9/2R6/9/9/9 b Gp 1",
        "8+R/4k4/9/5R3/9/9/9/9/9 b S2p 1",
        "1k7/9/1s7/1+R7/9/9/9/9/8K b R 1",
        "9/6k2/9/5+R3/4+N4/9/9/9/3K5 b R 1",
        "9/1k7/1+b1R5/G8/9/9/9/9/K8 b B 1",
        "9/9/2k1B4/9/3R5/+P1+p6/9/9/6K2 b R 1",
        "9/2Bk5/9/3N+S4/3+R5/9/9/9/3K5 b LP 1",
    ]
    .map(str::to_string)
    .to_vec();
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0103);
    while sfens.len() < 600 {
        let pos = if sfens.len().is_multiple_of(2) {
            random_tsume_position(&mut rng)
        } else {
            random_kingless_position(&mut rng)
        };
        sfens.extend(pos.map(|pos| pos.to_sfen()));
    }
    let mut solver = DfpnSolver::with_mode(16, MateMode::Power);
    // 正解役と照合した局面だけを数える
    let (mut held, mut refuted) = (0, 0);
    for (sfen, rule) in sfens.iter().flat_map(|sfen| RULES.map(|rule| (sfen, rule))) {
        solver.set_recapturable_futile(rule == Rule::RecapturableFutile);
        let mut pos = position(sfen);
        pos.clear_checkers_without_king();
        let (result, outcomes) = solve_counting_hypotheses(&mut solver, &mut pos, 20_000);
        if outcomes == (0, 0, 0) {
            continue;
        }
        let MateResult::Mate(pv) = result else {
            assert_eq!(result, MateResult::Unknown, "{sfen} {rule:?}");
            continue;
        };
        assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {rule:?}: {}", pv_usi(&pv));
        let Some(len) = ref_len(rule, &mut pos, 5) else {
            assert!(pv.len() > 5, "{sfen} {rule:?}: {}", pv_usi(&pv));
            continue;
        };
        assert_eq!(pv.len() as u32, len, "{sfen} {rule:?}: {}", pv_usi(&pv));
        held += outcomes.0;
        refuted += outcomes.1;
    }
    assert!(held >= 10 && refuted >= 10, "{held} {refuted}");
}

/// 仮説を複数スレッドで確かめても、崩れて捨てても、1 スレッドと同じ手数を返す
#[test]
fn hypotheses_with_threads_match_single_thread() {
    // ノード数の上限は 1 スレッドにつき 1024 ノードごとにしか見ないので、根の試行が予算で止まるだけの大きさが要る
    let sfens = [
        "6+s1K/9/9/9/9/9/9/9/9 w SPb 1",
        "8+r/9/2+L1K4/9/2r6/5sb2/9/9/9 w 2Psn 1",
        "8+b/3K5/9/4n4/5r3/9/9/9/9 w r 1",
        "9/9/6rk1/8R/8B/8+L/9/9/9 b B 1",
        "5k2S/9/7+R1/9/9/9/9/9/9 b SNl 1",
        "9/9/6k1+N/4+P4/8+R/8R/9/9/1K7 b L 1",
        "6k2/9/8+R/9/9/9/9/9/7K1 b SN 1",
    ];
    let mut single = DfpnSolver::with_mode(16, MateMode::Power);
    let mut parallel = DfpnSolver::with_mode(16, MateMode::Power);
    parallel.set_threads(4);
    parallel.parallel_from_the_start();
    let lens = sfens.map(|sfen| {
        let mut pos = position(sfen);
        let (result, _) = solve_counting_hypotheses(&mut single, &mut pos, 0);
        let MateResult::Mate(pv) = result else {
            panic!("{sfen}: {result:?}");
        };
        let len = pv.len() as u32;
        assert_eq!(ref_len(Rule::Standard, &mut pos, 3), (len <= 3).then_some(len), "{sfen}");
        len
    });
    let (mut held, mut refuted) = (0, 0);
    // どの局面でこの段に入るかはスレッドの進み方で変わるので、両方を通るまで繰り返す
    for _ in 0..10 {
        for (sfen, len) in sfens.into_iter().zip(lens) {
            let mut pos = position(sfen);
            let (result, outcomes) = solve_counting_hypotheses(&mut parallel, &mut pos, 0);
            let MateResult::Mate(pv) = result else {
                panic!("{sfen}: {result:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen}: {}", pv_usi(&pv));
            assert_eq!(pv.len() as u32, len, "{sfen}: {}", pv_usi(&pv));
            held += outcomes.0;
            refuted += outcomes.1;
        }
        if held > 0 && refuted > 0 {
            return;
        }
    }
    panic!("この段を通っていない: 確かめた {held} 崩れた {refuted}");
}

/// 仮説を確かめる途中で上限に達するか探索全体の制限で止まれば、仮説を捨て、局面を根に戻す
#[test]
fn hypotheses_are_discarded_when_verification_is_cut_short() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5807_0104);
    let tables = ShortestTables::new();
    let mut solver = DfpnSolver::new(1);
    let (mut held, mut aborted, mut exhausted) = (0, 0, 0);
    for _ in 0..20_000 {
        if held >= 10 && aborted >= 10 && exhausted >= 10 {
            return;
        }
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let (MateResult::Mate(pv), _) = solve_counting_hypotheses(&mut solver, &mut pos, 20_000)
        else {
            continue;
        };
        if pv.len() < 3 {
            continue;
        }
        let sfen = pos.to_sfen();
        let attacker = pos.side_to_move();
        let prove = |searcher: &mut Searcher<'_, Position, true>, pos: &mut Position| {
            let args = NodeArgs::unbounded(0, true, pv.len() as u16);
            assert!(searcher.search(pos, args, &mut 0).unwrap().is_proven());
        };
        with_tsume_searcher(Rule::Standard, attacker, &tables, |searcher| {
            let key = searcher.position_key(&pos);
            let args = NodeArgs::unbounded(0, true, pv.len() as u16);
            searcher.within(1, |s| s.search(&mut pos, args, &mut 0)).unwrap();
            let entry = searcher.nodes();
            shortest::HYPOTHESIS_OUTCOMES.set((0, 0, 0));
            if !shortest::disprove_by_hypotheses(searcher, &mut pos, &tables, &pv).unwrap() {
                assert_eq!(tables.pinned(key), None);
                exhausted += shortest::HYPOTHESIS_OUTCOMES.get().2;
            }
            assert!(entry > 0 && searcher.nodes() <= 5 * entry + 1, "{sfen}");
        });
        assert_eq!(pos.to_sfen(), sfen);
        let (proven_nodes, nodes) =
            with_tsume_searcher(Rule::Standard, attacker, &tables, |searcher| {
                let key = searcher.position_key(&pos);
                // まだ何も読んでいなければ、使えるノード数が無い
                assert!(
                    !shortest::disprove_by_hypotheses(searcher, &mut pos, &tables, &pv).unwrap()
                );
                assert_eq!((tables.pinned(key), searcher.nodes()), (None, 0));
                prove(searcher, &mut pos);
                let proven_nodes = searcher.nodes();
                if shortest::disprove_by_hypotheses(searcher, &mut pos, &tables, &pv).unwrap() {
                    assert_eq!(tables.pinned(key), Some(pv.len() as u16 - 2));
                    held += 1;
                }
                (proven_nodes, searcher.nodes())
            });
        assert_eq!(pos.to_sfen(), sfen);
        if nodes <= proven_nodes + 1 {
            continue;
        }
        let limit = proven_nodes + (nodes - proven_nodes) / 2;
        with_limited_tsume_searcher(Rule::Standard, attacker, &tables, limit, |searcher| {
            prove(searcher, &mut pos);
            let result = shortest::disprove_by_hypotheses(searcher, &mut pos, &tables, &pv);
            assert!(result.is_err(), "{sfen}");
            assert_eq!(tables.pinned(searcher.position_key(&pos)), None);
        });
        assert_eq!(pos.to_sfen(), sfen);
        aborted += 1;
    }
    panic!("確かめた {held} 止まった {aborted} 上限に達した {exhausted}");
}

/// 飛び駒の王手に合駒を打て、玉の隣の合駒は取り返せることが多い乱択局面 (攻め方 = 先手、攻め方の玉なし)
fn random_interposition_position(rng: &mut Xoshiro256PlusPlus) -> Option<Position> {
    const NEAR: [&str; 12] = [
        "P", "S", "G", "+P", "+N", "+B", "R", "N", "p", "s", "g", "n",
    ];
    const SLIDERS: [&str; 5] = ["R", "+R", "B", "+B", "L"];
    const HANDS: [&str; 10] = ["G", "S", "2G", "GS", "GN", "R", "RG", "BG", "GP", "2S"];
    const DEFENDER_HANDS: [&str; 6] = ["p", "l", "n", "s", "g", "2p"];
    let mut board = vec![vec![String::new(); 9]; 9];
    let (kf, kr) = (rng.random_range(0..9usize), rng.random_range(0..3usize));
    board[kr][kf] = "k".to_string();
    let mut put = |r: i32, f: i32, piece: &str| {
        if (0..9).contains(&r) && (0..9).contains(&f) && board[r as usize][f as usize].is_empty() {
            board[r as usize][f as usize] = piece.to_string();
        }
    };
    for _ in 0..rng.random_range(1..=2) {
        put(
            rng.random_range(0..9),
            rng.random_range(0..9),
            SLIDERS[rng.random_range(0..SLIDERS.len())],
        );
    }
    for _ in 0..rng.random_range(1..=4) {
        put(
            kr as i32 + rng.random_range(-1..=3),
            kf as i32 + rng.random_range(-2..=2),
            NEAR[rng.random_range(0..NEAR.len())],
        );
    }
    let sfen = format!(
        "{} b {}{} 1",
        board_sfen(&board),
        HANDS[rng.random_range(0..HANDS.len())],
        DEFENDER_HANDS[rng.random_range(0..DEFENDER_HANDS.len())]
    );
    let mut pos = Position::new();
    pos.set_sfen(&sfen).ok()?;
    let king = pos.king_square(Color::White);
    if !pos.attackers_to_c(king, Color::Black).is_empty() || has_illegal_pieces(&pos) {
        return None;
    }
    pos.clear_checkers_without_king();
    Some(pos)
}

/// 受け方が取り返せる合駒の扱いで最短の手数が変わる局面 (SFEN, 既定の手数, 無駄合いになりうる定義での手数)
const LENGTH_DEPENDS_ON_RULE: [(&str, u32, u32); 3] = [
    ("9/8k/9/6+R2/9/9/9/3R5/9 b GNg 1", 5, 3),
    ("7R1/5k3/9/9/3+P1+P+B2/9/1+R7/9/9 b GPn 1", 5, 3),
    ("3s1k3/9/4P4/6+P2/9/9/9/9/3R5 b GNg 1", 5, 3),
];

#[test]
fn recapturable_futile_rule_shortens_mates_as_the_reference() {
    for (sfen, standard, futile) in LENGTH_DEPENDS_ON_RULE {
        assert_matches_reference_by_rule(Rule::Standard, sfen, standard);
        assert_matches_reference_by_rule(Rule::RecapturableFutile, sfen, futile);
    }
    // 取り返されて詰みが長くなる合駒 (7 手詰) と、唯一の応手になる取り返せる合駒 (9 手詰。無駄合いにすると
    // 手順が作れない) は、どちらの定義でも有効な合駒
    for (sfen, len) in [
        ("ll1S1gBs1/2sR3p1/8l/1p4k1p/P2N2p2/2P4K1/1P1P+n4/6G2/1r6L b BGSPg2n9p 1", 7),
        ("8k/7pp/9/6P2/5B3/9/9/9/9 b RGNg 1", 9),
        ("8k/7pp/9/9/5B3/9/9/9/9 b RGNl 1", 9),
    ] {
        for mode in MateMode::ALL {
            let mut pos = position(sfen);
            let result = solve_by_rule(
                Rule::RecapturableFutile,
                &mut pos,
                mode,
                ShortestMode::Tsume,
                5_000_000,
            );
            let MateResult::Mate(pv) = result else {
                panic!("{sfen} {mode:?}: {result:?}");
            };
            assert!(check_mate_pv_by_rules(&pos, &pv, true), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pv.len(), len, "{sfen} {mode:?}: {}", pv_usi(&pv));
        }
    }
}

/// 複数スレッドで解いても、どちらの無駄合いの定義でも 1 スレッドと同じ手数になる
#[test]
fn futile_rules_with_threads_match_single_thread() {
    let limits = MateLimits::default();
    let stop = AtomicBool::new(false);
    for (sfen, standard, futile) in LENGTH_DEPENDS_ON_RULE {
        for (rule, len) in RULES.into_iter().zip([standard, futile]) {
            for shortest in [ShortestMode::Tsume, ShortestMode::Estimate] {
                for mode in MateMode::ALL {
                    let label = format!("{sfen} {rule:?} {shortest:?} {mode:?}");
                    let mut pos = position(sfen);
                    let single = solve_by_rule(rule, &mut pos, mode, shortest, 0);
                    let mut solver = DfpnSolver::with_mode(16, mode);
                    solver.set_shortest(Some(shortest));
                    solver.set_recapturable_futile(rule == Rule::RecapturableFutile);
                    solver.set_threads(4);
                    solver.parallel_from_the_start();
                    let parallel = solver.solve(&mut pos, &limits, &stop, |_| {});
                    let (MateResult::Mate(single), MateResult::Mate(pv)) = (single, parallel)
                    else {
                        panic!("{label}");
                    };
                    assert!(check_mate_pv_by_rules(&pos, &pv, true), "{label}: {}", pv_usi(&pv));
                    assert_eq!(pv.len(), single.len(), "{label}: {}", pv_usi(&pv));
                    assert_eq!(pv.len() as u32, len, "{label}: {}", pv_usi(&pv));
                }
            }
        }
    }
}

/// 変長駒余りの候補も、手順を求めたときと同じ無駄合いの定義で選ぶ。初手 ▲2五竜への△2二銀は短く駒余りなしで
/// 詰むが、取り返せる合駒も無駄合いになりうる定義では無駄合いなので候補にならない
#[test]
fn leftover_variations_follow_the_futile_rule() {
    let sfen = "7k1/5R3/9/3L1bN2/3+R5/9/9/9/9 b s 1";
    let mut line = position(sfen);
    line.clear_checkers_without_king();
    let [checking, drop] = ["6e2e", "S*2b"].map(|usi| {
        let mv = legal_moves_by_rules(&mut line).into_iter().find(|m| m.to_usi() == usi).unwrap();
        line.do_move_with_missing_kings(mv);
        mv
    });
    let rule = Rule::RecapturableFutile;
    assert_eq!(ref_len(rule, &mut line, 3), Some(3));
    assert!(ref_clean(rule, &mut line, 3, true, Color::Black));
    line.undo_move(drop);
    assert!(ref_is_futile(rule, &mut line, drop, 6));
    assert!(!ref_is_futile(Rule::Standard, &mut line, drop, 6));

    let limits = MateLimits::default();
    let stop = AtomicBool::new(false);
    for mode in MateMode::ALL {
        let mut solver = DfpnSolver::with_mode(16, mode);
        solver.set_shortest(Some(ShortestMode::Tsume));
        solver.set_recapturable_futile(true);
        let mut pos = position(sfen);
        let MateResult::Mate(pv) = solver.solve(&mut pos, &limits, &stop, |_| {}) else {
            panic!("{mode:?}");
        };
        assert_eq!((pv.len(), pv[0]), (7, checking), "{mode:?}: {}", pv_usi(&pv));
        assert!(!ends_clean(&pos, &pv), "{mode:?}: {}", pv_usi(&pv));
        // 正解手順は複数あり、複数スレッドで解くと変わりうるので、1 スレッドで求めた手順で候補を探す
        for threads in [1, 4] {
            solver.set_threads(threads);
            solver.parallel_from_the_start();
            let check = solver.leftover_variations(&mut pos, &pv, &limits, 0, &stop);
            assert!(check.complete && check.unchecked == 0, "{mode:?} {threads}: {check:?}");
            assert!(check.variations.is_empty(), "{mode:?} {threads}: {check:?}");
        }
    }
}

/// 同じソルバーで無駄合いの定義を替えながら解いても、新しいソルバーで解いたときと手順もノード数も同じ
/// (前の定義で覚えた無駄合い・詰み手数・下界を使わない)
#[test]
fn switching_the_futile_rule_matches_a_fresh_solver() {
    let limits = MateLimits::default();
    let stop = AtomicBool::new(false);
    for shortest in [ShortestMode::Tsume, ShortestMode::Estimate] {
        let mut reused = DfpnSolver::new(16);
        reused.set_shortest(Some(shortest));
        for (sfen, ..) in LENGTH_DEPENDS_ON_RULE {
            for rule in RULES.into_iter().cycle().take(4) {
                let futile = rule == Rule::RecapturableFutile;
                let mut fresh = DfpnSolver::new(16);
                fresh.set_shortest(Some(shortest));
                fresh.set_recapturable_futile(futile);
                reused.set_recapturable_futile(futile);
                let mut pos = position(sfen);
                let expected = fresh.solve(&mut pos, &limits, &stop, |_| {});
                let actual = reused.solve(&mut pos, &limits, &stop, |_| {});
                let label = format!("{sfen} {shortest:?} {rule:?}");
                assert!(matches!(expected, MateResult::Mate(_)), "{label}");
                assert_eq!(actual, expected, "{label}");
                assert_eq!(reused.nodes(), fresh.nodes(), "{label}");
            }
        }
    }
}

/// 合駒を打てる乱択局面で、両方の定義の手順が正解役と一致するか確かめ、定義で手数の変わった局面の数を返す。
/// 総当たりは重いので、ノード数の上限までに詰みを返した局面だけを照合する
fn check_random_interpositions(seed: u64, count: usize) -> usize {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    let (mut tested, mut mates, mut changed) = (0, 0, 0);
    while tested < count {
        let Some(mut pos) = random_interposition_position(&mut rng) else {
            continue;
        };
        tested += 1;
        let sfen = pos.to_sfen();
        let attacker = pos.side_to_move();
        let mut lens = [None; 2];
        for (rule, solved) in RULES.into_iter().zip(&mut lens) {
            for (shortest, mode) in
                [ShortestMode::Tsume, ShortestMode::Estimate].into_iter().zip(MateMode::ALL)
            {
                let mut root = position(&sfen);
                let label = format!("{sfen} {rule:?} {shortest:?} {mode:?}");
                let MateResult::Mate(pv) = solve_by_rule(rule, &mut root, mode, shortest, 5_000)
                else {
                    continue;
                };
                assert!(check_mate_pv_by_rules(&root, &pv, true), "{label}: {}", pv_usi(&pv));
                let Some(len) = *solved.get_or_insert_with(|| ref_len(rule, &mut pos, 5)) else {
                    assert!(pv.len() > 5, "{label}: {}", pv_usi(&pv));
                    continue;
                };
                assert_eq!(pv.len() as u32, len, "{label}: {}", pv_usi(&pv));
                if shortest == ShortestMode::Tsume {
                    let clean = ref_clean(rule, &mut pos, len, true, attacker);
                    assert_eq!(ends_clean(&root, &pv), clean, "{label}: {}", pv_usi(&pv));
                    assert_pv_follows_definition(rule, &sfen, &pv);
                    mates += 1;
                }
            }
        }
        changed += usize::from(matches!(lens, [Some(a), Some(b)] if a != b));
    }
    assert!(mates >= count / 10, "詰みの局面が少なすぎる: {mates}");
    println!("照合した詰み {mates}、定義で手数の変わった局面 {changed}");
    changed
}

#[test]
fn futile_rules_match_the_reference_on_random_interpositions() {
    check_random_interpositions(0x5807_0201, 100);
}

/// 定義で手数の変わる局面は千局面に数局面なので、数を増やして確かめる (release で手動実行)
#[test]
#[ignore]
fn futile_rules_match_the_reference_on_many_random_interpositions() {
    let changed = check_random_interpositions(0x5807_0202, 5_000);
    assert!(changed >= 5, "定義で手数の変わった局面が少なすぎる: {changed}");
}
