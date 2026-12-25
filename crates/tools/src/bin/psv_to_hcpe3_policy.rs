use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use clap::{CommandFactory, FromArgMatches, Parser};
use rshogi_core::position::Position;
use tools::{
    packed_sfen::{PackedSfenValue, validate_psv_move16_format},
    psv_policy::{
        conversion::{Archive, ArchiveSource, ModelArgs, open_psv, read_row},
        decode_row,
    },
    psv_score::ScoreLabel,
};

const RECORD_SIZE: u64 = PackedSfenValue::SIZE as u64;

#[derive(Parser)]
#[command(about = "PSV に ONNX の方策を付けて HCPE3 に変換する")]
struct Args {
    #[arg(long)]
    input: PathBuf,
    /// 出力先。拡張子は .hcpe3。
    #[arg(long)]
    output: PathBuf,
    #[command(flatten)]
    model: ModelArgs,
    /// 入力形式と使用する評価値。
    #[arg(long, value_enum, default_value = "single")]
    score_label: ScoreLabel,
    /// dual-label PSV と同じ行順で実着手を含む通常 PSV (任意)。
    #[arg(long)]
    moves_psv: Option<PathBuf>,
    /// 読み始める行番号 (0 始まり)。
    #[arg(long, default_value_t = 0)]
    start_row: u64,
    /// 変換する最大行数。省略すると末尾まで。
    #[arg(long)]
    rows: Option<u64>,
}

fn run(args: &Args) -> Result<()> {
    let mut archive = Archive::new(&args.output)?;
    ensure!(
        args.score_label.is_dual() || args.moves_psv.is_none(),
        "--moves-psv を指定できるのは dual-label の場合だけです"
    );
    let (mut input, size) = open_psv(&args.input, args.start_row)?;
    if !args.score_label.is_dual() {
        validate_psv_move16_format(&args.input, size / RECORD_SIZE)?;
    }
    let mut moves = args
        .moves_psv
        .as_ref()
        .map(|path| -> Result<_> {
            let (reader, moves_size) = open_psv(path, args.start_row)?;
            ensure!(
                !same_file::is_same_file(&args.input, path)?,
                "通常 PSV と dual-label PSV には別のファイルを指定してください"
            );
            ensure!(moves_size == size, "通常 PSV と dual-label PSV の行数が異なります");
            validate_psv_move16_format(path, moves_size / RECORD_SIZE)?;
            Ok((reader, path))
        })
        .transpose()?;
    let available = size / RECORD_SIZE - args.start_row;
    let row_count = args.rows.unwrap_or(available).min(available);

    let mut labeling = args.model.load(true)?;
    let start = Instant::now();
    let mut last_report = start;
    let width = usize::try_from(row_count.min(labeling.read_rows as u64))?;
    let mut positions: Vec<_> = (0..width).map(|_| Position::new()).collect();
    let mut targets = Vec::with_capacity(width);
    let mut processed = 0;
    while processed < row_count {
        let count = (row_count - processed).min(width as u64) as usize;
        targets.clear();
        for (offset, position) in positions[..count].iter_mut().enumerate() {
            let number = args.start_row + processed + offset as u64;
            let row = read_row(&mut input, number, &args.input)?;
            let original =
                moves.as_mut().map(|(input, path)| read_row(input, number, path)).transpose()?;
            targets.push(decode_row(position, number, row, args.score_label, original)?);
        }
        for (game, _) in labeling.labeler.label_batch(&positions[..count], &targets)?.flatten() {
            archive.write(game)?;
        }
        processed += count as u64;
        if last_report.elapsed() >= Duration::from_secs(5) {
            report(start, processed, row_count);
            last_report = Instant::now();
        }
    }
    let (written, skipped_no_legal_moves) = archive.finish(
        &labeling,
        &ArchiveSource {
            path: &args.input,
            size,
            moves_psv: args.moves_psv.as_deref(),
            start_row: args.start_row,
            score_label: args.score_label,
        },
        processed,
    )?;
    drop(labeling);
    report(start, processed, row_count);
    eprintln!("{written} games written, {skipped_no_legal_moves} rows skipped (no legal moves)");
    Ok(())
}

fn report(start: Instant, processed: u64, total: u64) {
    eprintln!(
        "{processed}/{total} positions, {:.1} positions/s",
        processed as f64 / start.elapsed().as_secs_f64()
    );
}

fn main() -> Result<()> {
    let matches = Args::command().mut_arg("model", |arg| arg.required(true)).get_matches();
    run(&Args::from_arg_matches(&matches)?)
}

#[cfg(test)]
#[path = "psv_to_hcpe3_policy/tests.rs"]
mod tests;
