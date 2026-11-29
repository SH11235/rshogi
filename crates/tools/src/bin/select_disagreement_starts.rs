use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Piece, PieceType};
use serde::Deserialize;
use tempfile::NamedTempFile;
use tools::packed_sfen::pack_position_hcp;

/// DL と深い探索の評価差が大きい順に開始局面を HCP へ書く。
#[derive(Parser)]
struct Cli {
    #[arg(long)]
    input: PathBuf,
    #[arg(long)]
    output: PathBuf,
    #[arg(long)]
    min_gap_cp: u32,
    #[arg(long)]
    limit: NonZeroUsize,
}

#[derive(Deserialize)]
struct Label {
    sfen: String,
    eval_dl: i32,
    eval_deep: i32,
}

fn select(
    input: impl BufRead,
    output: &mut impl Write,
    minimum: u32,
    limit: NonZeroUsize,
) -> Result<()> {
    let mut selected = BTreeMap::new();
    for (index, line) in input.lines().enumerate() {
        let label: Label =
            serde_json::from_str(&line?).with_context(|| format!("JSONL line {}", index + 1))?;
        let gap = label.eval_dl.abs_diff(label.eval_deep);
        let key = (Reverse(gap), index);
        if gap < minimum
            || (selected.len() == limit.get()
                && selected.last_key_value().is_some_and(|(worst, _)| key >= *worst))
        {
            continue;
        }
        let mut position = Position::new();
        position
            .set_sfen(&label.sfen)
            .with_context(|| format!("SFEN at line {}", index + 1))?;
        ensure!(
            [Color::Black, Color::White]
                .into_iter()
                .all(|side| position.piece_on(position.king_square(side))
                    == Piece::new(side, PieceType::King)),
            "HCP requires both kings at line {}",
            index + 1
        );
        if selected.len() == limit.get() {
            selected.pop_last();
        }
        selected.insert(key, pack_position_hcp(&position));
    }
    ensure!(!selected.is_empty(), "no positions met the evaluation gap");
    for hcp in selected.values() {
        output.write_all(hcp)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    ensure!(!cli.output.try_exists()?, "output already exists");
    let input = BufReader::new(File::open(&cli.input)?);
    let parent = cli
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    select(input, &mut writer, cli.min_gap_cp, cli.limit)?;
    writer.flush()?;
    drop(writer);
    file.persist_noclobber(cli.output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_largest_absolute_gaps_breaking_ties_by_input_order() -> Result<()> {
        let mut input = String::new();
        let mut records = Vec::new();
        for (king, score) in [("K8", 9), ("1K7", -10), ("2K6", 10), ("3K5", 18)] {
            let sfen = format!("4k4/9/9/9/9/9/9/9/{king} b - 37");
            let mut pos = Position::new();
            pos.set_sfen(&sfen)?;
            records.push(pack_position_hcp(&pos));
            input.push_str(
                &serde_json::json!({"sfen":sfen,"eval_dl":score,"eval_deep":0}).to_string(),
            );
            input.push('\n');
        }
        for _ in 0..2 {
            let mut output = Vec::new();
            select(input.as_bytes(), &mut output, 10, NonZeroUsize::new(2).unwrap())?;
            assert_eq!(output, [records[3], records[1]].concat());
        }
        assert!(select(input.as_bytes(), &mut Vec::new(), 19, NonZeroUsize::MIN).is_err());
        let missing_king = r#"{"sfen":"4k4/9/9/9/9/9/9/9/9 w - 1","eval_dl":9,"eval_deep":0}"#;
        assert!(select(missing_king.as_bytes(), &mut Vec::new(), 1, NonZeroUsize::MIN).is_err());
        Ok(())
    }
}
