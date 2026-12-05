use std::hint::black_box;
use std::io::{self, BufRead};
use std::time::Instant;

use anyhow::{Result, ensure};
use rshogi_core::position::Position;
use rshogi_mcts::{Config, History, short_mate_for_game};

const MIDGAME: [&str; 3] = [
    "lr5nl/3g1k1s1/p1nsp1bp1/2pp1gp1p/P6N1/2P1PSP1P/2BP5/1SG1KG3/LN5RL w 3P2p 56",
    "l4r2l/4g1ks1/p1n1p1np1/2pps1p1p/P4p3/2PBP1P1P/1S1PS4/2GK1G3/LN5RL w BG3Pnp 68",
    "l4r2l/4g1ks1/p1n1p1np1/2p1sPp1p/P2p5/2P1PSP1P/1SBP5/1KG2G3/LN5RL b BG3Pnp 79",
];

fn main() -> Result<()> {
    let iterations = 20_000;
    let mut sfens = Vec::new();
    if std::env::args().nth(1).as_deref() == Some("--stdin") {
        for line in io::stdin().lock().lines() {
            let line = line?;
            if !line.trim().is_empty() {
                sfens.push(line);
            }
        }
        ensure!(!sfens.is_empty(), "expected SFEN positions on stdin");
    } else {
        sfens.extend(MIDGAME.map(String::from));
    }
    let mut pos = Position::new();
    for sfen in sfens {
        pos.set_sfen(sfen.trim())?;
        println!("{sfen}");
        let mut history = History::new(&pos);
        for plies in [3, 5] {
            let config = Config {
                leaf_mate_plies: plies,
                ..Config::default()
            };
            for _ in 0..500 {
                black_box(short_mate_for_game(&mut pos, &mut history, &config)?);
            }
            let start = Instant::now();
            let mut mates = 0;
            for _ in 0..iterations {
                mates += usize::from(
                    black_box(short_mate_for_game(&mut pos, &mut history, &config)?).is_some(),
                );
            }
            let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(iterations);
            println!("  {plies} ply: {us:.3} us/leaf ({iterations} probes, {mates} mates)");
        }
    }
    Ok(())
}
