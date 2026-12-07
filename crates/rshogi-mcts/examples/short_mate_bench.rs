use std::hint::black_box;
use std::io::{self, BufRead};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_mcts::{Config, History, short_mate_for_game};

const MIDGAME: [&str; 3] = [
    "lr5nl/3g1k1s1/p1nsp1bp1/2pp1gp1p/P6N1/2P1PSP1P/2BP5/1SG1KG3/LN5RL w 3P2p 56",
    "l4r2l/4g1ks1/p1n1p1np1/2pps1p1p/P4p3/2PBP1P1P/1S1PS4/2GK1G3/LN5RL w BG3Pnp 68",
    "l4r2l/4g1ks1/p1n1p1np1/2p1sPp1p/P2p5/2P1PSP1P/1SBP5/1KG2G3/LN5RL b BG3Pnp 79",
];

fn main() -> Result<()> {
    let mut from_stdin = false;
    let mut derived = false;
    let mut positions_only = false;
    let mut history_window_rules = false;
    let mut iterations = 100;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stdin" => from_stdin = true,
            "--derived" => derived = true,
            "--positions-only" => positions_only = true,
            "--history-window-rules" => history_window_rules = true,
            "--iterations" => {
                iterations = args.next().context("missing iteration count")?.parse()?
            }
            _ => anyhow::bail!("unknown argument {arg}"),
        }
    }
    ensure!(iterations > 0, "expected a positive iteration count");
    let roots = if from_stdin {
        io::stdin().lock().lines().collect::<io::Result<Vec<_>>>()?
    } else {
        MIDGAME.map(String::from).into()
    };
    let mut cases = Vec::new();
    for sfen in roots.iter().map(|line| line.trim()).filter(|line| !line.is_empty()) {
        let mut root = Position::new();
        root.set_sfen(sfen)?;
        cases.push((0, root.clone(), History::new(&root)));
        if !derived {
            continue;
        }
        for path in 0..8u64 {
            let mut pos = root.clone();
            let mut history = History::new(&pos);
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
                history.push(&pos);
                if ply >= 2 {
                    cases.push((ply, pos.clone(), history.clone()));
                }
            }
        }
    }
    ensure!(!cases.is_empty(), "expected SFEN positions");
    if positions_only {
        for (_, pos, _) in cases {
            println!("{}", pos.to_sfen());
        }
        return Ok(());
    }
    for plies in [1, 3, 5] {
        let mut elapsed = std::time::Duration::ZERO;
        let config = Config {
            leaf_mate_plies: plies,
            history_window_repetition: history_window_rules,
            max_game_ply: if history_window_rules {
                100_000
            } else {
                Config::default().max_game_ply
            },
            ..Config::default()
        };
        for (index, (ply, pos, history)) in cases.iter_mut().enumerate() {
            let answer = short_mate_for_game(pos, history, &config)?;
            println!(
                "{plies}\t{index}\t{ply}\t{}",
                answer.map_or_else(
                    || "-".into(),
                    |(mv, distance)| format!("{}:{distance}", mv.to_usi()),
                )
            );
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(short_mate_for_game(pos, history, &config)?);
            }
            elapsed += start.elapsed();
        }
        let calls = iterations * cases.len();
        eprintln!(
            "{plies} ply: {:.3} us/probe ({calls} probes, {} positions)",
            elapsed.as_secs_f64() * 1e6 / calls as f64,
            cases.len()
        );
    }
    Ok(())
}
