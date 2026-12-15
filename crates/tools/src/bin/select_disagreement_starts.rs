use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use rshogi_core::position::Position;
use rshogi_dl::features::winrate_to_cp;
use serde::Deserialize;
use tempfile::NamedTempFile;
use tools::packed_sfen::pack_position_hcp;
use tools::position_rules::validate_position;

/// DL と深い探索の評価差が大きい順に開始局面を HCP か `position sfen` 行へ書く。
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
    /// 出力の形式。`hcp` は 1 局面 32 byte の HCP、`position` は 1 行 1 局面の
    /// `position sfen ...` (gensfen の `--startpos-file` がそのまま読む形)。
    #[arg(long, value_enum, default_value_t = OutputFormat::Hcp)]
    output_format: OutputFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Hcp,
    Position,
}

enum Record {
    Hcp([u8; 32]),
    Position(String),
}

impl Record {
    fn new(position: &Position, format: OutputFormat) -> Self {
        match format {
            OutputFormat::Hcp => Self::Hcp(pack_position_hcp(position)),
            OutputFormat::Position => {
                Self::Position(format!("position sfen {}\n", position.to_sfen()))
            }
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Hcp(hcp) => hcp,
            Self::Position(line) => line.as_bytes(),
        }
    }
}

#[derive(Deserialize)]
struct Label {
    sfen: String,
    eval_dl: i32,
    eval_deep: i32,
    mate_deep: Option<i32>,
    eval_band: Option<String>,
}

fn select(
    input: impl BufRead,
    output: &mut impl Write,
    minimum: u32,
    limit: NonZeroUsize,
    format: OutputFormat,
) -> Result<()> {
    let lower = winrate_to_cp(0.0, 600.0);
    let upper = winrate_to_cp(1.0, 600.0);
    let mut selected = BTreeMap::new();
    for (index, line) in input.lines().enumerate() {
        let label: Label =
            serde_json::from_str(&line?).with_context(|| format!("JSONL line {}", index + 1))?;
        if label.mate_deep.is_some() || label.eval_band.as_deref() == Some("mate") {
            continue;
        }
        let gap = label.eval_dl.clamp(lower, upper).abs_diff(label.eval_deep.clamp(lower, upper));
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
        if let Some((kind, reason)) = validate_position(&position) {
            anyhow::bail!("SFEN at line {}: {kind}: {reason}", index + 1);
        }
        if selected.len() == limit.get() {
            selected.pop_last();
        }
        selected.insert(key, Record::new(&position, format));
    }
    ensure!(!selected.is_empty(), "no positions met the evaluation gap");
    for record in selected.values() {
        output.write_all(record.bytes())?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    ensure!(!cli.output.try_exists()?, "output already exists");
    let input = BufReader::new(
        File::open(&cli.input).with_context(|| format!("open {}", cli.input.display()))?,
    );
    let parent = cli
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    select(input, &mut writer, cli.min_gap_cp, cli.limit, cli.output_format)?;
    writer.flush()?;
    drop(writer);
    file.as_file().sync_all()?;
    file.persist_noclobber(cli.output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mate_labels_and_saturation_do_not_displace_disagreements() -> Result<()> {
        let input = r#"{"sfen":"4k4/9/9/9/9/9/9/9/K8 b - 1","eval_dl":0,"eval_deep":30000,"mate_deep":-3}
{"sfen":"4k4/9/9/9/9/9/9/9/1K7 b - 1","eval_dl":0,"eval_deep":-30000,"eval_band":"mate"}
{"sfen":"4k4/9/9/9/9/9/9/9/2K6 b - 1","eval_dl":4144,"eval_deep":20000}
{"sfen":"4k4/9/9/9/9/9/9/9/3K5 b - 1","eval_dl":-20000,"eval_deep":-4144}
{"sfen":"4k4/9/9/9/9/9/9/9/4K4 b - 1","eval_dl":500,"eval_deep":0}"#;
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut output = Vec::new();
        select(input.as_bytes(), &mut output, 400, NonZeroUsize::MIN, OutputFormat::Hcp)?;
        assert_eq!(output, pack_position_hcp(&pos));
        Ok(())
    }

    #[test]
    fn only_the_side_to_move_may_be_in_check() -> Result<()> {
        let input = r#"{"sfen":"4k4/9/9/9/4R4/9/9/9/4K4 b - 1","eval_dl":600,"eval_deep":0}"#;
        let mut output = Vec::new();
        let error =
            select(input.as_bytes(), &mut output, 400, NonZeroUsize::MIN, OutputFormat::Hcp)
                .unwrap_err();
        assert!(error.to_string().contains("enemy_in_check"));
        select(
            input.replace(" b ", " w ").as_bytes(),
            &mut output,
            400,
            NonZeroUsize::MIN,
            OutputFormat::Hcp,
        )?;
        assert_eq!(output.len(), 32);
        Ok(())
    }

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
            select(
                input.as_bytes(),
                &mut output,
                10,
                NonZeroUsize::new(2).unwrap(),
                OutputFormat::Hcp,
            )?;
            assert_eq!(output, [records[3], records[1]].concat());
        }
        assert!(
            select(input.as_bytes(), &mut Vec::new(), 19, NonZeroUsize::MIN, OutputFormat::Hcp)
                .is_err()
        );
        let missing_king = r#"{"sfen":"4k4/9/9/9/9/9/9/9/9 w - 1","eval_dl":9,"eval_deep":0}"#;
        assert!(
            select(
                missing_king.as_bytes(),
                &mut Vec::new(),
                1,
                NonZeroUsize::MIN,
                OutputFormat::Hcp
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn position_output_is_read_back_by_the_start_position_loader() -> Result<()> {
        let sfens = [
            "4k4/9/9/9/9/9/9/9/K8 b - 37",
            "4k4/9/9/9/9/9/9/9/1K7 w P 12",
        ];
        let input: String = sfens
            .iter()
            .zip([50, 900])
            .map(|(sfen, gap)| {
                format!("{}\n", serde_json::json!({"sfen":sfen,"eval_dl":gap,"eval_deep":0}))
            })
            .collect();
        let mut output = Vec::new();
        select(
            input.as_bytes(),
            &mut output,
            10,
            NonZeroUsize::new(2).unwrap(),
            OutputFormat::Position,
        )?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("starts.txt");
        std::fs::write(&path, &output)?;
        let (positions, commands) =
            tools::selfplay::load_start_positions(Some(&path), None, None, None)?;
        assert_eq!(positions.len(), 2);
        let loaded: Vec<String> = positions
            .iter()
            .map(|parsed| tools::selfplay::build_position(parsed, None, None).map(|p| p.to_sfen()))
            .collect::<Result<_>>()?;
        assert_eq!(loaded, [sfens[1], sfens[0]]);
        assert!(commands.iter().all(|command| command.starts_with("position sfen ")));
        Ok(())
    }

    #[test]
    fn both_formats_select_the_same_positions_in_the_same_order() -> Result<()> {
        let mut input = String::new();
        let mut positions = Vec::new();
        for (king, score) in [
            ("K8", 300),
            ("1K7", 900),
            ("2K6", 50),
            ("3K5", 600),
            ("4K4", 900),
        ] {
            let sfen = format!("4k4/9/9/9/9/9/9/9/{king} b - 5");
            let mut pos = Position::new();
            pos.set_sfen(&sfen)?;
            positions.push(pos);
            input.push_str(
                &serde_json::json!({"sfen":sfen,"eval_dl":score,"eval_deep":0}).to_string(),
            );
            input.push('\n');
        }
        let limit = NonZeroUsize::new(3).unwrap();
        let mut hcp = Vec::new();
        select(input.as_bytes(), &mut hcp, 100, limit, OutputFormat::Hcp)?;
        let mut lines = Vec::new();
        select(input.as_bytes(), &mut lines, 100, limit, OutputFormat::Position)?;
        let expected = [1, 4, 3];
        let expected_hcp: Vec<u8> =
            expected.iter().flat_map(|&i| pack_position_hcp(&positions[i])).collect();
        assert_eq!(hcp, expected_hcp);
        let expected_lines: String = expected
            .iter()
            .map(|&i| format!("position sfen {}\n", positions[i].to_sfen()))
            .collect();
        assert_eq!(String::from_utf8(lines)?, expected_lines);
        Ok(())
    }
}
