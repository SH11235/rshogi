use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use serde::Serialize;
use tools::hcpe3::{
    excluded_by_recent_repetition, find_legal_move, read_game_header, read_move_header,
    skip_candidates, start_position,
};
use tools::packed_sfen::hcpe_result_to_stm;

#[derive(Parser)]
#[command(about = "HCPE3 原本ごとに評価値の尺度を最小二乗で当てはめる")]
struct Args {
    #[arg(required = true, value_name = "HCPE3")]
    inputs: Vec<PathBuf>,
}

const LIMIT: i32 = 30_000;

#[derive(Serialize, Debug)]
struct Fit {
    a: Option<f64>,
    inverse_a: Option<f64>,
    samples: u64,
    draw_rate: Option<f64>,
}

fn fit(counts: &[[u64; 3]]) -> Fit {
    let mut samples = 0;
    let mut draws = 0;
    let mut bins = Vec::new();
    for (index, &[loss, draw, win]) in counts.iter().enumerate() {
        let n = loss + draw + win;
        samples += n;
        draws += draw;
        let score = index as i32 - LIMIT;
        if n != 0 && score != 0 {
            bins.push((f64::from(score), n as f64, (win as f64 + 0.5 * draw as f64) / n as f64));
        }
    }
    let loss = |log_a: f64| -> f64 {
        let a = log_a.exp();
        bins.iter()
            .map(|&(score, n, target)| {
                let prediction = 1.0 / (1.0 + (-score / a).exp());
                n * (prediction - target).powi(2)
            })
            .sum()
    };
    // 両端はすべての非零評価値が飽和する極限と、予測が 0.5 になる極限。
    let mut best_loss = loss(f64::NEG_INFINITY).min(loss(f64::INFINITY));
    let mut a = None;
    let mut left = loss(-6.0);
    let mut middle = loss(-5.5);
    for i in -10..=80 {
        let upper = f64::from(i) * 0.5;
        let right = loss(upper);
        if middle < left && middle <= right {
            let (mut lo, mut hi) = (upper - 1.0, upper);
            for _ in 0..72 {
                let third = (hi - lo) / 3.0;
                if loss(lo + third) < loss(hi - third) {
                    hi -= third;
                } else {
                    lo += third;
                }
            }
            let optimum = (lo + hi) / 2.0;
            let error = loss(optimum);
            if error < best_loss {
                best_loss = error;
                a = Some(optimum.exp());
            }
        }
        left = middle;
        middle = right;
    }
    Fit {
        a,
        inverse_a: a.map(f64::recip),
        samples,
        draw_rate: (samples > 0).then_some(draws as f64 / samples as f64),
    }
}

fn histogram(mut input: impl Read) -> Result<Vec<[u64; 3]>> {
    let mut counts = vec![[0; 3]; (2 * LIMIT) as usize];
    while let Some(header) = read_game_header(&mut input)? {
        let mut position = start_position(&header.hcp)?;
        position.try_reserve_move_history(usize::from(header.move_count))?;
        let mut legal = MoveList::new();
        for ply in 0..header.move_count {
            let info = read_move_header(&mut input)?;
            anyhow::ensure!(
                usize::from(info.candidate_count) <= tools::hcpe3::MAX_LEGAL_MOVES,
                "候補手数が合法手数の上限を超えています"
            );
            skip_candidates(&mut input, info.candidate_count)?;
            legal.set_len(0);
            generate_legal_all(&position, &mut legal);
            let selected = find_legal_move(&legal, info.move16)
                .with_context(|| format!("{} 手目の実着手が非合法です", ply + 1))?;
            let side = position.side_to_move();
            position.do_move(selected, position.gives_check(selected));
            let score = i32::from(info.eval);
            if info.candidate_count > 0
                && score.abs() < LIMIT
                && !excluded_by_recent_repetition(&position)
            {
                let result = hcpe_result_to_stm(header.result, side).context("不正な勝敗")?;
                counts[(score + LIMIT) as usize][(result + 1) as usize] += 1;
            }
        }
    }
    Ok(counts)
}

fn main() -> Result<()> {
    let mut out = io::stdout().lock();
    for input in Args::parse().inputs {
        let counts = File::open(&input)
            .map_err(anyhow::Error::from)
            .and_then(|file| histogram(BufReader::new(file)))
            .with_context(|| input.display().to_string())?;
        let result = fit(&counts);
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({ "source": input.to_string_lossy(), "a": result.a, "inverse_a": result.inverse_a, "samples": result.samples, "draw_rate": result.draw_rate }),
        )?;
        writeln!(out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_known_scale_and_repeats_exactly() {
        let mut counts = vec![[0; 3]; (2 * LIMIT) as usize];
        for score in [-1000, -500, -200, 200, 500, 1000] {
            let win = (100000.0 / (1.0 + (-f64::from(score) / 400.0).exp())).round() as u64;
            counts[(score + LIMIT) as usize] = [100000 - win, 0, win];
        }
        let result = fit(&counts);
        assert!((result.a.unwrap() - 400.0).abs() < 0.1);
        assert_eq!(
            serde_json::to_vec(&result).unwrap(),
            serde_json::to_vec(&fit(&counts)).unwrap()
        );
        assert_eq!(result.samples, 600000);
    }

    #[test]
    fn replays_skipped_plies_and_counts_outcomes_from_the_mover_side() {
        use rshogi_core::{position::Position, types::Move};
        use tools::packed_sfen::{move_to_hcpe_move16, pack_position_hcp};
        let mut pos = Position::new();
        pos.set_hirate();
        let moves = [
            ("5i5h", 200i16, 1u16),
            ("5a5b", -200, 1),
            ("5h5i", 0, 0),
            ("5b5a", 333, 1),
            ("7g7f", -30000, 1),
            ("3c3d", 30000, 1),
            ("2g2f", 29999, 1),
        ];
        let mut bytes = pack_position_hcp(&pos).to_vec();
        bytes.extend_from_slice(&(moves.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&[1, 0]);
        for (m, score, n) in moves {
            let code = move_to_hcpe_move16(Move::from_usi(m).unwrap()).to_le_bytes();
            bytes.extend_from_slice(&code);
            bytes.extend_from_slice(&score.to_le_bytes());
            bytes.extend_from_slice(&n.to_le_bytes());
            if n != 0 {
                bytes.extend_from_slice(&code);
                bytes.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        let counts = histogram(&bytes[..]).unwrap();
        assert_eq!(counts[(LIMIT + 200) as usize], [0, 0, 1]);
        assert_eq!(counts[(LIMIT - 200) as usize], [1, 0, 0]);
        assert_eq!(counts[(LIMIT + 29999) as usize], [0, 0, 1]);
        assert_eq!(fit(&counts).samples, 3);
        bytes[34] = 0;
        assert_eq!(fit(&histogram(&bytes[..]).unwrap()).draw_rate, Some(1.0));
        bytes.pop();
        assert!(histogram(&bytes[..]).is_err());
    }

    #[test]
    fn reports_unidentifiable_scales_without_a_spurious_coefficient() {
        let mut counts = vec![[0; 3]; (2 * LIMIT) as usize];
        assert_eq!(fit(&counts).draw_rate, None);
        counts[LIMIT as usize] = [2, 3, 0];
        assert_eq!(fit(&counts).a, None);
        counts[(LIMIT + 100) as usize] = [0, 0, 10];
        assert_eq!(fit(&counts).a, None);
        counts[(LIMIT + 100) as usize] = [5, 0, 5];
        assert_eq!(fit(&counts).a, None);
    }
}
