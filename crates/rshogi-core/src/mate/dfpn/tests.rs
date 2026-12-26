//! df-pn のテスト
//!
//! - 既知の詰将棋 (cshogi の df-pn テストの局面) と、打ち歩詰め・不成・合駒・反復の局面
//! - 総当たりの AND/OR 探索 (短手数) を正解役にした乱択局面の突き合わせ
//! - 抽象的な AND/OR グラフでの GHI (経路依存の結果の誤再利用) と停滞の検査

use std::sync::atomic::AtomicBool;

use rand::{Rng, SeedableRng};
use rand_xoshiro::Xoshiro256PlusPlus;

use super::search::{Budget, MAX_DEPTH, Scratch, Searcher};
use super::state::{MateState, NoAttackerKing};
use super::table::{MateTable, TableKey};
use super::verify::{is_valid_mate_pv_by_rules, legal_moves_by_rules};
use super::*;
use crate::movegen::{MoveList, generate_legal_all};
use crate::position::Position;
use crate::time::Instant;
use crate::types::{Color, Hand, PieceType};

pub(super) fn position(sfen: &str) -> Position {
    let mut pos = Position::new();
    pos.set_sfen(sfen).unwrap_or_else(|e| panic!("{sfen}: {e:?}"));
    pos
}

/// 速さ優先と解く力優先の両方で解き、詰みと不詰が食い違わないことを確かめて、判定できた方を返す
fn solve_limited(pos: &mut Position, hash_mb: usize, nodes: u64) -> MateResult {
    let speed = solve_in_mode(pos, hash_mb, nodes, MateMode::Speed);
    let power = solve_in_mode(pos, hash_mb, nodes, MateMode::Power);
    assert!(
        !is_contradiction(&speed, &power),
        "{}: 速さ優先 {speed:?} / 解く力優先 {power:?}",
        pos.to_sfen()
    );
    if power == MateResult::Unknown {
        speed
    } else {
        power
    }
}

fn solve_in_mode(pos: &mut Position, hash_mb: usize, nodes: u64, mode: MateMode) -> MateResult {
    let stop = AtomicBool::new(false);
    let limits = MateLimits { nodes, time_ms: 0 };
    DfpnSolver::with_mode(hash_mb, mode).solve(pos, &limits, &stop, |_| {})
}

/// 一方が詰み、他方が不詰
fn is_contradiction(a: &MateResult, b: &MateResult) -> bool {
    matches!(
        (a, b),
        (MateResult::Mate(_), MateResult::NoMate) | (MateResult::NoMate, MateResult::Mate(_))
    )
}

pub(super) fn pv_usi(pv: &[Move]) -> String {
    pv.iter().map(|m| m.to_usi()).collect::<Vec<_>>().join(" ")
}

/// 既知の詰みをすべてのモードで解き、手順を検証する。`shortest` は最短の詰み手数 (不明なら 1)。
/// 返すのは解く力優先の手順。
fn assert_mate(sfen: &str, shortest: usize) -> Vec<Move> {
    let mut pos = position(sfen);
    let before = pos.to_sfen();
    let mut power_pv = Vec::new();
    for mode in MateMode::ALL {
        let pv = match solve_in_mode(&mut pos, 16, 5_000_000, mode) {
            MateResult::Mate(pv) => pv,
            other => panic!("{sfen} {mode:?}: {other:?}"),
        };
        assert!(is_valid_mate_pv(&mut pos, &pv), "{sfen} {mode:?}: {}", pv_usi(&pv));
        // 最短は保証しないが、最短手数より短い手順は誤り
        assert!(pv.len() >= shortest, "{sfen} {mode:?}: {}", pv_usi(&pv));
        assert_eq!(pos.to_sfen(), before, "局面が元に戻っていない");
        if mode == MateMode::Power {
            power_pv = pv;
        }
    }
    power_pv
}

/// 詰み手順の受け方の各局面で、手順に選ばれなかった応手もすべて詰むことを、
/// 置換表を持ち越さない別のソルバーで確かめる (手順 1 本の検証では受け方の逃れを見落とす)。
fn assert_all_replies_are_mated(sfen: &str, pv: &[Move]) {
    let mut pos = position(sfen);
    for (i, &mv) in pv.iter().enumerate() {
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        if i % 2 == 1 || i + 1 == pv.len() {
            continue;
        }
        // 受け方の手番: 手順の次の手 pv[i + 1] 以外の応手を調べる
        for reply in legal_moves(&pos) {
            if reply.raw() == pv[i + 1].raw() {
                continue;
            }
            let reply_gives_check = pos.gives_check(reply);
            pos.do_move(reply, reply_gives_check);
            let result = solve_limited(&mut pos, 16, 5_000_000);
            assert!(
                matches!(result, MateResult::Mate(_)),
                "{sfen}: {} の後の {} で逃れる ({result:?})",
                pv_usi(&pv[..=i]),
                reply.to_usi()
            );
            pos.undo_move(reply);
        }
    }
}

fn assert_no_mate(sfen: &str) {
    let mut pos = position(sfen);
    for mode in MateMode::ALL {
        let result = solve_in_mode(&mut pos, 16, 5_000_000, mode);
        assert_eq!(result, MateResult::NoMate, "{sfen} {mode:?}");
    }
}

// ---------------------------------------------------------------------------
// 総当たりの正解役
// ---------------------------------------------------------------------------

fn legal_moves(pos: &Position) -> Vec<Move> {
    let mut legal = MoveList::new();
    generate_legal_all(pos, &mut legal);
    legal.iter().copied().collect()
}

/// 攻め方の手 (合法な王手)。`allow_unpromote` が偽なら、同じ移動で成れる手がある不成を除く。
fn attack_moves(pos: &Position, allow_unpromote: bool) -> Vec<Move> {
    let checks: Vec<Move> = legal_moves(pos).into_iter().filter(|&m| pos.gives_check(m)).collect();
    if allow_unpromote {
        return checks;
    }
    let us = pos.side_to_move();
    let promotable = |m: Move| {
        !m.is_drop()
            && !m.is_promote()
            && pos.piece_on(m.from()).piece_type().can_promote()
            && crate::mate::can_promote(us, m.from(), m.to())
    };
    checks.into_iter().filter(|&m| !promotable(m)).collect()
}

/// `plies` 手以内 (奇数) に詰むか。打ち歩詰めの歩打ちは合法手生成が除外する。
/// 反復を経る詰みがあれば、反復を省いたより短い詰みもあるので、反復は考えなくてよい。
fn brute_mate(pos: &mut Position, plies: u32, allow_unpromote: bool) -> bool {
    if plies == 0 {
        return false;
    }
    for mv in attack_moves(pos, allow_unpromote) {
        pos.do_move(mv, true);
        let mated = brute_defense(pos, plies - 1, allow_unpromote);
        pos.undo_move(mv);
        if mated {
            return true;
        }
    }
    false
}

fn brute_defense(pos: &mut Position, plies: u32, allow_unpromote: bool) -> bool {
    let replies = legal_moves(pos);
    if replies.is_empty() {
        return true;
    }
    if plies == 0 {
        return false;
    }
    replies.into_iter().all(|mv| {
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        let mated = brute_mate(pos, plies - 1, allow_unpromote);
        pos.undo_move(mv);
        mated
    })
}

// ---------------------------------------------------------------------------
// 既知の局面
// ---------------------------------------------------------------------------

/// cshogi の df-pn テストの局面 (SFEN, 最短の詰み手数。最後の局面は最短が不明なので 1)
const KNOWN_TSUME: [(&str, usize); 6] = [
    ("+B+R5n1/5gk2/p1pps1gp1/4ppnsK/6pP1/1PPSP3L/PR1P1PP2/6S2/L2G1G3 w B2N2LP2p 1", 3),
    (
        "ln1g3+Rl/2sk1s+P2/2ppppb1p/p1b3p2/8P/P4P3/2PPP1P2/1+r2GS3/LN+p2KGNL w GN2Ps 36",
        7,
    ),
    (
        "ln6l/4g1G2/2s1pk3/3p1s2p/p1P4b1/2pPPbp1P/PP1S3K1/3g2RP1/4+r2NL w N2Pgsnl3p 98",
        9,
    ),
    (
        "ln5kl/2r6/p1ps2+N1p/4p1pg1/3l3p1/P1P1PPP1P/1P1P1G3/2GS2+n2/+b2K1s2L b RGS2Pbn2p 101",
        9,
    ),
    (
        "l6nl/3kPs3/5p2p/p1ppg2P1/7+r1/P1G3p1P/1pNbSP1GL/2+n1S1K2/L1r3P2 w BGS3Pn2p 110",
        11,
    ),
    ("8l/1R2S1kgr/3pp2p1/p2nlpp1p/5ns2/2+BPl3P/1PNK1PP2/1GGS2S2/5G1NL b B3P3p 1", 1),
];

/// 将棋図巧 第 1 番 (69 手詰め)
pub(super) const ZUKOU_001: &str =
    "1pG1B4/Gs+P6/pP7/n1ls5/3k5/nL4+r1b/1+p1p+R4/1S7/2N5K b SP2gn2l11p 1";

#[test]
fn solves_one_ply_mate() {
    // ▲5二金まで (5三の歩が金に紐を付ける)
    assert_mate("4k4/9/4P4/9/9/9/9/9/4K4 b G 1", 1);
}

#[test]
fn solves_known_tsume() {
    for (sfen, shortest) in KNOWN_TSUME {
        let pv = assert_mate(sfen, shortest);
        assert_all_replies_are_mated(sfen, &pv);
    }
}

fn solve_in_threads(pos: &mut Position, nodes: u64, mode: MateMode, threads: usize) -> MateResult {
    let stop = AtomicBool::new(false);
    let limits = MateLimits { nodes, time_ms: 0 };
    let mut solver = DfpnSolver::with_mode(16, mode);
    solver.set_threads(threads);
    solver.parallel_from_the_start();
    solver.solve(pos, &limits, &stop, |_| {})
}

#[test]
fn parallel_search_solves_known_tsume() {
    for (sfen, shortest) in KNOWN_TSUME {
        for mode in MateMode::ALL {
            let mut pos = position(sfen);
            let pv = match solve_in_threads(&mut pos, 5_000_000, mode, 4) {
                MateResult::Mate(pv) => pv,
                other => panic!("{sfen} {mode:?}: {other:?}"),
            };
            assert!(is_valid_mate_pv(&mut pos, &pv), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert!(pv.len() >= shortest, "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!(pos.to_sfen(), position(sfen).to_sfen(), "局面が元に戻っていない");
        }
    }
}

#[test]
fn parallel_search_agrees_with_brute_force_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x9A2A_11E1);
    let mut tested = 0;
    let mut mates = 0;
    while tested < 150 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let brute = brute_mate(&mut pos, 5, true);
        tested += 1;
        if !worth_solving(tested, brute) {
            continue;
        }
        let single = solve_in_mode(&mut pos, 16, 2_000_000, MateMode::Power);
        for mode in MateMode::ALL {
            let result = solve_in_threads(&mut pos, 2_000_000, mode, 3);
            assert!(
                !is_contradiction(&single, &result),
                "{sfen} {mode:?}: {single:?} / {result:?}"
            );
            match result {
                MateResult::Mate(pv) => {
                    assert!(is_valid_mate_pv(&mut pos, &pv), "{sfen} {mode:?}: {}", pv_usi(&pv));
                }
                _ => assert!(!brute, "{sfen} {mode:?}: 5 手以内に詰むのに {result:?}"),
            }
        }
        mates += usize::from(brute);
    }
    assert!(mates >= 5, "詰みの局面が少なすぎる: {mates}");
}

/// 補助スレッドの同点の選び方 (`set_tie_seed`) で 1 スレッドで解いても、総当たりと矛盾しない
#[test]
fn tie_seed_search_agrees_with_brute_force_on_random_positions() {
    fn solve_with_seed<const PIECES: bool>(
        pos: &mut Position,
        mode: MateMode,
        seed: u32,
    ) -> MateResult {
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
        let mut scratch = Scratch::new();
        let attacker = pos.side_to_move();
        let mut searcher = Searcher::<_, PIECES>::new(&table, &mut scratch, attacker, budget);
        configure(&mut searcher, mode);
        searcher.set_tie_seed(seed);
        match solve_with(&mut searcher, pos, true) {
            Some(SolveOutcome::Mate(pv)) => MateResult::Mate(pv),
            Some(SolveOutcome::NoMate) => MateResult::NoMate,
            None => MateResult::Unknown,
        }
    }
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x071E_5EED);
    let mut tested = 0;
    let mut mates = 0;
    while tested < 100 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let brute = brute_mate(&mut pos, 5, true);
        tested += 1;
        if !worth_solving(tested, brute) {
            continue;
        }
        for seed in [1, 2, 7] {
            for (mode, result) in [
                (MateMode::Speed, solve_with_seed::<false>(&mut pos, MateMode::Speed, seed)),
                (MateMode::Power, solve_with_seed::<true>(&mut pos, MateMode::Power, seed)),
            ] {
                match result {
                    MateResult::Mate(pv) => {
                        assert!(
                            is_valid_mate_pv(&mut pos, &pv),
                            "{sfen} {mode:?} {seed}: {}",
                            pv_usi(&pv)
                        );
                    }
                    other => {
                        assert!(!brute, "{sfen} {mode:?} {seed}: 5 手以内に詰むのに {other:?}")
                    }
                }
            }
        }
        mates += usize::from(brute);
    }
    assert!(mates >= 5, "詰みの局面が少なすぎる: {mates}");
}

#[test]
fn pawn_drop_mate_is_not_a_mate() {
    // ▲1二歩は打ち歩詰め (2三金が紐、2一は3二銀が利く)。他に詰みは無い。
    let sfen = "8k/6S2/7G1/9/9/9/9/9/K8 b P 1";
    let mut pos = position(sfen);
    assert!(!brute_mate(&mut pos, 5, true), "総当たりで詰みがある: {sfen}");
    assert_no_mate(sfen);
    // 持駒が金なら ▲1二金で詰む
    assert_mate("8k/6S2/7G1/9/9/9/9/9/K8 b G 1", 1);
}

#[test]
fn no_check_means_no_mate() {
    assert_no_mate("4k4/9/9/9/9/9/9/9/4K4 b - 1");
}

#[test]
fn defender_escapes_by_interposition() {
    // 香を打つ王手に後手は持駒の金で合駒でき (玉も逃げられる)、攻め方の持駒が尽きて詰まない
    let sfen = "4k4/9/9/9/9/9/9/9/K8 b Lg 1";
    let mut pos = position(sfen);
    assert!(!brute_mate(&mut pos, 5, true));
    assert_no_mate(sfen);
}

#[test]
fn attacker_in_check_is_solved_with_counter_checks() {
    // 攻め方が王手されている局面でも、王手を外しつつ王手をかける手から解く
    let sfen = "4k4/9/4P4/9/9/9/9/4r4/4K3G b G 1";
    let mut pos = position(sfen);
    assert!(pos.in_check());
    let expected = brute_mate(&mut pos, 7, true);
    match solve_limited(&mut pos, 16, 1_000_000) {
        MateResult::Mate(pv) => {
            assert!(is_valid_mate_pv(&mut pos, &pv), "{}", pv_usi(&pv));
        }
        MateResult::NoMate => assert!(!expected, "7 手以内に詰むのに NoMate"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn node_limit_gives_unknown_not_no_mate() {
    let (sfen, _) = KNOWN_TSUME[4];
    for nodes in [1, 2, 10, 100, 1_000] {
        let mut pos = position(sfen);
        let result = solve_limited(&mut pos, 1, nodes);
        assert!(!matches!(result, MateResult::NoMate), "nodes={nodes}: 詰む局面で NoMate");
    }
}

#[test]
fn stop_flag_set_before_solve_gives_unknown_even_for_trivial_positions() {
    // 1 ノードで不詰・1 手詰めと分かる局面でも、停止済みなら判定しない
    for sfen in [
        "4k4/9/9/9/9/9/9/9/4K4 b - 1",
        "4k4/9/4P4/9/9/9/9/9/4K4 b G 1",
    ] {
        let mut pos = position(sfen);
        let stop = AtomicBool::new(true);
        let result = DfpnSolver::new(1).solve(&mut pos, &MateLimits::default(), &stop, |_| {});
        assert_eq!(result, MateResult::Unknown, "{sfen}");
    }
}

#[test]
fn position_with_side_not_to_move_in_check_is_unsupported() {
    // 手番の先手の飛車が後手玉に利いている (後手が王手を放置した不正な局面)
    for sfen in [
        "4k4/9/9/9/4R4/9/9/9/4K4 b - 1",
        "4k4/9/9/9/4R4/9/9/9/4K4 b G 1",
    ] {
        let mut pos = position(sfen);
        assert_eq!(solve_limited(&mut pos, 1, 1_000), MateResult::Unsupported, "{sfen}");
    }
}

#[test]
fn stop_flag_gives_unknown() {
    let mut pos = position(ZUKOU_001);
    let stop = AtomicBool::new(true);
    let result = DfpnSolver::new(1).solve(&mut pos, &MateLimits::default(), &stop, |_| {});
    assert_eq!(result, MateResult::Unknown);
}

#[test]
fn time_limit_gives_unknown() {
    let mut pos = position(ZUKOU_001);
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: 0,
        time_ms: 50,
    };
    let start = Instant::now();
    let result = DfpnSolver::new(16).solve(&mut pos, &limits, &stop, |_| {});
    assert_eq!(result, MateResult::Unknown);
    assert!(start.elapsed().as_millis() < 2_000, "時間制限が効いていない");
}

/// 解くのに 1 万ノードを超える 11 手詰め (やねうら王の詰将棋データセットから)
const MATE_OVER_PARALLEL_START: &str =
    "2p1kS1nl/1+L1g2+P2/3p1p3/4p2p1/3+blNp2/+Rb4P2/3PP4/3G1G3/3K1L+r2 w g3s2n8p 128";

#[test]
fn node_limit_is_kept_exactly() {
    let mut pos = position(MATE_OVER_PARALLEL_START);
    let stop = AtomicBool::new(false);
    for mode in MateMode::ALL {
        let mut solver = DfpnSolver::with_mode(16, mode);
        let result = solver.solve(&mut pos, &MateLimits::default(), &stop, |_| {});
        assert!(matches!(result, MateResult::Mate(_)), "{mode:?}: {result:?}");
        for limit in [1_000, PARALLEL_START_NODES + 1_000] {
            let limits = MateLimits {
                nodes: limit,
                time_ms: 0,
            };
            let result = solver.solve(&mut pos, &limits, &stop, |_| {});
            assert_eq!(result, MateResult::Unknown, "{mode:?} {limit}");
            assert_eq!(solver.nodes(), limit + 1, "{mode:?} {limit}");
        }
        // 並列に切り替わっても上限は全スレッドの合計に掛かる (各スレッドは足し込む間隔の分だけ超えうる)
        solver.set_threads(2);
        let limit = PARALLEL_START_NODES + 5_000;
        let limits = MateLimits {
            nodes: limit,
            time_ms: 0,
        };
        let result = solver.solve(&mut pos, &limits, &stop, |_| {});
        assert_eq!(result, MateResult::Unknown, "{mode:?}");
        assert!(
            (limit + 1..=limit + 2 * search::CHECK_INTERVAL + 1).contains(&solver.nodes()),
            "{mode:?}: {}",
            solver.nodes()
        );
    }
}

#[test]
fn parallel_search_continues_from_the_single_thread_start() {
    // 1 スレッドで解く区間 (既定) を超える局面で、途中から並列に切り替えても詰みを返す
    for mode in MateMode::ALL {
        let mut pos = position(MATE_OVER_PARALLEL_START);
        let stop = AtomicBool::new(false);
        let mut solver = DfpnSolver::with_mode(16, mode);
        solver.set_threads(4);
        let result = solver.solve(&mut pos, &MateLimits::default(), &stop, |_| {});
        let MateResult::Mate(pv) = result else {
            panic!("{mode:?}: {result:?}");
        };
        assert!(is_valid_mate_pv(&mut pos, &pv), "{mode:?}: {}", pv_usi(&pv));
        assert!(solver.nodes() > PARALLEL_START_NODES, "{mode:?}: {}", solver.nodes());
    }
}

#[test]
fn parallel_progress_is_monotonic() {
    let mut pos = position(ZUKOU_001);
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: 0,
        time_ms: 2_500,
    };
    let mut reported = Vec::new();
    let mut solver = DfpnSolver::with_mode(16, MateMode::Power);
    solver.set_threads(2);
    let result = solver.solve(&mut pos, &limits, &stop, |p| reported.push(p.nodes));
    assert_eq!(result, MateResult::Unknown);
    assert!(reported.len() >= 2, "{reported:?}");
    assert!(reported.windows(2).all(|w| w[0] < w[1]), "{reported:?}");
}

// ---------------------------------------------------------------------------
// 証明駒・反証駒の補正
// ---------------------------------------------------------------------------

fn hand_of(pieces: &[PieceType]) -> Hand {
    pieces.iter().fold(Hand::EMPTY, |h, &pt| h.add(pt))
}

#[test]
fn proof_hand_counts_interpositions_the_defender_could_make() {
    // 飛車の遠い王手。受け方が歩を持っていれば合駒できるので、攻め方の歩 2 枚は証明駒に入る
    let pos = position("4k3R/9/9/9/9/9/9/9/4K4 w 2P 1");
    let proof = pos.proof_hand_for_evasions(Hand::EMPTY, Color::Black);
    assert_eq!(proof.count(PieceType::Pawn), 2);
    // 間の升の筋に受け方の歩があって二歩になるなら、歩は合駒にならない
    let pos = position("4k3R/9/5ppp1/9/9/9/9/9/4K4 w 2P 1");
    let proof = pos.proof_hand_for_evasions(Hand::EMPTY, Color::Black);
    assert_eq!(proof, Hand::EMPTY);
    // 接触した王手には合駒できない
    let pos = position("4k4/4G4/9/9/9/9/9/9/4K4 w 2P 1");
    let proof = pos.proof_hand_for_evasions(Hand::EMPTY, Color::Black);
    assert_eq!(proof, Hand::EMPTY);
}

#[test]
fn disproof_hand_drops_pieces_that_could_give_check() {
    let full = super::state::FULL_HAND;
    // 金・歩などを打てば王手になる升が空いているので、持っていない駒種は反証駒から除く
    let pos = position("4k4/9/9/9/9/9/9/9/4K4 b - 1");
    let disproof = pos.disproof_hand_for_checks(full, Color::Black);
    assert_eq!(disproof.count(PieceType::Gold), 0);
    assert_eq!(disproof.count(PieceType::Pawn), 0);
    // 玉の筋に攻め方の歩があれば二歩で歩は打てないので、歩は残す
    let pos = position("4k4/9/9/9/9/9/4P4/9/4K4 b - 1");
    let disproof = pos.disproof_hand_for_checks(full, Color::Black);
    assert_eq!(disproof.count(PieceType::Pawn), full.count(PieceType::Pawn));
    assert_eq!(disproof.count(PieceType::Gold), 0);
    // 持っている駒種は除かない
    let pos = position("4k4/9/9/9/9/9/9/9/4K4 b G 1");
    let disproof = pos.disproof_hand_for_checks(full, Color::Black);
    assert_eq!(disproof.count(PieceType::Gold), full.count(PieceType::Gold));
}

#[test]
fn disproof_hand_for_a_drop_escape_leaves_the_dropped_piece_to_the_defender() {
    // 両者の金は合わせて 2 枚。受け方が金を打って逃れたなら、攻め方の金は 1 枚まで
    // 先手の飛車の王手に金を合駒して逃れた
    let pos = position("4k4/9/4R4/9/9/9/9/9/4K4 w Gg 1");
    let drop = pos.to_move(Move::from_usi("G*5b").unwrap()).unwrap();
    assert!(pos.in_check() && pos.is_legal(drop));
    let disproof = hand_of(&[PieceType::Gold, PieceType::Gold, PieceType::Gold]);
    let capped = pos.disproof_hand_for_escape(drop, disproof, Color::Black);
    assert_eq!(capped.count(PieceType::Gold), 1);
    // 駒を動かす逃れは補正しない
    let mv = Move::from_usi("5a4a").unwrap();
    assert_eq!(pos.disproof_hand_for_escape(mv, disproof, Color::Black), disproof);
}

#[test]
fn initial_values_prefer_checks_the_defender_cannot_answer_cheaply() {
    // 玉頭への金打ちは攻め方の利き (5c の歩) で支えられ、受け方の利きは玉だけ: 反証しにくい
    let pos = position("4k4/9/4P4/9/9/9/9/9/4K4 b G 1");
    let supported = pos.to_move(Move::from_usi("G*5b").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(supported, true), (2, 4));
    // 支えの無い王手は証明しにくい
    let pos = position("4k4/9/9/9/9/9/9/9/4K4 b G 1");
    let bare = pos.to_move(Move::from_usi("G*5b").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(bare, true), (4, 2));
    // 受け方の利きが 2 つある升 (玉と金) への王手は、攻め方の利きが足りなければさらに証明しにくい
    let pos = position("4k4/5g3/4P4/9/9/9/9/9/4K4 b G 1");
    let defended = pos.to_move(Move::from_usi("G*5b").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(defended, true), (6, 2));
    // 攻め方の利きが足りなくても、金銀 (成銀を含む) を取る王手は反証しにくく、ほかの駒を取る王手は証明しにくい
    let pos = position("3gk4/9/9/9/9/9/9/9/3RK4 b - 1");
    let takes_gold = pos.to_move(Move::from_usi("6i6a").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(takes_gold, true), (2, 4));
    let pos = position("3+sk4/9/9/9/9/9/9/9/3RK4 b - 1");
    let takes_promoted_silver = pos.to_move(Move::from_usi("6i6a").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(takes_promoted_silver, true), (2, 4));
    let pos = position("3nk4/9/9/9/9/9/9/9/3RK4 b - 1");
    let takes_knight = pos.to_move(Move::from_usi("6i6a").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(takes_knight, true), (4, 2));
    // 受け方の応手は見積もらない
    let pos = position("4k4/4G4/9/9/9/9/9/9/4K4 w - 1");
    let capture = pos.to_move(Move::from_usi("5a5b").unwrap()).unwrap();
    assert_eq!(pos.initial_pn_dn(capture, false), (1, 1));
}

#[test]
fn hand_before_undoes_drops_and_captures() {
    let full = super::state::FULL_HAND;
    let pos = position("4k4/9/4p4/9/9/9/9/4R4/4K4 b G 1");
    // 打った駒は戻す。駒数の上限では止める
    let drop = Move::from_usi("G*5b").unwrap();
    assert_eq!(pos.hand_before(drop, Hand::EMPTY), hand_of(&[PieceType::Gold]));
    assert_eq!(pos.hand_before(drop, full), full);
    // 取った駒は引く
    let capture = pos.to_move(Move::from_usi("5h5c").unwrap()).unwrap();
    let after = hand_of(&[PieceType::Pawn, PieceType::Gold]);
    assert_eq!(pos.hand_before(capture, after), hand_of(&[PieceType::Gold]));
}

#[test]
fn mate_mode_names_round_trip() {
    for mode in MateMode::ALL {
        assert_eq!(MateMode::from_name(mode.name()), Some(mode));
        assert_eq!(MateMode::from_name(&mode.name().to_lowercase()), Some(mode));
    }
    assert_eq!(MateMode::from_name("fast"), None);
}

#[test]
fn mate_pv_validator_rejects_bad_sequences() {
    let mut pos = position("4k4/9/4P4/9/9/9/9/9/4K4 b G 1");
    assert!(is_valid_mate_pv(&mut pos, &[Move::from_usi("G*5b").unwrap()]));
    // 王手でない手・詰まない手・空の手順は不正
    assert!(!is_valid_mate_pv(&mut pos, &[Move::from_usi("G*1a").unwrap()]));
    assert!(!is_valid_mate_pv(&mut pos, &[Move::from_usi("G*4b").unwrap()]));
    assert!(!is_valid_mate_pv(&mut pos, &[]));
}

// ---------------------------------------------------------------------------
// 手生成の同値
// ---------------------------------------------------------------------------

/// df-pn の手生成が「合法手のうち王手」「合法手すべて」と集合として一致する
#[test]
fn mate_move_generation_matches_legal_moves() {
    use crate::position::playout_test_support::RandomPlayout;
    let sorted = |moves: Vec<Move>| {
        let mut raw: Vec<u32> = moves.iter().map(|m| m.raw32()).collect();
        raw.sort_unstable();
        raw
    };
    let mut checked = 0;
    for index in 0..300 {
        let mut playout = RandomPlayout::new(0xD0F0, index);
        for _ in 0..160 {
            if playout.step().is_none() {
                break;
            }
            let pos = &playout.pos;
            let legal = legal_moves(pos);

            let mut attack = Vec::new();
            MateState::generate(pos, true, &mut attack);
            let expected: Vec<Move> =
                legal.iter().copied().filter(|&m| pos.gives_check(m)).collect();
            assert_eq!(sorted(attack), sorted(expected), "王手: {}", playout.describe());

            if pos.in_check() {
                let mut defense = Vec::new();
                MateState::generate(pos, false, &mut defense);
                assert_eq!(sorted(defense), sorted(legal), "応手: {}", playout.describe());
            }
            checked += 1;
        }
    }
    assert!(checked > 10_000);
}

// ---------------------------------------------------------------------------
// 乱択局面での総当たりとの突き合わせ
// ---------------------------------------------------------------------------

/// 乱択局面に置く駒と攻め方の持駒
const RANDOM_PIECES: [&str; 14] = [
    "P", "L", "N", "S", "G", "B", "R", "+P", "+L", "+N", "+S", "+B", "+R", "G",
];
const RANDOM_HANDS: [&str; 12] = [
    "-", "G", "S", "P", "N", "L", "B", "R", "GS", "PL", "GG", "SN",
];

/// 乱択局面のうち解くものを選ぶ。詰む局面は少ないので全部解き、時間の大半を占める不詰の局面は 4 つに
/// 1 つだけ解く。
pub(super) fn worth_solving(index: usize, mate: bool) -> bool {
    mate || index.is_multiple_of(4)
}

/// 玉の周りに数枚の駒を置いた詰将棋風の乱択局面 (攻め方 = 先手)
pub(super) fn random_tsume_position(rng: &mut Xoshiro256PlusPlus) -> Option<Position> {
    const PIECES: [&str; 14] = RANDOM_PIECES;
    const HANDS: [&str; 12] = RANDOM_HANDS;
    let mut board = vec![vec![String::new(); 9]; 9];
    let kf = rng.random_range(0..9usize);
    let kr = rng.random_range(0..3usize);
    board[kr][kf] = "k".to_string();
    board[8][rng.random_range(0..9usize)] = "K".to_string();
    for _ in 0..rng.random_range(1..=4) {
        let f = (kf as i32 + rng.random_range(-2..=2)).clamp(0, 8) as usize;
        let r = (kr as i32 + rng.random_range(0..=3)).clamp(0, 8) as usize;
        if !board[r][f].is_empty() {
            continue;
        }
        let pc = PIECES[rng.random_range(0..PIECES.len())];
        let white = rng.random_range(0..4) == 0;
        board[r][f] = if white {
            pc.to_lowercase()
        } else {
            pc.to_string()
        };
    }
    let hand = HANDS[rng.random_range(0..HANDS.len())];
    let sfen = format!("{} b {hand} 1", board_sfen(&board));
    let mut pos = Position::new();
    pos.set_sfen(&sfen).ok()?;
    // 手番でない側 (後手) が王手されている局面・行き所のない駒・二歩は除く
    let white_king = pos.king_square(Color::White);
    if !pos.attackers_to_c(white_king, Color::Black).is_empty() || has_illegal_pieces(&pos) {
        return None;
    }
    Some(pos)
}

/// 盤 (段ごと、9 筋から 1 筋の順。空升は空文字列) を SFEN の盤面の部分にする
pub(super) fn board_sfen(board: &[Vec<String>]) -> String {
    let rows: Vec<String> = board
        .iter()
        .map(|row| {
            let mut out = String::new();
            let mut empty = 0;
            for cell in row {
                if cell.is_empty() {
                    empty += 1;
                    continue;
                }
                if empty > 0 {
                    out.push_str(&empty.to_string());
                    empty = 0;
                }
                out.push_str(cell);
            }
            if empty > 0 {
                out.push_str(&empty.to_string());
            }
            out
        })
        .collect();
    rows.join("/")
}

/// 行き所のない駒・二歩がある (乱択で置いた駒の検査)
pub(super) fn has_illegal_pieces(pos: &Position) -> bool {
    for color in [Color::Black, Color::White] {
        let mut pawn_files = [false; 9];
        for (pt, dead_ranks) in [
            (PieceType::Pawn, 1),
            (PieceType::Lance, 1),
            (PieceType::Knight, 2),
        ] {
            for sq in pos.pieces(color, pt).iter() {
                // 先手は 1 段目側、後手は 9 段目側が行き所のない段
                let rank = sq.rank().index();
                let from_edge = if color == Color::Black {
                    rank
                } else {
                    8 - rank
                };
                if from_edge < dead_ranks {
                    return true;
                }
                if pt == PieceType::Pawn {
                    let file = sq.file().index();
                    if pawn_files[file] {
                        return true;
                    }
                    pawn_files[file] = true;
                }
            }
        }
    }
    false
}

#[test]
fn agrees_with_brute_force_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5EED_D0F0);
    let mut tested = 0;
    let mut solved = 0;
    let mut mates = 0;
    let mut unknowns = 0;
    while tested < 400 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let brute = brute_mate(&mut pos, 5, true);
        tested += 1;
        if !worth_solving(tested, brute) {
            continue;
        }
        match solve_limited(&mut pos, 1, 2_000_000) {
            MateResult::Mate(pv) => {
                assert!(is_valid_mate_pv(&mut pos, &pv), "{sfen}: {}", pv_usi(&pv));
            }
            MateResult::NoMate => assert!(!brute, "{sfen}: 5 手以内に詰むのに NoMate"),
            // 短手数の詰みは必ず見つかる。不詰側は深さ上限で判定できないことがある (飛車で玉を追い回す等)
            MateResult::Unknown | MateResult::Unsupported => {
                assert!(!brute, "{sfen}: 5 手以内に詰むのに Unknown");
                unknowns += 1;
            }
        }
        solved += 1;
        mates += usize::from(brute);
    }
    assert!(mates >= 20, "詰みの局面が少なすぎる: {mates}");
    assert!(unknowns * 20 <= solved, "判定できない局面が多すぎる: {unknowns}/{solved}");
}

#[test]
fn agrees_with_mate_1ply() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x1_1A7E);
    let mut found = 0;
    let mut tested = 0;
    while tested < 1_000 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        tested += 1;
        let mv = pos.mate_1ply();
        if mv == Move::NONE {
            continue;
        }
        found += 1;
        let MateResult::Mate(pv) = solve_limited(&mut pos, 1, 100_000) else {
            panic!("{}: mate_1ply={} なのに詰みを返さない", pos.to_sfen(), mv.to_usi());
        };
        assert_eq!(pv.len(), 1, "{}: {}", pos.to_sfen(), pv_usi(&pv));
    }
    assert!(found >= 20, "1 手詰めの局面が少なすぎる: {found}");
}

#[test]
fn finds_mates_that_need_unpromotion() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xFADE);
    let mut found = 0;
    for _ in 0..20_000 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        // 不成を許せば 3 手以内に詰み、成る手だけでは詰まない
        if brute_mate(&mut pos, 3, true) && !brute_mate(&mut pos, 3, false) {
            found += 1;
            let result = solve_limited(&mut pos, 1, 1_000_000);
            assert!(matches!(result, MateResult::Mate(_)), "{}", pos.to_sfen());
            if found >= 3 {
                break;
            }
        }
    }
    assert!(found > 0, "不成でしか詰まない局面が見つからない");
}

#[test]
fn table_size_does_not_contradict_the_answer() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x7AB1E);
    let mut tested = 0;
    while tested < 40 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        tested += 1;
        let sfen = pos.to_sfen();
        let big = solve_limited(&mut pos, 16, 1_000_000);
        let tiny = solve_tiny_table(&mut pos, 1_000_000);
        // 極小の表では打ち切り (Unknown) になりうるが、詰みと不詰が食い違ってはいけない
        let contradiction = matches!(
            (&big, &tiny),
            (MateResult::Mate(_), MateResult::NoMate) | (MateResult::NoMate, MateResult::Mate(_))
        );
        assert!(!contradiction, "{sfen}: {big:?} / {tiny:?}");
    }
}

/// 2 bucket しかない置換表で、証明駒を使う探索と使わない探索の両方で解く (置き換えが頻発する)。
/// 食い違わないことを確かめて、判定できた方を返す。
fn solve_tiny_table(pos: &mut Position, nodes: u64) -> MateResult {
    let exact = solve_in_table::<false>(pos, &mut MateTable::with_buckets(2), nodes);
    let pieces = solve_with_table(pos, MateTable::with_buckets(2), nodes);
    assert!(!is_contradiction(&exact, &pieces), "{}: {exact:?} / {pieces:?}", pos.to_sfen());
    if pieces == MateResult::Unknown {
        exact
    } else {
        pieces
    }
}

/// 指定した置換表で、証明駒を使って解く (詰み手順は検証する)
fn solve_with_table(pos: &mut Position, mut table: MateTable, nodes: u64) -> MateResult {
    solve_in_table::<true>(pos, &mut table, nodes)
}

/// 表を空にせずに解く (前の solve の値を流用させる)
fn solve_in_table<const PIECES: bool>(
    pos: &mut Position,
    table: &mut MateTable,
    nodes: u64,
) -> MateResult {
    let stop = AtomicBool::new(false);
    let mut progress = |_| {};
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit: nodes,
        time_limit_ms: 0,
        start: Instant::now(),
        progress: &mut progress,
    };
    let mut scratch = Scratch::new();
    let attacker = pos.side_to_move();
    let mut searcher = Searcher::<_, PIECES>::new(table, &mut scratch, attacker, budget);
    match solve_with(&mut searcher, pos, true) {
        Some(SolveOutcome::Mate(pv)) => {
            assert!(is_valid_mate_pv(pos, &pv), "{}: {}", pos.to_sfen(), pv_usi(&pv));
            MateResult::Mate(pv)
        }
        Some(SolveOutcome::NoMate) => MateResult::NoMate,
        None => MateResult::Unknown,
    }
}

// ---------------------------------------------------------------------------
// 持駒違いの局面への流用 (置換表の優越) の検査
// ---------------------------------------------------------------------------

/// SFEN の持駒欄を置き換える
fn with_hands(sfen: &str, hands: &str) -> String {
    let mut fields: Vec<&str> = sfen.split_whitespace().collect();
    fields[2] = hands;
    fields.join(" ")
}

/// 同じ盤面で持駒 (金・銀・歩) の配り方を変えると、攻め方の持駒が多い側で詰みが消えない
#[test]
fn mate_is_monotone_in_attacker_hand() {
    const PIECES: [(char, char); 3] = [('G', 'g'), ('S', 's'), ('P', 'p')];
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xA0_0A);
    let mut boards = 0;
    let mut checked_pairs = 0;
    while boards < 60 {
        let Some(pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let base = with_hands(&pos.to_sfen(), "-");
        // mask の bit が立っている駒を攻め方 (先手) が持ち、残りを受け方が持つ
        let mut results = Vec::new();
        for mask in 0..8u32 {
            let mut hands = String::new();
            for (i, (black, white)) in PIECES.iter().enumerate() {
                hands.push(if mask & (1 << i) != 0 { *black } else { *white });
            }
            let mut p = Position::new();
            if p.set_sfen(&with_hands(&base, &hands)).is_err() || has_illegal_pieces(&p) {
                results.clear();
                break;
            }
            results.push(solve_limited(&mut p, 1, 200_000));
        }
        if results.len() != 8 {
            continue;
        }
        boards += 1;
        for small in 0..8u32 {
            for large in 0..8u32 {
                if small & large != small || small == large {
                    continue;
                }
                let (a, b) = (&results[small as usize], &results[large as usize]);
                if matches!(a, MateResult::Mate(_)) {
                    checked_pairs += 1;
                    assert!(
                        !matches!(b, MateResult::NoMate),
                        "{base}: 攻め方の持駒 {small:03b} で詰むのに {large:03b} で不詰"
                    );
                }
            }
        }
    }
    assert!(checked_pairs > 20, "比べた組が少なすぎる: {checked_pairs}");
}

/// 同じ盤面で持駒の配分だけ違う局面を、1 つの表を共有して続けて解く。
/// 前の配分の証明駒・反証駒を流用した答えが、配分ごとに流用なしで解いた答えと食い違わない。
#[test]
fn proof_and_disproof_pieces_are_sound_across_hands() {
    const PIECES: [(char, char); 4] = [('G', 'g'), ('S', 's'), ('P', 'p'), ('L', 'l')];
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x005E_EDA1);
    let mut boards = 0;
    let mut decided = 0;
    while boards < 30 {
        let Some(pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        let base = with_hands(&pos.to_sfen(), "-");
        let mut positions = Vec::new();
        for mask in 0..16u32 {
            let mut hands = String::new();
            for (i, (black, white)) in PIECES.iter().enumerate() {
                hands.push(if mask & (1 << i) != 0 { *black } else { *white });
            }
            let mut p = Position::new();
            if p.set_sfen(&with_hands(&base, &hands)).is_err() || has_illegal_pieces(&p) {
                positions.clear();
                break;
            }
            positions.push(p);
        }
        if positions.len() != 16 {
            continue;
        }
        boards += 1;
        let mut shared = MateTable::with_buckets(1 << 12);
        // 持駒の少ない配分と多い配分が交互に来る順で解き、両向きの流用を起こす
        let order: Vec<usize> = (0..16).map(|i| (i * 7) % 16).collect();
        for i in order {
            let mut p = positions[i].clone();
            let alone =
                solve_with_table(&mut p, MateTable::new(1, true).without_superiority(), 100_000);
            let reused = solve_in_table::<true>(&mut p, &mut shared, 100_000);
            let contradiction = matches!(
                (&alone, &reused),
                (MateResult::Mate(_), MateResult::NoMate)
                    | (MateResult::NoMate, MateResult::Mate(_))
            );
            assert!(!contradiction, "{}: 流用なし {alone:?} / 共有表 {reused:?}", p.to_sfen());
            decided += usize::from(!matches!(reused, MateResult::Unknown));
        }
    }
    assert!(decided > 250, "判定できた局面が少なすぎる: {decided}");
}

/// 持駒違いの流用ありと流用なしで、詰みと不詰が食い違わない
#[test]
fn superiority_reuse_does_not_change_the_answer() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xD1FF);
    let mut tested = 0;
    while tested < 300 {
        let Some(mut pos) = random_tsume_position(&mut rng) else {
            continue;
        };
        tested += 1;
        let sfen = pos.to_sfen();
        let with = solve_with_table(&mut pos, MateTable::new(4, true), 500_000);
        let without =
            solve_with_table(&mut pos, MateTable::new(4, true).without_superiority(), 500_000);
        let contradiction = matches!(
            (&with, &without),
            (MateResult::Mate(_), MateResult::NoMate) | (MateResult::NoMate, MateResult::Mate(_))
        );
        assert!(!contradiction, "{sfen}: 流用あり {with:?} / 流用なし {without:?}");
    }
}

// ---------------------------------------------------------------------------
// 攻め方の玉が無い局面
// ---------------------------------------------------------------------------

/// 局面集の問題から攻め方の玉 (受け方の玉から離れていた) を除いた局面と、玉があるときの最短の詰み手数
const KINGLESS_TSUME: [(&str, usize); 5] = [
    ("4k4/9/4P4/9/9/9/9/9/9 b G 1", 1),
    ("l7l/5S2k/p2p1GGp1/1+bp1p3p/1N5S1/PPP5P/3S1G3/1G7/L6NL b RSN3Prbn5p 103", 3),
    (
        "8l/4+P4/2p1G2sp/3p3p1/1p2p4/1P1P4P/1+pPSP2+b1/4SK3/1N3L1rL w BGSNr2g2nl5p 134",
        5,
    ),
    ("9/2s6/2nl1s1g1/2plpPpp1/1p7/+r1P1PbP2/1LNS5/4G4/1G1K2+l2 w BS2Prg2n7p 140", 7),
    ("l6kl/2G1R4/6pg1/p2p1BN2/1l1s4b/P1P2PP2/GP1G4+s/4s4/LN7 b S8Pr2n2p 145", 9),
];

/// `set_sfen` は玉の無い側の既定の升への利きを王手として記録するので、手番側の玉が無ければ消す
/// ([`legal_moves_by_rules`] の前提)
fn clear_kingless_checkers(pos: &mut Position) {
    if pos.pieces(pos.side_to_move(), PieceType::King).is_empty() {
        pos.state_mut().checkers = crate::bitboard::Bitboard::EMPTY;
    }
}

/// [`legal_moves_by_rules`] のうち王手
pub(super) fn checks_by_rules(pos: &mut Position) -> Vec<Move> {
    legal_moves_by_rules(pos)
        .into_iter()
        .filter(|&mv| {
            pos.do_move_with_missing_kings(mv);
            let check = pos.in_check();
            pos.undo_move(mv);
            check
        })
        .collect()
}

/// `brute_mate` を、指し手生成を使わない合法手 ([`legal_moves_by_rules`]) で行う
pub(super) fn brute_mate_by_rules(pos: &mut Position, plies: u32) -> bool {
    if plies == 0 {
        return false;
    }
    for mv in checks_by_rules(pos) {
        pos.do_move_with_missing_kings(mv);
        let mated = brute_defense_by_rules(pos, plies - 1);
        pos.undo_move(mv);
        if mated {
            return true;
        }
    }
    false
}

fn brute_defense_by_rules(pos: &mut Position, plies: u32) -> bool {
    let replies = legal_moves_by_rules(pos);
    if replies.is_empty() {
        return true;
    }
    if plies == 0 {
        return false;
    }
    replies.into_iter().all(|mv| {
        pos.do_move_with_missing_kings(mv);
        let mated = brute_mate_by_rules(pos, plies - 1);
        pos.undo_move(mv);
        mated
    })
}

/// 乱択局面の盤 (段ごと、9 筋から 1 筋の順。空升は空文字列)・手番・持駒 (SFEN の表記)
struct Setup {
    board: Vec<Vec<String>>,
    side: char,
    hand: String,
}

impl Setup {
    /// 局面にする。手番でない側が王手されている局面・行き所のない駒・二歩は除く
    fn position(&self) -> Option<Position> {
        let hand = if self.hand.is_empty() {
            "-"
        } else {
            &self.hand
        };
        let sfen = format!("{} {} {hand} 1", board_sfen(&self.board), self.side);
        let mut pos = Position::new();
        pos.set_sfen(&sfen).ok()?;
        let us = pos.side_to_move();
        if pos.pieces(!us, PieceType::King).is_empty()
            || !pos.attackers_to_c(pos.king_square(!us), us).is_empty()
            || has_illegal_pieces(&pos)
        {
            return None;
        }
        clear_kingless_checkers(&mut pos);
        Some(pos)
    }

    fn mirrored(&self) -> Setup {
        let board = self.board.iter().map(|row| row.iter().rev().cloned().collect()).collect();
        Setup {
            board,
            side: self.side,
            hand: self.hand.clone(),
        }
    }

    /// 盤を 180° 回し、駒の色・手番・持駒の持ち主を入れ替えた局面 (先後を入れ替えた同じ問題)
    fn rotated(&self) -> Setup {
        let board = self
            .board
            .iter()
            .rev()
            .map(|row| row.iter().rev().map(|cell| swap_case(cell)).collect())
            .collect();
        Setup {
            board,
            side: if self.side == 'b' { 'w' } else { 'b' },
            hand: sorted_hand(&swap_case(&self.hand)),
        }
    }
}

fn swap_case(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect()
}

/// SFEN の持駒は先手の駒を先に書く
fn sorted_hand(hand: &str) -> String {
    let mut pieces: Vec<char> = hand.chars().collect();
    pieces.sort_by_key(|c| c.is_ascii_lowercase());
    pieces.into_iter().collect()
}

/// 攻め方の玉が無い乱択局面。受け方にも持駒を持たせる。
/// 1一 (玉の無い側の既定の升) に受け方の玉や駒を置く局面と、駒の色と手番を入れ替えて (盤は回さない)
/// 後手を攻め方にする局面を混ぜる。どちらも、既定の升を攻め方の玉とみなす判定が結果に混ざる局面を増やすため。
fn random_kingless_setup(rng: &mut Xoshiro256PlusPlus) -> Setup {
    const AT_11: [&str; 8] = ["G", "S", "+R", "+B", "L", "g", "s", "r"];
    const DEFENDER_HANDS: [&str; 6] = ["", "", "p", "l", "pp", "sp"];
    let mut board = vec![vec![String::new(); 9]; 9];
    let (kf, kr) = if rng.random_range(0..6) == 0 {
        (8, 0)
    } else {
        (rng.random_range(0..9usize), rng.random_range(0..3usize))
    };
    board[kr][kf] = "k".to_string();
    for _ in 0..rng.random_range(1..=5) {
        let f = (kf as i32 + rng.random_range(-2..=2)).clamp(0, 8) as usize;
        let r = (kr as i32 + rng.random_range(0..=3)).clamp(0, 8) as usize;
        if !board[r][f].is_empty() {
            continue;
        }
        let pc = RANDOM_PIECES[rng.random_range(0..RANDOM_PIECES.len())];
        board[r][f] = if rng.random_range(0..4) == 0 {
            pc.to_lowercase()
        } else {
            pc.to_string()
        };
    }
    if rng.random_range(0..2) == 0 && board[0][8].is_empty() {
        board[0][8] = AT_11[rng.random_range(0..AT_11.len())].to_string();
    }
    let attacker_hand = RANDOM_HANDS[rng.random_range(0..RANDOM_HANDS.len())].replace('-', "");
    let defender_hand = DEFENDER_HANDS[rng.random_range(0..DEFENDER_HANDS.len())];
    let setup = Setup {
        board,
        side: 'b',
        hand: format!("{attacker_hand}{defender_hand}"),
    };
    if rng.random_range(0..2) == 0 {
        Setup {
            board: setup
                .board
                .iter()
                .map(|row| row.iter().map(|c| swap_case(c)).collect())
                .collect(),
            side: 'w',
            hand: sorted_hand(&swap_case(&setup.hand)),
        }
    } else {
        setup
    }
}

pub(super) fn random_kingless_position(rng: &mut Xoshiro256PlusPlus) -> Option<Position> {
    random_kingless_setup(rng).position()
}

/// `pos` から先手玉を除いた局面
fn without_black_king(pos: &Position) -> Position {
    let sfen = pos.to_sfen();
    let (board, rest) = sfen.split_once(' ').unwrap();
    let mut rows = Vec::new();
    for row in board.split('/') {
        let mut cells = Vec::new();
        let mut promoted = false;
        for c in row.chars() {
            if let Some(n) = c.to_digit(10) {
                cells.extend(std::iter::repeat_n(String::new(), n as usize));
            } else if c == '+' {
                promoted = true;
            } else {
                let cell = if c == 'K' {
                    String::new()
                } else if promoted {
                    format!("+{c}")
                } else {
                    c.to_string()
                };
                cells.push(cell);
                promoted = false;
            }
        }
        rows.push(cells);
    }
    let mut pos = position(&format!("{} {rest}", board_sfen(&rows)));
    clear_kingless_checkers(&mut pos);
    pos
}

#[test]
fn positions_without_the_defender_king_are_unsupported() {
    for sfen in [
        "9/9/9/9/9/9/9/9/4K4 b R 1",
        "9/9/9/9/9/9/9/9/9 b R 1",
        "4k4/9/9/9/9/9/9/9/9 w r 1",
    ] {
        let mut pos = position(sfen);
        assert_eq!(solve_limited(&mut pos, 1, 1_000), MateResult::Unsupported, "{sfen}");
    }
}

/// 指し手生成を使わない合法手は、両方の玉がある局面で合法手生成と一致する
#[test]
fn rules_oracle_matches_legal_moves_with_both_kings() {
    use crate::position::playout_test_support::RandomPlayout;
    let sorted = |moves: Vec<Move>| {
        let mut raw: Vec<u32> = moves.iter().map(|m| m.raw32()).collect();
        raw.sort_unstable();
        raw
    };
    let mut checked = 0;
    for index in 0..40 {
        let mut playout = RandomPlayout::new(0x0AC1E, index);
        for _ in 0..120 {
            if playout.step().is_none() {
                break;
            }
            let mut pos = playout.pos.clone();
            let legal = legal_moves(&pos);
            assert_eq!(
                sorted(legal_moves_by_rules(&mut pos)),
                sorted(legal),
                "{}",
                playout.describe()
            );
            checked += 1;
        }
    }
    assert!(checked > 2_000);
}

/// 攻め方の玉が無い局面の手生成が、指し手生成を使わない合法手と集合として一致する
#[test]
fn kingless_move_generation_matches_the_rules() {
    let sorted = |moves: Vec<Move>| {
        let mut raw: Vec<u32> = moves.iter().map(|m| m.raw32()).collect();
        raw.sort_unstable();
        raw
    };
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x0C0_4A1E);
    let (mut tested, mut replies) = (0, 0);
    while tested < 1_500 {
        let Some(mut pos) = random_kingless_position(&mut rng) else {
            continue;
        };
        let mut st = NoAttackerKing::new(pos.clone());
        let mut attack = Vec::new();
        st.generate(true, &mut attack);
        let checks = checks_by_rules(&mut pos);
        assert_eq!(sorted(attack), sorted(checks.clone()), "王手: {}", pos.to_sfen());
        for mv in checks {
            st.do_move(mv);
            pos.do_move_with_missing_kings(mv);
            let mut defense = Vec::new();
            st.generate(false, &mut defense);
            let legal = legal_moves_by_rules(&mut pos);
            assert_eq!(sorted(defense), sorted(legal), "応手: {} {}", pos.to_sfen(), mv.to_usi());
            st.undo_move(mv);
            pos.undo_move(mv);
            replies += 1;
        }
        tested += 1;
    }
    assert!(replies > 1_000, "王手が少なすぎる: {replies}");
}

/// 受け方の歩合いは、既定の升 (1一) を攻め方の玉とみなすと打ち歩詰めに見えるが、合法
#[test]
fn kingless_pawn_interposition_is_not_a_pawn_drop_mate() {
    // 後手が攻め方 (玉なし)。▽1一香に対する応手は ▲1二歩だけ
    let sfen = "9/6GP1/7LK/7GL/9/9/9/9/9 w Pl 1";
    let mut pos = position(sfen);
    let mut st = NoAttackerKing::new(pos.clone());
    let lance = pos.to_move(Move::from_usi("L*1a").unwrap()).unwrap();
    st.do_move(lance);
    let mut defense = Vec::new();
    st.generate(false, &mut defense);
    assert_eq!(pv_usi(&defense), "P*1b");
    for mode in MateMode::ALL {
        assert_eq!(solve_in_mode(&mut pos, 1, 100_000, mode), MateResult::NoMate, "{mode:?}");
    }
}

#[test]
fn solves_kingless_tsume() {
    for (sfen, shortest) in KINGLESS_TSUME {
        let mut pos = position(sfen);
        let before = (pos.to_sfen(), pos.checkers());
        for mode in MateMode::ALL {
            let pv = match solve_in_mode(&mut pos, 16, 5_000_000, mode) {
                MateResult::Mate(pv) => pv,
                other => panic!("{sfen} {mode:?}: {other:?}"),
            };
            assert!(is_valid_mate_pv_by_rules(&pos, &pv), "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert!(pv.len() >= shortest, "{sfen} {mode:?}: {}", pv_usi(&pv));
            assert_eq!((pos.to_sfen(), pos.checkers()), before, "局面が元に戻っていない");
        }
    }
}

/// 攻め方の玉が無い局面で、詰み手数の上限を `len_limit` 手にした探索が詰みを証明するか。
/// 探索は反復を不詰とみなすが、上限内の最短の証明には反復が無いので、反復を見ない総当たりと一致する
fn proves_kingless_mate_within(pos: &Position, len_limit: u16, mode: MateMode) -> bool {
    fn search<const PIECES: bool>(pos: &Position, len_limit: u16, mode: MateMode) -> bool {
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
        let table = MateTable::new(1, PIECES);
        let mut scratch = Scratch::new();
        let mut st = NoAttackerKing::new(pos.clone());
        let attacker = pos.side_to_move();
        let mut searcher = Searcher::<_, PIECES>::new(&table, &mut scratch, attacker, budget);
        configure(&mut searcher, mode);
        let args = super::search::NodeArgs::unbounded(0, true, len_limit);
        let result = searcher.search(&mut st, args, &mut 0).expect("制限なしでは打ち切らない");
        result.is_proven()
    }
    match mode {
        MateMode::Speed => search::<false>(pos, len_limit, mode),
        MateMode::Power => search::<true>(pos, len_limit, mode),
    }
}

/// 詰み手数の上限付きの探索と総当たりが、同じ上限で一致する (詰み・不詰の両方向)。
/// 詰み手順 1 本の検証では、手順に無い応手で逃れる偽の詰みを見落とすため。`brute3` は 3 手の総当たりの結果。
fn assert_limited_search_matches_brute_force(pos: &mut Position, brute3: bool, check_5: bool) {
    let sfen = pos.to_sfen();
    let brute5 = check_5.then(|| brute_mate_by_rules(pos, 5));
    for mode in MateMode::ALL {
        assert_eq!(proves_kingless_mate_within(pos, 3, mode), brute3, "{sfen} {mode:?} 3 手");
        if let Some(brute5) = brute5 {
            assert_eq!(proves_kingless_mate_within(pos, 5, mode), brute5, "{sfen} {mode:?} 5 手");
        }
    }
}

/// 左右の反転と、先後を入れ替えた 180° の回転で答えが変わらない。玉の無い側の既定の升 (1一) と
/// 駒の位置の関係が変わるので、既定の升に依存する判定が混ざると長い手数でも食い違う
#[test]
fn kingless_search_is_symmetric() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5E77_0000);
    let (mut tested, mut compared) = (0, 0);
    while tested < 100 {
        let setup = random_kingless_setup(&mut rng);
        let Some(mut pos) = setup.position() else {
            continue;
        };
        let result = solve_limited(&mut pos, 1, 200_000);
        for other in [setup.mirrored(), setup.rotated()] {
            let mut other = other.position().expect("反転・回転しても局面として成り立つ");
            let other_result = solve_limited(&mut other, 1, 200_000);
            assert!(
                !is_contradiction(&result, &other_result),
                "{} {result:?} / {} {other_result:?}",
                pos.to_sfen(),
                other.to_sfen()
            );
            compared +=
                usize::from(result != MateResult::Unknown && other_result != MateResult::Unknown);
        }
        tested += 1;
    }
    assert!(compared * 10 >= tested * 2 * 9, "両方を判定できた組が少なすぎる: {compared}");
}

#[test]
fn kingless_search_agrees_with_brute_force_on_random_positions() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x0B2A_7E00);
    let (mut tested, mut mates, mut unknowns) = (0, 0, 0);
    while tested < 300 {
        let Some(mut pos) = random_kingless_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let brute = brute_mate_by_rules(&mut pos, 3);
        match solve_limited(&mut pos, 1, 2_000_000) {
            MateResult::Mate(pv) => {
                assert!(is_valid_mate_pv_by_rules(&pos, &pv), "{sfen}: {}", pv_usi(&pv));
            }
            MateResult::NoMate => assert!(!brute, "{sfen}: 3 手以内に詰むのに NoMate"),
            other => {
                assert!(!brute, "{sfen}: 3 手以内に詰むのに {other:?}");
                unknowns += 1;
            }
        }
        assert_limited_search_matches_brute_force(&mut pos, brute, tested % 4 == 0);
        tested += 1;
        mates += usize::from(brute);
    }
    assert!(mates >= 20, "詰みの局面が少なすぎる: {mates}");
    assert!(unknowns * 20 <= tested, "判定できない局面が多すぎる: {unknowns}/{tested}");
}

#[test]
fn kingless_parallel_search_agrees_with_brute_force() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x0B2A_7E01);
    let mut tested = 0;
    while tested < 60 {
        let Some(mut pos) = random_kingless_position(&mut rng) else {
            continue;
        };
        let sfen = pos.to_sfen();
        let brute = brute_mate_by_rules(&mut pos, 3);
        for mode in MateMode::ALL {
            match solve_in_threads(&mut pos, 2_000_000, mode, 4) {
                MateResult::Mate(pv) => {
                    assert!(is_valid_mate_pv_by_rules(&pos, &pv), "{sfen}: {}", pv_usi(&pv));
                }
                other => assert!(!brute, "{sfen} {mode:?}: 3 手以内に詰むのに {other:?}"),
            }
        }
        tested += 1;
    }
}

/// 遠くの攻め方の玉を除いても総当たりの結果が変わらない局面では、探索の結果も変わらない
#[test]
fn removing_a_distant_attacker_king_keeps_the_answer() {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xD1FF_0000);
    let (mut tested, mut differ) = (0, 0);
    while tested < 80 {
        let Some(mut with_king) = random_tsume_position(&mut rng) else {
            continue;
        };
        let mut without = without_black_king(&with_king);
        let sfen = with_king.to_sfen();
        tested += 1;
        if brute_mate_by_rules(&mut with_king, 3) != brute_mate_by_rules(&mut without, 3) {
            differ += 1;
            continue;
        }
        let a = solve_limited(&mut with_king, 1, 1_000_000);
        let b = solve_limited(&mut without, 1, 1_000_000);
        assert!(!is_contradiction(&a, &b), "{sfen}: 玉あり {a:?} / 玉なし {b:?}");
    }
    assert!(differ * 10 <= tested, "玉の有無で結果が変わる局面が多すぎる: {differ}/{tested}");
}

#[test]
fn rules_validator_rejects_bad_sequences() {
    let pos = position("4k4/9/4P4/9/9/9/9/9/9 b G 1");
    assert!(is_valid_mate_pv_by_rules(&pos, &[Move::from_usi("G*5b").unwrap()]));
    assert!(!is_valid_mate_pv_by_rules(&pos, &[Move::from_usi("G*1a").unwrap()]));
    assert!(!is_valid_mate_pv_by_rules(&pos, &[Move::from_usi("G*4b").unwrap()]));
    assert!(!is_valid_mate_pv_by_rules(&pos, &[]));
    // 両方の玉がある局面では、指し手生成による検証と同じく通る
    for (sfen, _) in KNOWN_TSUME {
        let mut pos = position(sfen);
        let MateResult::Mate(pv) = solve_in_mode(&mut pos, 16, 5_000_000, MateMode::Power) else {
            panic!("{sfen}");
        };
        assert!(is_valid_mate_pv_by_rules(&pos, &pv), "{sfen}: {}", pv_usi(&pv));
    }
}

// ---------------------------------------------------------------------------
// 抽象 AND/OR グラフでの GHI と停滞の検査
// ---------------------------------------------------------------------------

/// 有向グラフ上の局面。偶数手目が OR (攻め方)、奇数手目が AND (受け方)。
/// 子の無い AND ノードが詰み、子の無い OR ノードが不詰。
struct Graph {
    edges: Vec<Vec<u32>>,
    stack: Vec<u32>,
    /// 0 でなければ、節点番号を割った余りで後回しの組を作る (番号の小さい手から読む)
    delay_groups: u32,
}

impl Graph {
    fn new(edges: Vec<Vec<u32>>, root: u32) -> Self {
        Self {
            edges,
            stack: vec![root],
            delay_groups: 0,
        }
    }

    fn with_delay(mut self, groups: u32) -> Self {
        self.delay_groups = groups;
        self
    }

    fn node(&self) -> u32 {
        *self.stack.last().unwrap()
    }

    /// 最小不動点で求めた正解 (OR = いずれかの子が詰み、AND = すべての子が詰み)
    fn mate_set(&self, is_or: &[bool]) -> Vec<bool> {
        let n = self.edges.len();
        let mut mate = vec![false; n];
        loop {
            let mut changed = false;
            for v in 0..n {
                if mate[v] {
                    continue;
                }
                let kids = &self.edges[v];
                let now = if is_or[v] {
                    kids.iter().any(|&c| mate[c as usize])
                } else {
                    kids.iter().all(|&c| mate[c as usize])
                };
                if now {
                    mate[v] = true;
                    changed = true;
                }
            }
            if !changed {
                return mate;
            }
        }
    }
}

fn node_key(v: u32) -> u64 {
    (u64::from(v) + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

impl MateState for Graph {
    type Mv = u32;

    fn key(&self) -> u64 {
        node_key(self.node())
    }

    fn table_key(&self, _attacker: Color) -> TableKey {
        let key = node_key(self.node());
        TableKey {
            key,
            board: key,
            hand: Hand::EMPTY,
        }
    }

    fn key_after(&self, m: u32) -> u64 {
        node_key(m)
    }

    fn table_key_after(&self, m: u32, _attacker: Color) -> TableKey {
        let key = node_key(m);
        TableKey {
            key,
            board: key,
            hand: Hand::EMPTY,
        }
    }

    fn generate(&self, _or_node: bool, out: &mut Vec<u32>) {
        out.extend_from_slice(&self.edges[self.node() as usize]);
    }

    fn delay_key(&self, m: u32, _or_node: bool) -> Option<(u16, u8)> {
        (self.delay_groups != 0).then(|| ((m % self.delay_groups) as u16, m as u8))
    }

    fn hand_before(&self, _m: u32, after: Hand) -> Hand {
        after
    }

    fn proof_hand_for_evasions(&self, proof: Hand, _attacker: Color) -> Hand {
        proof
    }

    fn disproof_hand_for_checks(&self, disproof: Hand, _attacker: Color) -> Hand {
        disproof
    }

    fn disproof_hand_for_escape(&self, _m: u32, disproof: Hand, _attacker: Color) -> Hand {
        disproof
    }

    fn mate_1ply(&mut self) -> Option<u32> {
        None
    }

    fn mate_1ply_with_proof(&mut self) -> Option<(u32, Hand)> {
        None
    }

    fn initial_pn_dn(&self, m: u32, _or_node: bool) -> (u32, u32) {
        // 初期値が一様でなくても結論が変わらないことを確かめるため、節点番号から散らす
        (1 + m % 3, 1 + m / 3 % 3)
    }

    fn do_move(&mut self, m: u32) {
        self.stack.push(m);
    }

    fn undo_move(&mut self, _m: u32) {
        self.stack.pop();
    }
}

fn solve_graph(graph: &mut Graph, buckets: usize) -> Option<SolveOutcome<u32>> {
    solve_graph_with_limit(graph, buckets, 2_000_000)
}

/// 証明駒を使わず初期値も見積もらない探索と、証明駒を使い初期値を見積もる探索の両方で解き、結果の種類
/// (詰み・不詰・打ち切り) が同じことを確かめて、後者を返す (グラフに持駒は無いので、証明駒の流用は起きない)
fn solve_graph_with_limit(
    graph: &mut Graph,
    buckets: usize,
    node_limit: u64,
) -> Option<SolveOutcome<u32>> {
    let kind = |r: &Option<SolveOutcome<u32>>| match r {
        Some(SolveOutcome::Mate(_)) => 1,
        Some(SolveOutcome::NoMate) => 2,
        None => 0,
    };
    let exact = solve_graph_in_mode::<false>(graph, buckets, node_limit);
    let pieces = solve_graph_in_mode::<true>(graph, buckets, node_limit);
    assert_eq!(kind(&exact), kind(&pieces), "b={buckets} {:?}", graph.edges);
    pieces
}

fn solve_graph_in_mode<const PIECES: bool>(
    graph: &mut Graph,
    buckets: usize,
    node_limit: u64,
) -> Option<SolveOutcome<u32>> {
    let table = MateTable::with_buckets(buckets);
    let stop = AtomicBool::new(false);
    let mut progress = |_| {};
    let budget = Budget {
        stop: &stop,
        halt: None,
        cancel: None,
        shared_nodes: None,
        node_limit,
        time_limit_ms: 0,
        start: Instant::now(),
        progress: &mut progress,
    };
    let mut scratch = Scratch::new();
    let mut searcher = Searcher::<_, PIECES>::new(&table, &mut scratch, Color::Black, budget);
    if PIECES {
        searcher.estimate_initial_values();
        searcher.count_disproof_weakly(super::state::PNDN_UNIT);
    }
    solve_with(&mut searcher, graph, true)
}

/// グラフ上の詰み手順を検証する: 辺に沿い、同じ節点に戻らず、子の無い AND で終わる
fn is_valid_graph_pv(graph: &Graph, root: u32, pv: &[u32]) -> bool {
    let mut seen = vec![root];
    let mut v = root;
    for &next in pv {
        if !graph.edges[v as usize].contains(&next) || seen.contains(&next) {
            return false;
        }
        seen.push(next);
        v = next;
    }
    pv.len() % 2 == 1 && graph.edges[v as usize].is_empty()
}

/// R(OR) → D(AND) → {A, X}(OR)、A → {B(AND), M(詰み)}、B → X、X → C(AND)、C → A。
/// A→B→X→C→A の循環を先に読むと X はその経路では不詰になるが、X 自体は X→C→A→M で詰む。
/// 経路依存の不詰を置換表に残すと、D の子 X を不詰と誤ってルートを NoMate にしてしまう。
#[test]
fn path_dependent_disproof_is_not_reused() {
    // 0:R 1:D 2:A 3:X 4:B 5:M 6:C
    let edges = vec![
        vec![1],
        vec![2, 3],
        vec![4, 5],
        vec![6],
        vec![3],
        vec![],
        vec![2],
    ];
    for buckets in [1, 2, 64] {
        let mut graph = Graph::new(edges.clone(), 0);
        let Some(SolveOutcome::Mate(pv)) = solve_graph(&mut graph, buckets) else {
            panic!("buckets={buckets}: 詰みを返さない");
        };
        assert!(is_valid_graph_pv(&graph, 0, &pv), "{pv:?}");
    }
}

/// 手順の途中で、前に最短でない詰みで通った攻め方の局面に受け方が戻せる。
/// 極小の表では短い詰みが追い出されてこの形になりやすい。巻き戻して短い詰みを選び直せること。
#[test]
fn pv_is_rebuilt_when_the_defender_returns_to_an_earlier_position() {
    let edges: Vec<Vec<u32>> = vec![
        vec![12, 8],
        vec![7, 8, 9],
        vec![8, 11, 13],
        vec![9, 11, 10],
        vec![13, 7],
        vec![11],
        vec![11, 10],
        vec![],
        vec![2, 4],
        vec![5],
        vec![],
        vec![4, 6],
        vec![5],
        vec![5],
    ];
    for buckets in 1..=16 {
        let mut graph = Graph::new(edges.clone(), 0);
        let Some(SolveOutcome::Mate(pv)) = solve_graph(&mut graph, buckets) else {
            panic!("buckets={buckets}: 詰みを返さない");
        };
        assert!(is_valid_graph_pv(&graph, 0, &pv), "buckets={buckets}: {pv:?}");
    }
}

/// 乱択グラフで最小不動点と一致し、打ち切り (停滞) も起きない
#[test]
fn agrees_with_fixed_point_on_random_graphs() {
    assert_fixed_point_on_random_graphs(3_000);
}

/// 停滞はまれな形のグラフでだけ起きるので、閾値の延長を変えるときはこちらも通す
#[test]
#[ignore]
fn agrees_with_fixed_point_on_many_random_graphs() {
    assert_fixed_point_on_random_graphs(30_000);
}

fn assert_fixed_point_on_random_graphs(cases: usize) {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x6A9F);
    let mut mates = 0;
    for case in 0..cases {
        // 節点 0..k が OR、k..2k が AND
        let k = rng.random_range(2..=8usize);
        let mut edges = vec![Vec::new(); 2 * k];
        let is_or: Vec<bool> = (0..2 * k).map(|v| v < k).collect();
        for (v, kids) in edges.iter_mut().enumerate() {
            for _ in 0..rng.random_range(0..=3) {
                let target = if v < k {
                    rng.random_range(k..2 * k)
                } else {
                    rng.random_range(0..k)
                };
                if !kids.contains(&(target as u32)) {
                    kids.push(target as u32);
                }
            }
        }
        let truth = Graph::new(edges.clone(), 0).mate_set(&is_or)[0];
        mates += usize::from(truth);
        for (buckets, delay) in [
            (1, 0),
            (2, 0),
            (3, 0),
            (4, 0),
            (256, 0),
            (1, 2),
            (4, 3),
            (256, 2),
        ] {
            let mut graph = Graph::new(edges.clone(), 0).with_delay(delay);
            match solve_graph(&mut graph, buckets) {
                Some(SolveOutcome::Mate(pv)) => {
                    assert!(truth, "case {case} b={buckets} delay={delay}: 偽の詰み {edges:?}");
                    assert!(is_valid_graph_pv(&graph, 0, &pv), "case {case}: {pv:?} {edges:?}");
                }
                Some(SolveOutcome::NoMate) => {
                    assert!(!truth, "case {case} b={buckets} delay={delay}: 偽の不詰 {edges:?}");
                }
                None => panic!(
                    "case {case} b={buckets} delay={delay}: 小さなグラフで打ち切り (停滞) {edges:?}"
                ),
            }
        }
    }
    assert!(mates > 100);
}

/// 確定値の表が新しい確定値を書かずに捨てると、同じ局面を証明し直し続けて止まらないグラフ
/// (1 bucket の表、初期値を見積もる探索)
#[test]
fn final_values_are_kept_when_the_final_bucket_is_full() {
    let edges: Vec<Vec<u32>> = vec![
        vec![9],
        vec![9, 7],
        vec![11],
        vec![8, 12, 7],
        vec![11, 7, 9],
        vec![13],
        vec![11, 9, 12],
        vec![],
        vec![6],
        vec![5, 1, 2],
        vec![4, 5],
        vec![4, 3],
        vec![5],
        vec![4, 2, 6],
    ];
    // 節点 0..7 が OR、7..14 が AND
    let is_or: Vec<bool> = (0..edges.len()).map(|v| v < 7).collect();
    let truth = Graph::new(edges.clone(), 0).mate_set(&is_or)[0];
    let mut graph = Graph::new(edges, 0);
    match solve_graph_in_mode::<true>(&mut graph, 1, 2_000_000) {
        Some(SolveOutcome::Mate(pv)) => {
            assert!(truth);
            assert!(is_valid_graph_pv(&graph, 0, &pv), "{pv:?}");
        }
        Some(SolveOutcome::NoMate) => assert!(!truth),
        None => panic!("打ち切り (停滞)"),
    }
}

/// 長さ `len` の一本道 (OR → AND → ...)。`mate_at_end` なら末端は詰みの AND 終端、
/// そうでなければ不詰の OR 終端 (`len` の偶奇で決まるので一致を確かめる)
fn chain_graph(len: usize, mate_at_end: bool) -> Vec<Vec<u32>> {
    let mut edges: Vec<Vec<u32>> = (0..len).map(|v| vec![v as u32 + 1]).collect();
    // 節点 len は len が奇数なら AND (子なし = 詰み)、偶数なら OR (子なし = 不詰)
    assert_eq!(len % 2 == 1, mate_at_end);
    edges.push(Vec::new());
    edges
}

/// 深さの上限を超える一本道: 詰みが上限の先にあれば Unknown、不詰が上限の先にあっても Unknown
/// (上限で打ち切った手順を根拠に不詰とは言わない)
#[test]
fn depth_limit_gives_unknown_not_no_mate() {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(|| {
            for mate_at_end in [true, false] {
                let len = MAX_DEPTH + 11 - usize::from(!mate_at_end);
                let mut graph = Graph::new(chain_graph(len, mate_at_end), 0);
                assert!(
                    solve_graph_with_limit(&mut graph, 1024, 0).is_none(),
                    "mate_at_end={mate_at_end}: 上限の先を読まずに結論を出した"
                );
            }
            // 上限より浅い一本道は解ける
            let mut graph = Graph::new(chain_graph(101, true), 0);
            let Some(SolveOutcome::Mate(pv)) = solve_graph_with_limit(&mut graph, 1024, 0) else {
                panic!("101 手の一本道が詰まない");
            };
            assert_eq!(pv.len(), 101);
            let mut graph = Graph::new(chain_graph(100, false), 0);
            assert!(matches!(
                solve_graph_with_limit(&mut graph, 1024, 0),
                Some(SolveOutcome::NoMate)
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}

/// 深さの上限を超える枝があっても、別の枝の短い詰みは見つける
#[test]
fn deep_branch_does_not_hide_a_short_mate() {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(|| {
            // 節点 0 (OR) → {1 (AND、深い一本道の入口), short (AND) }。short → s1 (OR) → s2 (AND、詰み)
            let mut edges = chain_graph(MAX_DEPTH + 10, false);
            let short = edges.len() as u32;
            edges[0].push(short);
            edges.push(vec![short + 1]);
            edges.push(vec![short + 2]);
            edges.push(Vec::new());
            let mut graph = Graph::new(edges, 0);
            let Some(SolveOutcome::Mate(pv)) = solve_graph_with_limit(&mut graph, 1024, 0) else {
                panic!("短い詰みを見つけられない");
            };
            assert_eq!(pv, vec![short, short + 1, short + 2]);
        })
        .unwrap()
        .join()
        .unwrap();
}

// ---------------------------------------------------------------------------
// 速度の計測 (release で手動実行)
// ---------------------------------------------------------------------------

/// 既知の詰将棋の解答時間・ノード数・nodes/s を出す
#[test]
#[ignore]
fn report_known_tsume_speed() {
    let stop = AtomicBool::new(false);
    let mut solver = DfpnSolver::new(256);
    let cases = KNOWN_TSUME.iter().copied().chain([(ZUKOU_001, 69)]);
    for (sfen, shortest) in cases {
        let mut pos = position(sfen);
        let start = Instant::now();
        let limits = MateLimits {
            nodes: 0,
            time_ms: 60_000,
        };
        let result = solver.solve(&mut pos, &limits, &stop, |_| {});
        let ms = start.elapsed().as_millis().max(1) as u64;
        let summary = match &result {
            MateResult::Mate(pv) => format!("mate {} 手 (最短 {shortest})", pv.len()),
            other => format!("{other:?}"),
        };
        println!(
            "{summary}  {ms} ms  nodes {}  {} knps  {sfen}",
            solver.nodes(),
            solver.nodes() / ms
        );
    }
}

/// 局面集を解いた結果の内訳・ノード数・時間を出す。
///
/// `DFPN_BENCH_SFEN` に 1 行 1 局面の SFEN ファイル (`#` で始まる行は読み飛ばす) を渡す。
/// 未指定なら詰将棋風の乱択局面を使う。各局面を手番そのままと、手番を反転した局面
/// (詰めろ判定の使い方) の両方で解く。`DFPN_BENCH_TIME_MS` は 1 局面の制限時間。
/// `DFPN_BENCH_OUT` を指定すると局面ごとの結果 (SFEN, 結果, 手順, ノード数, μs) を TSV で書く。
#[test]
#[ignore]
fn bench_positions() {
    let time_ms: u64 = std::env::var("DFPN_BENCH_TIME_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let lines: Vec<String> = match std::env::var("DFPN_BENCH_SFEN") {
        Ok(path) => std::fs::read_to_string(&path)
            .expect("局面ファイルを読めない")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.strip_prefix("sfen ").unwrap_or(l).to_string())
            .collect(),
        Err(_) => {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0xBE7C);
            let mut lines = Vec::new();
            while lines.len() < 2_000 {
                if let Some(pos) = random_tsume_position(&mut rng) {
                    let mut checks = Vec::new();
                    MateState::generate(&pos, true, &mut checks);
                    if !checks.is_empty() {
                        lines.push(pos.to_sfen());
                    }
                }
            }
            lines
        }
    };
    let mut sfens = Vec::new();
    for sfen in lines {
        if !position(&sfen).in_check() {
            let flipped = if sfen.contains(" b ") {
                sfen.replacen(" b ", " w ", 1)
            } else {
                sfen.replacen(" w ", " b ", 1)
            };
            sfens.push(flipped);
        }
        sfens.push(sfen);
    }

    let stop = AtomicBool::new(false);
    let mut solver = DfpnSolver::new(64);
    let limits = MateLimits { nodes: 0, time_ms };
    let (mut mate, mut nomate, mut unknown) = (0, 0, 0);
    let mut nodes = 0u64;
    let mut solved_ms = Vec::new();
    let mut rows = Vec::new();
    let start = Instant::now();
    for sfen in &sfens {
        let mut pos = position(sfen);
        let one = Instant::now();
        let result = solver.solve(&mut pos, &limits, &stop, |_| {});
        let micros = one.elapsed().as_micros() as u64;
        nodes += solver.nodes();
        let (tag, pv) = match &result {
            MateResult::Mate(pv) => {
                mate += 1;
                ("mate", pv_usi(pv))
            }
            MateResult::NoMate => {
                nomate += 1;
                ("nomate", String::new())
            }
            MateResult::Unknown | MateResult::Unsupported => {
                unknown += 1;
                ("unknown", String::new())
            }
        };
        if matches!(result, MateResult::Mate(_) | MateResult::NoMate) {
            solved_ms.push(micros);
        }
        rows.push(format!("{sfen}	{tag}	{pv}	{}	{micros}", solver.nodes()));
    }
    if let Ok(out) = std::env::var("DFPN_BENCH_OUT") {
        std::fs::write(
            &out,
            rows.join(
                "
",
            ) + "
",
        )
        .expect("結果を書けない");
    }
    let elapsed = start.elapsed().as_millis().max(1) as u64;
    solved_ms.sort_unstable();
    let pct = |p: usize| solved_ms.get(solved_ms.len() * p / 100).copied().unwrap_or(0);
    println!(
        "局面 {} (反転を含む)、制限 {time_ms} ms: mate {mate} / nomate {nomate} / unknown {unknown}",
        sfens.len()
    );
    println!(
        "合計 {elapsed} ms、nodes {nodes}、{} knps。判定できた局面の時間 (μs): 中央値 {} / 95% {} / 99% {} / 最大 {}",
        nodes / elapsed,
        pct(50),
        pct(95),
        pct(99),
        solved_ms.last().copied().unwrap_or(0)
    );
}

#[test]
fn solve_returns_position_with_board_effects_rebuilt() {
    let mut pos = position("4k4/9/4P4/9/9/9/9/9/4K4 b G 1");
    assert!(matches!(
        solve_in_mode(&mut pos, 1, 10_000, MateMode::Speed),
        MateResult::Mate(_)
    ));
    // 利きを維持しない feature 構成では比べるものが無い
    if !Position::should_update_board_effects() {
        return;
    }
    let fresh = position(&pos.to_sfen());
    for sq in crate::types::Square::all() {
        for c in [Color::Black, Color::White] {
            assert_eq!(pos.board_effect(c, sq), fresh.board_effect(c, sq));
        }
    }
}

/// 経路上の局面を通らずに `limit` 手以内に詰むか (攻め方の手番の `v`)。反復は詰まない扱い
fn graph_mate_within(edges: &[Vec<u32>], v: u32, limit: u16, path: &mut Vec<u32>) -> bool {
    if limit == 0 {
        return false;
    }
    path.push(v);
    let found = edges[v as usize].iter().any(|&reply| {
        if path.contains(&reply) {
            return false;
        }
        path.push(reply);
        let kids = &edges[reply as usize];
        let mated = kids.is_empty()
            || limit >= 3
                && kids.iter().all(|&next| {
                    !path.contains(&next) && graph_mate_within(edges, next, limit - 2, path)
                });
        path.pop();
        mated
    });
    path.pop();
    found
}

/// 最短手順モードで上限を変えながら同じ表で解き直しても、経路に依存する不詰の使い回しが上限・経路の
/// 違う局面を誤って不詰にしない
#[test]
fn length_limited_search_agrees_with_brute_force_on_random_graphs() {
    use super::search::{NodeArgs, ShortestTables};

    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x6AA0);
    let mut mates = 0;
    for case in 0..1_000 {
        let k = rng.random_range(2..=7usize);
        let mut edges = vec![Vec::new(); 2 * k];
        for (v, kids) in edges.iter_mut().enumerate() {
            for _ in 0..rng.random_range(0..=3) {
                let target = if v < k {
                    rng.random_range(k..2 * k)
                } else {
                    rng.random_range(0..k)
                };
                if !kids.contains(&(target as u32)) {
                    kids.push(target as u32);
                }
            }
        }
        let mut limits: Vec<u16> = (1..=11).step_by(2).collect();
        for i in (1..limits.len()).rev() {
            limits.swap(i, rng.random_range(0..=i));
        }
        let table = MateTable::with_buckets(rng.random_range(1..=8));
        let tables = ShortestTables::new();
        let mut scratch = Scratch::new();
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
        let mut searcher = Searcher::<_, false>::new(&table, &mut scratch, Color::Black, budget);
        searcher.enable_shortest(false, &tables);
        for root in 0..k as u32 {
            for &limit in &limits {
                let truth = graph_mate_within(&edges, root, limit, &mut Vec::new());
                mates += usize::from(truth);
                let mut graph = Graph::new(edges.clone(), root);
                let result = searcher
                    .search(&mut graph, NodeArgs::unbounded(0, true, limit), &mut 0)
                    .unwrap_or_else(|_| panic!("case {case}: 打ち切り {edges:?}"));
                assert_eq!(
                    result.is_proven(),
                    truth,
                    "case {case} root={root} limit={limit} {edges:?}"
                );
            }
        }
    }
    assert!(mates > 300);
}

/// グラフの各節点の最短の詰み手数 (詰まなければ `u16::MAX`)。番号が `k` 未満の節点が攻め方の局面
fn graph_mate_lens(edges: &[Vec<u32>], k: usize) -> Vec<u16> {
    let mut lens = vec![u16::MAX; edges.len()];
    loop {
        let mut changed = false;
        for v in 0..edges.len() {
            let kids = edges[v].iter().map(|&c| lens[c as usize]);
            let len = if v < k {
                kids.min().map_or(u16::MAX, |l| l.saturating_add(1))
            } else {
                kids.max().map_or(0, |l| l.saturating_add(1))
            };
            changed |= len != lens[v];
            lens[v] = len;
        }
        if !changed {
            return lens;
        }
    }
}

/// 正しい下界と誤った下界を混ぜた仮説は、全件を確かめられたときだけ全件が正しい。確かめられずに捨てた後の
/// 表は、仮説の下で書いた値の影響を受けない
#[test]
fn hypotheses_hold_only_when_all_are_verified() {
    use super::search::{NodeArgs, ShortestTables};

    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x6AA1);
    let (mut held, mut refuted, mut misled) = (0, 0, 0);
    let tables = ShortestTables::new();
    for case in 0..6_000 {
        let k = rng.random_range(3..=9usize);
        let mut edges = vec![Vec::new(); 2 * k];
        for (v, kids) in edges.iter_mut().enumerate() {
            // 攻め方の手を多く、受け方の応手を少なくして、手数の長い詰みを増やす
            let count = if v < k {
                rng.random_range(1..=4)
            } else {
                rng.random_range(0..=9usize).div_ceil(4)
            };
            for _ in 0..count {
                let side = if v < k { k..2 * k } else { 0..k };
                let target = rng.random_range(side) as u32;
                if !kids.contains(&target) {
                    kids.push(target);
                }
            }
        }
        let lens = graph_mate_lens(&edges, k);
        let table = MateTable::with_buckets(rng.random_range(1..=8));
        let mut scratch = Scratch::new();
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
        let mut searcher = Searcher::<_, false>::new(&table, &mut scratch, Color::Black, budget);
        searcher.enable_shortest(false, &tables);
        let mut mated = |v: usize, limit: u16| {
            let mut graph = Graph::new(edges.clone(), v as u32);
            searcher
                .search(&mut graph, NodeArgs::unbounded(0, v < k, limit), &mut 0)
                .unwrap_or_else(|_| panic!("case {case}: 打ち切り {edges:?}"))
                .is_proven()
        };
        for _ in 0..rng.random_range(0..3) {
            let v = rng.random_range(0..2 * k);
            let limit = 2 * rng.random_range(0..5) + u16::from(v < k);
            assert_eq!(mated(v, limit), lens[v] <= limit);
        }

        tables.begin_hypotheses();
        let false_rate = rng.random_range(0..5);
        let mut hypotheses = Vec::new();
        for (v, &len) in lens.iter().enumerate() {
            // 手数の偶奇をそろえた、正しい下界か、詰み手数以上の誤った下界
            let bound = if len == u16::MAX {
                2 * rng.random_range(0..6) + u16::from(v < k)
            } else if rng.random_range(0..10) < false_rate {
                len + 2 * rng.random_range(0..2)
            } else if len >= 2 {
                len - 2
            } else {
                continue;
            };
            if rng.random_range(0..3) != 0 {
                assert!(tables.pin(node_key(v as u32), bound));
                hypotheses.push((v, bound));
            }
        }
        for i in (1..hypotheses.len()).rev() {
            hypotheses.swap(i, rng.random_range(0..=i));
        }
        let all_true = hypotheses.iter().all(|&(v, bound)| lens[v] > bound);
        // 確かめられなかった後も残りを読み、仮説の下の値を表に広げる
        let mut verified = true;
        for &(v, bound) in &hypotheses {
            let refutes = mated(v, bound);
            verified &= !refutes;
            misled += usize::from(!refutes && lens[v] <= bound);
        }
        assert_eq!(verified, all_true, "case {case} {hypotheses:?} {edges:?}");
        if verified {
            held += 1;
        } else {
            refuted += 1;
            tables.discard_hypotheses();
        }
        for (v, &len) in lens.iter().enumerate() {
            for limit in (0..5).map(|n| 2 * n + u16::from(v < k)) {
                assert_eq!(mated(v, limit), len <= limit, "case {case} v={v} limit={limit}");
            }
        }
    }
    assert!(held > 1_000 && refuted > 1_000, "{held} {refuted}");
    // 誤った仮説の一部は、ほかの誤った仮説に頼って確かめられてしまう (1 件でも省くと結論が誤りうる)
    assert!(misled > 100, "{misled}");
}

#[test]
fn solver_constructors_preserve_default_and_explicit_power_search() {
    let new: fn(usize) -> DfpnSolver = DfpnSolver::new;
    let with_mode: fn(usize, MateMode) -> DfpnSolver = DfpnSolver::with_mode;
    let mut pos = position("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1");
    let limits = MateLimits {
        nodes: 1000,
        time_ms: 0,
    };
    let mut counts = Vec::new();
    for mut solver in [new(1), with_mode(1, MateMode::Power)] {
        assert_eq!(solver.nodes(), 0);
        let MateResult::Mate(line) =
            solver.solve(&mut pos, &limits, &AtomicBool::new(false), |_| {})
        else {
            panic!("expected mate");
        };
        assert_eq!(pv_usi(&line), "G*1b");
        counts.push(solver.nodes());
    }
    assert_eq!(counts[0], counts[1]);
}

#[test]
fn interrupted_mate_pv_verification_undoes_played_moves() {
    let mut pos = Position::new();
    pos.set_sfen("8k/9/6GR1/9/9/9/9/9/4K4 b G 1").unwrap();
    let line = ["2c1c", "1a2a", "G*2b"].map(|m| Move::from_usi(m).unwrap());
    assert!(super::is_valid_mate_pv(&mut pos, &line));
    let original = pos.to_sfen();
    let mut polls = 0;
    assert!(!super::check_mate_pv(&mut pos, &line, false, &mut Vec::new(), || {
        polls += 1;
        polls == 2
    }));
    assert_eq!(pos.to_sfen(), original);
}
