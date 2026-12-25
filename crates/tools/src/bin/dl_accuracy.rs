use anyhow::{Context, Result, ensure};
use clap::Parser;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};
use rshogi_dl::onnx::{ModelEvaluator, OnnxConfig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use tools::packed_sfen::{
    PackedSfenValue, move_to_psv_move16, pack_sfen_from_parts, unpack_sfen_to_parts,
};

/// PSV の実着手と勝敗に対する ONNX モデルの一致率を計測する。
#[derive(Parser)]
struct Args {
    #[arg(long)]
    input: PathBuf,
    #[arg(long)]
    model: PathBuf,
    #[arg(long, default_value = "1024")]
    batch_size: NonZeroUsize,
    #[arg(long, default_value_t = -1, allow_hyphen_values = true)]
    device: i32,
    /// 重複を調べる学習用 PSV。
    #[arg(long)]
    training_psv: Option<PathBuf>,
}

fn reader(path: &Path) -> Result<BufReader<File>> {
    Ok(BufReader::new(File::open(path).with_context(|| path.display().to_string())?))
}

fn record(input: &mut impl BufRead) -> Result<Option<PackedSfenValue>> {
    if input.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut bytes = [0; PackedSfenValue::SIZE];
    input.read_exact(&mut bytes).context("incomplete PSV record")?;
    Ok(PackedSfenValue::from_bytes(&bytes))
}

fn position_key(row: &PackedSfenValue) -> Result<[u8; 32]> {
    let parts = unpack_sfen_to_parts(&row.sfen).map_err(anyhow::Error::msg)?;
    Ok(pack_sfen_from_parts(&parts))
}

fn overlap(validation: &Path, training: &Path) -> Result<u64> {
    let mut input = reader(validation)?;
    let mut count = 0;
    while !input.fill_buf()?.is_empty() {
        let mut occurrences = HashMap::<_, u64>::new();
        for _ in 0..1_000_000 {
            let Some(row) = record(&mut input)? else {
                break;
            };
            *occurrences.entry(position_key(&row)?).or_default() += 1;
        }
        let mut train = reader(training)?;
        while let Some(row) = record(&mut train)? {
            count += occurrences.remove(&position_key(&row)?).unwrap_or(0);
            if occurrences.is_empty() {
                break;
            }
        }
    }
    Ok(count)
}

#[derive(Clone, Copy, Default)]
struct Counts {
    rows: u64,
    policy: u64,
    legal_policy: u64,
    value: u64,
}

impl Counts {
    fn score(
        &mut self,
        policy: &[f32],
        value: f32,
        pos: &Position,
        row: &PackedSfenValue,
    ) -> Result<()> {
        ensure!(
            policy.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&value),
            "invalid model output"
        );
        ensure!((-1..=1).contains(&row.game_result), "invalid game result");
        let mut moves = MoveList::new();
        generate_legal_all(pos, &mut moves);
        let target = moves
            .iter()
            .find(|m| move_to_psv_move16(**m) == row.move16)
            .context("illegal played move")?;
        let target = make_move_label(*target, pos.side_to_move());
        let wins = |label: usize| {
            policy[target] > policy[label] || (policy[target] == policy[label] && target <= label)
        };
        self.policy += u64::from((0..policy.len()).all(wins));
        self.legal_policy +=
            u64::from(moves.iter().all(|m| wins(make_move_label(*m, pos.side_to_move()))));
        self.value += u64::from((value >= 0.5) == (row.game_result >= 0));
        self.rows += 1;
        Ok(())
    }

    fn report(self) -> Value {
        let rate = |n| (self.rows > 0).then_some(n as f64 / self.rows as f64);
        json!({
            "rows": self.rows,
            "policy": rate(self.policy),
            "legal_policy": rate(self.legal_policy),
            "value": rate(self.value),
            "policy_correct": self.policy,
            "legal_policy_correct": self.legal_policy,
            "value_correct": self.value,
        })
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut input = reader(&args.input)?;
    let width = args.batch_size.get();
    let mut evaluator = ModelEvaluator::new(&OnnxConfig {
        model_path: args.model,
        gpu_id: args.device,
        batch_size: width,
        use_tensorrt: false,
        tensorrt_cache: None,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: Default::default(),
        intra_threads: 1,
        gpu_provider: Default::default(),
    })?;
    let (author, all) = score_batches(&mut input, width, |positions, values, policies| {
        evaluator.evaluate_with_policy(positions, values, policies)
    })?;
    let training_overlap =
        args.training_psv.as_deref().map(|p| overlap(&args.input, p)).transpose()?;
    println!(
        "{}",
        json!({
            "batch_size": width,
            "author": author.report(),
            "all": all.report(),
            "discarded_rows": all.rows - author.rows,
            "training_overlap_rows": training_overlap,
        })
    );
    Ok(())
}

fn score_batches(
    input: &mut impl BufRead,
    width: usize,
    mut evaluate: impl FnMut(&[Position], &mut Vec<f32>, &mut Vec<f32>) -> Result<()>,
) -> Result<(Counts, Counts)> {
    let mut all = Counts::default();
    let mut author = Counts::default();
    let mut positions = Vec::new();
    let mut rows = Vec::new();
    let mut policies = Vec::new();
    let mut values = Vec::new();
    loop {
        rows.clear();
        while rows.len() < width {
            let index = rows.len();
            let number = all.rows + index as u64 + 1;
            let Some(row) = record(input).with_context(|| format!("row {number}"))? else {
                break;
            };
            let parts = unpack_sfen_to_parts(&row.sfen)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("row {number}"))?;
            if positions.len() == index {
                positions.push(Position::new());
            }
            positions[index]
                .set_from_parts(&parts.board, &parts.hands, parts.side_to_move)
                .with_context(|| format!("row {number}"))?;
            rows.push(row);
        }
        if rows.is_empty() {
            break;
        }
        values.clear();
        policies.clear();
        evaluate(&positions[..rows.len()], &mut values, &mut policies)?;
        ensure!(
            values.len() == rows.len()
                && Some(policies.len()) == rows.len().checked_mul(MAX_MOVE_LABEL_NUM),
            "invalid model output lengths for {} rows: {} values, {} policy logits ({} labels per row)",
            rows.len(),
            values.len(),
            policies.len(),
            MAX_MOVE_LABEL_NUM,
        );
        for (i, policy) in policies.as_chunks::<MAX_MOVE_LABEL_NUM>().0.iter().enumerate() {
            let number = all.rows + 1;
            all.score(policy, values[i], &positions[i], &rows[i])
                .with_context(|| format!("row {number}"))?;
        }
        if rows.len() == width {
            author = all;
        }
    }
    Ok((author, all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tools::packed_sfen::pack_position;

    fn played(turn: &str, usi: &str, result: i8) -> Result<PackedSfenValue> {
        let mut pos = Position::new();
        pos.set_sfen(&format!(
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL {turn} - 1"
        ))?;
        let mut moves = MoveList::new();
        generate_legal_all(&pos, &mut moves);
        let mv = moves.iter().find(|m| m.to_usi() == usi).unwrap();
        Ok(PackedSfenValue {
            sfen: pack_position(&pos),
            score: 0,
            move16: move_to_psv_move16(*mv),
            game_ply: 1,
            game_result: result,
            padding: 0,
        })
    }

    #[test]
    fn complete_batches_and_tail_use_stm_labels_and_draw_threshold() -> Result<()> {
        let black = played("b", "7g7f", 0)?;
        let white = played("w", "3c3d", -1)?;
        let bytes = [black, white, black].map(|r| r.to_bytes()).concat();
        let predict = |positions: &[Position], values: &mut Vec<f32>, logits: &mut Vec<f32>| {
            for (i, _) in positions.iter().enumerate() {
                let mut policy = [0.0; MAX_MOVE_LABEL_NUM];
                policy[59] = 1.0;
                if i == 1 {
                    policy[0] = 1.0;
                }
                logits.extend_from_slice(&policy);
                values.push(if positions.len() == 1 { 0.49 } else { 0.5 });
            }
            Ok(())
        };
        let (author, all) = score_batches(&mut bytes.as_slice(), 2, predict)?;
        assert_eq!((author.rows, author.policy, author.legal_policy, author.value), (2, 1, 2, 1));
        assert_eq!((all.rows, all.policy, all.legal_policy, all.value), (3, 2, 3, 1));
        let (author, _) = score_batches(&mut bytes.as_slice(), 4, predict)?;
        assert!(author.report()["policy"].is_null());
        assert!(score_batches(&mut &bytes[..bytes.len() - 1], 2, predict).is_err());
        Ok(())
    }

    #[test]
    fn inconsistent_output_lengths_fail_before_scoring() -> Result<()> {
        let bytes = played("b", "7g7f", 0)?.to_bytes();
        for (values, policies) in [
            (0, MAX_MOVE_LABEL_NUM),
            (2, MAX_MOVE_LABEL_NUM),
            (1, 0),
            (1, MAX_MOVE_LABEL_NUM + 1),
        ] {
            let result = score_batches(&mut bytes.as_slice(), 1, |_, v, p| {
                v.resize(values, 0.0);
                p.resize(policies, 0.0);
                Ok(())
            });
            assert!(result.err().unwrap().to_string().contains("invalid model output lengths"));
        }
        Ok(())
    }

    #[test]
    fn overlap_counts_each_validation_row_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("validation.psv");
        let train = dir.path().join("train.psv");
        let a = played("b", "7g7f", 1)?.to_bytes();
        let b = played("w", "3c3d", 1)?.to_bytes();
        std::fs::write(&input, [a, a, b].concat())?;
        std::fs::write(&train, [a, a].concat())?;
        assert_eq!(overlap(&input, &train)?, 2);
        std::fs::write(&train, [a, a, b, b, a].concat())?;
        assert_eq!(overlap(&input, &train)?, 3);
        let mut prefix = [a, a, b].concat();
        prefix.push(0);
        std::fs::write(&train, prefix)?;
        assert_eq!(overlap(&input, &train)?, 3);
        Ok(())
    }
}
