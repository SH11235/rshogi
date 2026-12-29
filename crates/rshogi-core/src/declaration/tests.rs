use std::time::Duration;

use rand::seq::IteratorRandom;
use rand::{Rng, SeedableRng};
use rand_xoshiro::Xoroshiro128Plus;

use super::dfpn::Solver;
use super::estimate::{has_legal_move, legal_moves, play, points_on};
use super::*;
use crate::eval::material::test_support::{MaterialGuard, lock_material};

const RULE: EnteringKingRule = EnteringKingRule::Point27;
/// 先手は駒も点も足りていて、玉を 1 段進めれば次に宣言できる。
const ONE_STEP: &str = "+P+P+P+P+P+P+P+P+P/+P8/9/4K4/9/9/9/9/4k4 b 2R2B 1";
/// 先手の玉は敵陣にいて、あと 2 枚を打てば宣言できる。後手は飛車で受けられる。
const TWO_DROPS: &str = "+P+P+P+P1+P+P+P+P/4K4/9/9/9/9/9/9/4k4 b R2B4G5Pr 1";

fn position(sfen: &str) -> Position {
    let mut pos = Position::new();
    pos.set_sfen(sfen).unwrap();
    pos
}

fn options(rule: EnteringKingRule) -> DeclarationOptions {
    DeclarationOptions {
        threads: 1,
        hash_mb: 4,
        rule,
        max_moves: 512,
        tune_params: SearchTuneParams::default(),
        network: None,
    }
}

/// 返り値を持つ間、駒得評価を使う。探索が終わるまで手放さないこと。
fn use_material() -> MaterialGuard {
    let guard = lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    guard
}

fn solve(pos: &Position, who: Color, options: &DeclarationOptions) -> DeclarationResult {
    let _material = use_material();
    let deadline = Instant::now() + Duration::from_secs(30);
    DeclarationSearch::new().search(
        pos,
        who,
        options,
        Some(deadline),
        &AtomicBool::new(false),
        &mut |_| {},
    )
}

fn proven(pos: &Position) -> (Goal, KeyMap<Win>) {
    let goal = Goal::new(pos, pos.side_to_move(), RULE).unwrap();
    let halt = AtomicBool::new(false);
    let mut solver = Solver::new(goal, &[], &halt, false);
    assert!(solver.solve_slice(&mut pos.clone(), (10, 1)));
    (goal, solver.wins)
}

fn verify(
    pos: &Position,
    goal: Goal,
    wins: &KeyMap<Win>,
    banned: &[u64],
    threads: usize,
) -> Result<u16, Failure> {
    Verifier::new(goal, banned, wins, &AtomicBool::new(false)).run(pos, threads)
}

#[test]
fn halted_solver_does_not_replay_a_win() {
    let solved = position("+P+P+P+P+P+P+P+P+P/+P8/9/4K4/9/9/9/9/4k4 b 2R2B 1");
    let mut similar = position("+P+P+P+P+P+P+P+P+P/+P8/9/4K4/9/9/9/9/3k5 b 2R2B 1");
    let goal = Goal::new(&solved, Color::Black, RULE).unwrap();
    for halted in [false, true] {
        let halt = AtomicBool::new(false);
        let mut solver = Solver::new(goal, &[], &halt, false);
        assert!(solver.solve_slice(&mut solved.clone(), (10, 1)));
        halt.store(halted, Ordering::Relaxed);
        assert_eq!(solver.replay(&mut similar, &solved).is_some(), !halted);
    }
}

#[test]
fn finds_whether_any_move_is_legal() {
    for sfen in [
        ONE_STEP,
        "4k4/9/9/9/9/9/9/9/4K4 b - 1",
        "4k4/9/9/9/9/9/9/9/4K4 b G 1",
        // 王手を受けられない玉。持駒があっても指せる手は無い。
        "4k4/4G4/4P4/9/9/9/9/9/4K4 w - 1",
        "4k4/4G4/4P4/9/9/9/9/9/4K4 w rbgs 1",
        // 王手ではないが、動ける駒が無い玉。
        "k8/2G6/1G7/9/9/9/9/9/4K4 w - 1",
        "k8/2G6/1G7/9/9/9/9/9/4K4 w s 1",
    ] {
        let pos = position(sfen);
        assert_eq!(has_legal_move(&pos), !legal_moves(&pos).is_empty(), "{sfen}");
    }
}

#[test]
fn declares_at_the_root() {
    let pos = position("+P+P+P+P+P+P+P+P+P/+P3K4/9/9/9/9/9/9/4k4 b 2R2B 1");
    assert_eq!(
        solve(&pos, Color::Black, &options(RULE)),
        DeclarationResult::Win {
            line: vec![Move::WIN],
            plies: 0
        }
    );
}

#[test]
fn enters_and_declares() {
    let pos = position(ONE_STEP);
    let DeclarationResult::Win { line, plies } = solve(&pos, Color::Black, &options(RULE)) else {
        panic!("not proven");
    };
    assert_eq!(plies, 2);
    assert_eq!(line.len(), 3);
    assert_eq!(line[2], Move::WIN);
}

#[test]
fn proves_for_the_side_not_to_move() {
    let mut pos = position(ONE_STEP);
    let mv = Move::from_usi("5d5c").and_then(|mv| pos.to_move(mv)).unwrap();
    play(&mut pos, mv);
    let DeclarationResult::Win { line, plies } = solve(&pos, Color::Black, &options(RULE)) else {
        panic!("not proven");
    };
    assert_eq!(plies, 1);
    assert_eq!(line.last(), Some(&Move::WIN));
}

#[test]
fn counts_checkmate_as_a_win() {
    let pos = position("4k4/9/4P4/9/9/9/9/9/4K4 b G 1");
    let DeclarationResult::Win { line, .. } = solve(&pos, Color::Black, &options(RULE)) else {
        panic!("not proven");
    };
    assert_eq!(line.len(), 1);
    assert_eq!(line[0].to_usi(), "G*5b");
}

#[test]
fn several_threads_agree_on_a_defended_position() {
    let pos = position(TWO_DROPS);
    for threads in [1, 4] {
        let options = DeclarationOptions {
            threads,
            ..options(RULE)
        };
        assert!(
            matches!(solve(&pos, Color::Black, &options), DeclarationResult::Win { .. }),
            "threads={threads}"
        );
    }
}

#[test]
fn unsupported_rules_and_positions() {
    let pos = position(ONE_STEP);
    for rule in [EnteringKingRule::None, EnteringKingRule::TryRule] {
        assert_eq!(solve(&pos, Color::Black, &options(rule)), DeclarationResult::Unsupported);
    }
    let without_king = position("+P+P+P+P+P+P+P+P+P/+P8/9/9/9/9/9/9/4k4 b 2R2B 1");
    assert_eq!(
        solve(&without_king, Color::Black, &options(RULE)),
        DeclarationResult::Unsupported
    );
}

#[test]
fn stop_request_ends_the_search() {
    let pos = position(ONE_STEP);
    let result = DeclarationSearch::new().search(
        &pos,
        Color::Black,
        &options(RULE),
        None,
        &AtomicBool::new(true),
        &mut |_| {},
    );
    assert_eq!(result, DeclarationResult::Unknown);
}

#[test]
fn later_moves_reuse_the_proof() {
    let _material = use_material();
    let mut pos = position(TWO_DROPS);
    let mut search = DeclarationSearch::new();
    let mut run = |pos: &Position| {
        let result = search.search(
            pos,
            Color::Black,
            &options(RULE),
            Some(Instant::now() + Duration::from_secs(30)),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        let DeclarationResult::Win { line, plies } = result else {
            panic!("not proven");
        };
        (line, plies, search.has_proof_for(pos))
    };
    let (line, first_plies, known) = run(&pos);
    assert!(known);
    play(&mut pos, line[0]);
    play(&mut pos, line[1]);
    let (_, plies, known) = run(&pos);
    assert!(known);
    assert!(plies < first_plies);
}

#[test]
fn interrupted_check_keeps_the_proof() {
    let _material = use_material();
    let pos = position(TWO_DROPS);
    let mut search = DeclarationSearch::new();
    let (goal, wins) = proven(&pos);
    search.proof = Some(Proof { goal, wins });
    let stop = AtomicBool::new(false);
    let nodes = AtomicU64::new(0);
    let mut on_progress = |_| {};
    let mut control = Control {
        stop: &stop,
        start: Instant::now(),
        deadline: Some(Instant::now()),
        nodes: &nodes,
        next_progress: PROGRESS_INTERVAL,
        on_progress: &mut on_progress,
    };
    let result = search.search_with(&pos, goal, &[], &options(RULE), &mut control);
    assert_eq!(result, DeclarationResult::Unknown);
    assert!(search.has_proof_for(&pos));
}

#[test]
fn progress_counts_positions_during_the_search() {
    let _material = use_material();
    let mut pos = Position::new();
    pos.set_hirate();
    let stop = AtomicBool::new(false);
    let mut nodes = 0;
    let options = DeclarationOptions {
        threads: 2,
        ..options(RULE)
    };
    let result = DeclarationSearch::new().search(
        &pos,
        Color::Black,
        &options,
        Some(Instant::now() + Duration::from_secs(60)),
        &stop,
        &mut |progress| {
            nodes = progress.nodes;
            stop.store(nodes > 0, Ordering::Release);
        },
    );
    // 候補が尽きて先に終わることもある。
    assert!(nodes > 0 || result == DeclarationResult::NotFound);
}

#[test]
fn panic_in_the_progress_callback_ends_the_search() {
    let _material = use_material();
    let mut pos = Position::new();
    pos.set_hirate();
    let stop = AtomicBool::new(false);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let goal = Goal::new(&pos, Color::Black, RULE).unwrap();
        let nodes = AtomicU64::new(0);
        let mut on_progress = |_| std::panic::panic_any("callback");
        let mut control = Control {
            stop: &stop,
            start: Instant::now(),
            deadline: None,
            nodes: &nodes,
            next_progress: Duration::ZERO,
            on_progress: &mut on_progress,
        };
        DeclarationSearch::new().search_with(&pos, goal, &[], &options(RULE), &mut control)
    }));
    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"callback"));
}

#[test]
fn verifier_rejects_damaged_records() {
    let pos = position(TWO_DROPS);
    let (goal, wins) = proven(&pos);
    for threads in [1, 3] {
        assert!(verify(&pos, goal, &wins, &[], threads).is_ok());
    }
    let root = wins[&pos.key()];
    let mut child = pos.clone();
    play(&mut child, root.mv);

    let mut missing = wins.clone();
    missing.remove(&child.key());
    let mut flat = wins.clone();
    flat.insert(child.key(), root);
    let mut wrong_move = wins.clone();
    let other = legal_moves(&pos)
        .iter()
        .copied()
        .find(|&mv| !wins.contains_key(&pos.key_after(mv)))
        .unwrap();
    wrong_move.insert(pos.key(), Win { mv: other, ..root });
    for damaged in [missing, flat, wrong_move] {
        for threads in [1, 3] {
            assert_eq!(verify(&pos, goal, &damaged, &[], threads), Err(Failure::Broken));
        }
    }
    assert_eq!(verify(&pos, goal, &wins, &[child.key()], 1), Err(Failure::Broken));
}

#[test]
fn proof_longer_than_the_move_limit_is_rejected() {
    let pos = position(ONE_STEP);
    let (goal, wins) = proven(&pos);
    let stop = AtomicBool::new(false);
    let mut on_progress = |_| {};
    let nodes = AtomicU64::new(0);
    let mut run = |max_moves| {
        let mut control = Control {
            stop: &stop,
            start: Instant::now(),
            deadline: None,
            nodes: &nodes,
            next_progress: PROGRESS_INTERVAL,
            on_progress: &mut on_progress,
        };
        let check = Check {
            root: &pos,
            banned: &[],
            max_moves,
            threads: 1,
        };
        check.run(goal, &wins, &mut control)
    };
    // 1 手目の局面から 2 手で宣言できるので、宣言は 3 手目の局面で行う。
    assert!(run(3).is_ok());
    assert!(run(0).is_ok());
    assert_eq!(run(2), Err(Failure::Broken));
}

#[test]
fn positions_seen_three_times_are_avoided() {
    let mut pos = position(ONE_STEP);
    let cycle = ["5d6d", "5i6i", "6d5d", "6i5i"];
    let step = |pos: &mut Position, usi: &str| {
        let mv = Move::from_usi(usi).and_then(|mv| pos.to_move(mv)).unwrap();
        play(pos, mv);
    };
    for _ in 0..2 {
        for usi in cycle {
            step(&mut pos, usi);
        }
    }
    // 根だけが 3 回目なので、避ける局面は無い。
    assert_eq!(repeated_positions(&pos), Some(Vec::new()));
    let root = pos.key();
    step(&mut pos, "5d5c");
    assert_eq!(repeated_positions(&pos), Some(vec![root]));
    pos.undo_move(Move::from_usi("5d5c").and_then(|mv| position(ONE_STEP).to_move(mv)).unwrap());
    for usi in cycle {
        step(&mut pos, usi);
    }
    assert_eq!(repeated_positions(&pos), None);
}

#[test]
fn feature_updates_match_recomputation() {
    let mut rng = Xoroshiro128Plus::seed_from_u64(0x5eed);
    let starts = [ONE_STEP, TWO_DROPS];
    for game in 0..200 {
        let mut pos = if game % 4 < 2 {
            position(starts[game % 4])
        } else {
            let mut pos = Position::new();
            pos.set_hirate();
            pos
        };
        for _ in 0..rng.random_range(1..150) {
            let moves = legal_moves(&pos);
            for who in [Color::Black, Color::White] {
                let goal = Goal::new(&pos, who, RULE).unwrap();
                let before = goal.features(&pos);
                for &mv in moves.iter() {
                    let captured = points_on(&pos, mv.to());
                    let expected = if pos.side_to_move() == who {
                        goal.after_own_move(&pos, before, mv, captured)
                    } else if captured > 0 {
                        goal.after_capture(before, mv.to(), captured)
                    } else {
                        before
                    };
                    let declares =
                        pos.side_to_move() != who && goal.declares_after_reply(&pos, before, mv);
                    let opponent = pos.side_to_move() != who;
                    play(&mut pos, mv);
                    assert_eq!(goal.features(&pos), expected, "{} {}", pos.to_sfen(), mv.to_usi());
                    if opponent {
                        assert_eq!(goal.declares(&pos), declares, "{}", pos.to_sfen());
                    }
                    pos.undo_move(mv);
                }
            }
            let Some(&mv) = moves.iter().choose(&mut rng) else {
                break;
            };
            play(&mut pos, mv);
        }
    }
}

#[test]
fn game_search_starts_only_near_a_declaration() {
    let near = position(TWO_DROPS);
    assert!(worth_searching(&near, RULE, 1_500));
    assert!(!worth_searching(&near, RULE, 1_499));
    assert!(!worth_searching(&near, EnteringKingRule::TryRule, 3_000));
    // 玉がまだ敵陣に入っていない
    assert!(!worth_searching(&position(ONE_STEP), RULE, 3_000));
}
