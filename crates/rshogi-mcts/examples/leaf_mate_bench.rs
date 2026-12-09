use std::fs::{self, File};
use std::hint::black_box;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, PieceType};
use rshogi_mcts::LeafMateBenchmark;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .context("usage: leaf_mate_bench POSITIONS.sfen (off|cold|warm) PASSES [RESULTS.tsv]")?;
    let mode = args.next().context("expected cache mode")?;
    let passes: usize = args.next().context("expected pass count")?.parse()?;
    let result_path = args.next();
    ensure!(
        matches!(mode.as_str(), "off" | "cold" | "warm") && passes > 0 && args.next().is_none(),
        "invalid cache mode or pass count"
    );
    let input = fs::read_to_string(path)?;
    let lines: Vec<_> = input.lines().collect();
    ensure!(!lines.is_empty(), "expected at least one SFEN");

    let mut probe = LeafMateBenchmark::new(mode != "off")?;
    let mut expected = Vec::new();
    for pass in 0..passes + usize::from(mode == "warm") {
        if mode == "cold" && pass != 0 {
            probe = LeafMateBenchmark::new(true)?;
        }
        let mut elapsed = Duration::ZERO;
        let mut results = Vec::with_capacity(lines.len());
        for batch in lines.chunks(128) {
            let mut positions = Vec::with_capacity(batch.len());
            for sfen in batch {
                let mut pos = Position::new();
                pos.set_sfen(sfen)?;
                ensure!(
                    [Color::Black, Color::White]
                        .into_iter()
                        .all(|c| pos.pieces(c, PieceType::King).count() == 1),
                    "each side needs exactly one king: {sfen}"
                );
                ensure!(!pos.in_check(), "checked leaf: {sfen}");
                let history = LeafMateBenchmark::prepare(&mut pos)?;
                positions.push((pos, history));
            }
            let start = Instant::now();
            for (pos, history) in &mut positions {
                results.push(black_box(probe.probe(pos, history)));
            }
            elapsed += start.elapsed();
        }

        if pass == 0 {
            expected = results;
        } else {
            ensure!(results == expected, "mate results changed between passes");
        }
        if pass != 0 || mode != "warm" {
            println!("{} {:.1} ns/probe", mode, elapsed.as_secs_f64() * 1e9 / lines.len() as f64);
        }
    }
    let mut output = result_path.map(File::create).transpose()?.map(BufWriter::new);
    let mut checksum = 0xcbf2_9ce4_8422_2325u64;
    let mut mates = 0;
    for (index, result) in expected.into_iter().enumerate() {
        let value = result.map_or(0, |(mv, distance)| {
            mates += 1;
            (u64::from(mv.raw()) << 16) | u64::from(distance)
        });
        checksum = (checksum ^ value).wrapping_mul(0x100_0000_01b3);
        if let Some(output) = &mut output {
            if let Some((mv, distance)) = result {
                writeln!(output, "{}\t{}\t{distance}", index + 1, mv.to_usi())?;
            } else {
                writeln!(output, "{}\t-", index + 1)?;
            }
        }
    }
    if let Some(output) = &mut output {
        output.flush()?;
    }
    println!("{} positions, {mates} mates, checksum {checksum:016x}", lines.len());
    Ok(())
}
