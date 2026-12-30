use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use rshogi_core::position::Position;
use rshogi_dl::tokens::{TOKEN_COUNT, encode};
use tools::packed_sfen::{PackedSfenValue, unpack_sfen_to_parts_checked};
use tools::psv_score::ScoreLabel;

#[cfg(feature = "dlshogi-onnx")]
use {
    rshogi_core::movegen::MoveList,
    rshogi_dl::features::make_move_label,
    tools::{
        packed_sfen::{hcpe_move16_to_move, validate_psv_move16_format},
        psv_policy::{
            PolicyGame, PsvTarget,
            conversion::{Archive, ArchiveSource, Labeling, ModelArgs, open_psv},
            decode_row,
        },
    },
};

const MAGIC: &[u8; 8] = b"RSDLPS01";
const PLY_MAGIC: &[u8; 8] = b"RSDLPS03";
#[cfg(feature = "dlshogi-onnx")]
const POLICY_MAGIC: &[u8; 8] = b"RSDLPS02";
#[cfg(feature = "dlshogi-onnx")]
const POLICY_PLY_MAGIC: &[u8; 8] = b"RSDLPS04";
const RECORD_SIZE: u64 = PackedSfenValue::SIZE as u64;
const ROW_SIZE: usize = TOKEN_COUNT + size_of::<f32>();
const BUFFER_SIZE: usize = 64 * 1024;
const DEFAULT_EVAL_SCALE: f64 = 1.0 / 600.0;

#[derive(Parser)]
#[command(about = "PSV を DL 学習行に変換し、標準出力へ書く")]
struct Args {
    /// 入力形式と使う score 列。
    #[arg(long, value_enum)]
    score_label: ScoreLabel,
    /// 勝敗と混ぜる局面評価の重み（0.0〜1.0）。
    #[arg(long, default_value_t = 1.0)]
    value_eval_weight: f64,
    /// 評価値を勝率に換算する sigmoid の係数。
    #[arg(long, default_value_t = DEFAULT_EVAL_SCALE)]
    value_eval_scale: f64,
    /// 最初のファイルで読み始めるレコード番号（0 始まり）。
    #[arg(long, default_value_t = 0)]
    start_record: u64,
    /// 各行の value の後ろに PSV の手数 (u16) を足す。先頭の識別子は RSDLPS03 (方策付きは RSDLPS04)。
    #[arg(long)]
    with_ply: bool,
    #[cfg(feature = "dlshogi-onnx")]
    #[command(flatten)]
    model: ModelArgs,
    /// 通常ファイルの次の方策バッチを別スレッドで復号・トークン化する。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, requires = "model")]
    prefetch_policy: bool,
    /// 方策用の合法手を Rayon で並列生成する。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, requires = "model")]
    parallel_legal: bool,
    /// 方策付き HCPE3 の保存先。PSV ファイルを 1 個指定した場合だけ使用できる。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, requires = "model")]
    dump_hcpe3: Option<PathBuf>,
    /// 全行の読み取りを確認する 1 バイト (1) を標準入力から受け取ってから公開する。
    /// 公開が完了すると標準出力に 1 バイト (1) を返す。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, requires = "dump_hcpe3")]
    confirm_dump: bool,
    /// 指定順に読む PSV。- は標準入力を表す。
    #[arg(required = true, value_name = "PSV")]
    inputs: Vec<PathBuf>,
}

fn value_target(result: i8, score: i16, weight: f64, scale: f64) -> f32 {
    let outcome = (f64::from(result) + 1.0) / 2.0;
    let evaluation = 1.0 / (1.0 + (-f64::from(score) * scale).exp());
    ((1.0 - weight) * outcome + weight * evaluation) as f32
}

fn encode_row(
    position: &mut Position,
    record: &[u8; PackedSfenValue::SIZE],
    args: &Args,
) -> Result<([u8; ROW_SIZE], u16)> {
    let row = PackedSfenValue::from_bytes(record).context("不正な PSV レコード")?;
    ensure!(matches!(row.game_result, -1..=1), "不正な game_result: {}", row.game_result);
    let score = args.score_label.score(row)?;
    let parts = unpack_sfen_to_parts_checked(&row.sfen).map_err(anyhow::Error::msg)?;
    position.set_from_parts(&parts.board, &parts.hands, parts.side_to_move)?;
    let value = value_target(row.game_result, score, args.value_eval_weight, args.value_eval_scale);
    let mut encoded = [0; ROW_SIZE];
    encoded[..TOKEN_COUNT].copy_from_slice(&encode(position)?);
    encoded[TOKEN_COUNT..].copy_from_slice(&value.to_le_bytes());
    Ok((encoded, row.game_ply))
}

fn stream(
    mut input: impl BufRead,
    output: &mut impl Write,
    position: &mut Position,
    args: &Args,
    name: &str,
    mut row: u64,
) -> Result<()> {
    let mut record = [0; PackedSfenValue::SIZE];
    while !input.fill_buf().with_context(|| format!("{name}: 行 {row}"))?.is_empty() {
        input
            .read_exact(&mut record)
            .with_context(|| format!("{name}: 行 {row} の読み込み"))?;
        let (encoded, ply) = encode_row(position, &record, args)
            .with_context(|| format!("{name}: 不正な PSV の行 {row}"))?;
        output.write_all(&encoded)?;
        if args.with_ply {
            output.write_all(&ply.to_le_bytes())?;
        }
        row += 1;
    }
    Ok(())
}

fn run(args: &Args, mut stdin: impl BufRead, mut output: impl Write) -> Result<()> {
    ensure!((0.0..=1.0).contains(&args.value_eval_weight), "局面評価の重みは 0.0〜1.0");
    ensure!(
        args.value_eval_scale.is_finite() && args.value_eval_scale > 0.0,
        "勝率換算係数は正の有限値"
    );
    ensure!(
        args.inputs.iter().filter(|path| path.as_os_str() == "-").count() <= 1,
        "標準入力は一度だけ指定できます"
    );
    ensure!(
        args.start_record == 0 || args.inputs[0].as_os_str() != "-",
        "標準入力では読み込み開始位置を指定できません"
    );

    #[cfg(feature = "dlshogi-onnx")]
    if args.model.model.is_some() {
        return run_policy(args, stdin, output, |archive| args.model.load(archive));
    }

    output.write_all(if args.with_ply { PLY_MAGIC } else { MAGIC })?;
    let mut position = Position::new();
    for (index, path) in args.inputs.iter().enumerate() {
        let name = path.to_string_lossy();
        if path.as_os_str() == "-" {
            stream(&mut stdin, &mut output, &mut position, args, &name, 0)?;
            continue;
        }
        let mut file = File::open(path).with_context(|| format!("{name} を開けません"))?;
        let size = file.metadata()?.len();
        ensure!(
            size.is_multiple_of(RECORD_SIZE),
            "{name}: 行 {} が 40 バイト未満",
            size / RECORD_SIZE
        );
        let start = if index == 0 { args.start_record } else { 0 };
        ensure!(
            start <= size / RECORD_SIZE,
            "{name}: 開始行 {start} がファイル末尾を超えています"
        );
        if start != 0 {
            file.seek(SeekFrom::Start(start * RECORD_SIZE))?;
        }
        stream(
            BufReader::with_capacity(BUFFER_SIZE, file),
            &mut output,
            &mut position,
            args,
            &name,
            start,
        )?;
    }
    output.flush()?;
    Ok(())
}

#[cfg(feature = "dlshogi-onnx")]
fn write_policy(
    output: &mut impl Write,
    position: &Position,
    policy: Option<(&PolicyGame, &MoveList)>,
) -> Result<()> {
    let Some((game, legal)) = policy else {
        output.write_all(&[0; 6])?;
        return Ok(());
    };
    let label = |mv| make_move_label(mv, position.side_to_move()) as u16;
    output.write_all(&label(hcpe_move16_to_move(game.move16)).to_le_bytes())?;
    output.write_all(&u16::try_from(legal.len())?.to_le_bytes())?;
    output.write_all(&u16::try_from(game.candidates.len())?.to_le_bytes())?;
    for &mv in legal {
        output.write_all(&label(mv).to_le_bytes())?;
    }
    for &(code, visits) in &game.candidates {
        output.write_all(&label(hcpe_move16_to_move(code)).to_le_bytes())?;
        output.write_all(&visits.to_le_bytes())?;
    }
    Ok(())
}

#[cfg(feature = "dlshogi-onnx")]
#[derive(Default)]
struct PolicyRows {
    positions: Vec<Position>,
    targets: Vec<PsvTarget>,
    rows: Vec<([u8; TOKEN_COUNT], f32, u16)>,
}

#[cfg(feature = "dlshogi-onnx")]
impl PolicyRows {
    fn read(
        &mut self,
        mut input: impl BufRead,
        args: &Args,
        source: &ArchiveSource<'_>,
        processed: u64,
        limit: usize,
        until_eof: bool,
    ) -> Result<()> {
        self.targets.clear();
        self.rows.clear();
        for offset in 0..limit {
            if until_eof && input.fill_buf()?.is_empty() {
                break;
            }
            if offset >= self.positions.len() {
                self.positions.push(Position::new());
            }
            let row_number = source.start_row + processed + offset as u64;
            let row = tools::psv_policy::conversion::read_row(&mut input, row_number, source.path)?;
            let position = &mut self.positions[offset];
            let target = decode_row(position, row_number, row, args.score_label, None)?;
            let value = value_target(
                row.game_result,
                target.score(),
                args.value_eval_weight,
                args.value_eval_scale,
            );
            self.targets.push(target);
            self.rows.push((encode(position)?, value, row.game_ply));
        }
        Ok(())
    }
}

#[cfg(feature = "dlshogi-onnx")]
enum PolicyInput<'a> {
    File(&'a mut BufReader<File>, u64),
    Stdin(&'a mut dyn BufRead),
}

#[cfg(feature = "dlshogi-onnx")]
fn prefetch_policy(
    file: &mut BufReader<File>,
    count: u64,
    width: usize,
    args: &Args,
    source: &ArchiveSource<'_>,
    mut emit: impl FnMut(&PolicyRows) -> Result<()>,
) -> Result<u64> {
    // 推論用と次の読み込み用の 2 組だけを循環させる。標準入力は中断時に
    // read がブロックし続けることがあるので、この経路に渡さない。
    std::thread::scope(|scope| {
        let (ready, batches) = std::sync::mpsc::sync_channel(1);
        let (release, buffers) = std::sync::mpsc::sync_channel(2);
        for _ in 0..2 {
            release.send(PolicyRows::default()).expect("receiver is alive");
        }
        let reader = scope.spawn(move || -> Result<u64> {
            let mut processed = 0;
            while processed < count {
                let Ok(mut batch) = buffers.recv() else { break };
                let limit = (count - processed).min(width as u64) as usize;
                batch.read(&mut *file, args, source, processed, limit, false)?;
                processed += batch.targets.len() as u64;
                if ready.send(batch).is_err() {
                    break;
                }
            }
            Ok(processed)
        });
        // 出力エラー時は両端を scope の終了前に破棄し、送受信待ちを解除する。
        for batch in batches {
            emit(&batch)?;
            let _ = release.send(batch);
        }
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("PSV 先読みスレッドが異常終了しました"))?
    })
}

#[cfg(feature = "dlshogi-onnx")]
fn stream_policy(
    input: PolicyInput<'_>,
    output: &mut impl Write,
    args: &Args,
    source: &ArchiveSource<'_>,
    labeling: &mut Labeling,
    mut archive: Option<&mut Archive>,
) -> Result<u64> {
    let width = labeling.read_rows;
    let mut emit = |batch: &PolicyRows| -> Result<()> {
        let positions = &batch.positions[..batch.targets.len()];
        let policies = labeling.labeler.label_batch(positions, &batch.targets)?;
        for ((position, (tokens, value, ply)), policy) in
            positions.iter().zip(&batch.rows).zip(policies)
        {
            output.write_all(tokens)?;
            output.write_all(&value.to_le_bytes())?;
            if args.with_ply {
                output.write_all(&ply.to_le_bytes())?;
            }
            write_policy(output, position, policy)?;
            if let Some((game, _)) = policy
                && let Some(archive) = archive.as_deref_mut()
            {
                archive.write(game)?;
            }
        }
        Ok(())
    };
    let (input, count): (&mut dyn BufRead, _) = match input {
        PolicyInput::File(file, count) if args.prefetch_policy && count > width as u64 => {
            return prefetch_policy(file, count, width, args, source, emit);
        }
        PolicyInput::File(file, count) => (file, Some(count)),
        PolicyInput::Stdin(stdin) => (stdin, None),
    };
    let mut batch = PolicyRows::default();
    let mut processed = 0;
    while count.is_none_or(|count| processed < count) {
        let limit = count.map_or(width, |count| (count - processed).min(width as u64) as usize);
        batch.read(&mut *input, args, source, processed, limit, count.is_none())?;
        if batch.targets.is_empty() {
            break;
        }
        emit(&batch)?;
        processed += batch.targets.len() as u64;
    }
    Ok(processed)
}

#[cfg(feature = "dlshogi-onnx")]
fn run_policy<L: std::borrow::BorrowMut<Labeling>>(
    args: &Args,
    mut stdin: impl BufRead,
    mut output: impl Write,
    load: impl FnOnce(bool) -> Result<L>,
) -> Result<()> {
    ensure!(
        args.dump_hcpe3.is_none() || (args.inputs.len() == 1 && args.inputs[0].as_os_str() != "-"),
        "--dump-hcpe3 には通常の PSV ファイルを 1 個指定してください"
    );
    let mut archive = args.dump_hcpe3.as_deref().map(Archive::new).transpose()?;
    let mut labeling = load(archive.is_some())?;
    labeling.borrow_mut().labeler.set_parallel_legal(args.parallel_legal);
    output.write_all(if args.with_ply {
        POLICY_PLY_MAGIC
    } else {
        POLICY_MAGIC
    })?;
    for (index, path) in args.inputs.iter().enumerate() {
        let start_row = if index == 0 { args.start_record } else { 0 };
        let (mut file, size) = if path.as_os_str() == "-" {
            (None, 0)
        } else {
            let (input, size) = open_psv(path, start_row)?;
            if !args.score_label.is_dual() {
                validate_psv_move16_format(path, size / RECORD_SIZE)?;
            }
            (Some(input), size)
        };
        let source = ArchiveSource {
            path,
            size,
            moves_psv: None,
            start_row,
            score_label: args.score_label,
        };
        let input = match &mut file {
            Some(file) => PolicyInput::File(file, size / RECORD_SIZE - start_row),
            None => PolicyInput::Stdin(&mut stdin),
        };
        let processed = stream_policy(
            input,
            &mut output,
            args,
            &source,
            labeling.borrow_mut(),
            archive.as_mut(),
        )?;
        if let Some(archive) = archive.take() {
            output.flush()?;
            if args.confirm_dump {
                let mut confirmation = [0];
                if stdin.read(&mut confirmation)? == 0 {
                    return Ok(());
                }
                ensure!(confirmation == [1], "HCPE3 の公開確認が不正です");
            }
            archive.finish(labeling.borrow(), &source, processed)?;
            if args.confirm_dump {
                output.write_all(&[1])?;
                output.flush()?;
            }
            // セッションの解放は、学習側が公開を確認した後の終了待ちで扱う。
            drop(labeling);
            return Ok(());
        }
    }
    output.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    run(
        &Args::parse(),
        io::stdin().lock(),
        BufWriter::with_capacity(BUFFER_SIZE, io::stdout().lock()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::process::Command;

    use rshogi_core::types::Move;
    use tools::packed_sfen::{move_to_psv_move16, pack_position};

    #[cfg(feature = "dlshogi-onnx")]
    #[test]
    #[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
    fn flushes_publication_before_releasing_models() -> Result<()> {
        use std::{borrow::BorrowMut, cell::Cell, path::Path};

        struct Models<'a> {
            labeling: Labeling,
            released: &'a Cell<bool>,
        }

        impl std::borrow::Borrow<Labeling> for Models<'_> {
            fn borrow(&self) -> &Labeling {
                &self.labeling
            }
        }

        impl BorrowMut<Labeling> for Models<'_> {
            fn borrow_mut(&mut self) -> &mut Labeling {
                &mut self.labeling
            }
        }

        impl Drop for Models<'_> {
            fn drop(&mut self) {
                self.released.set(true);
            }
        }

        struct Output<'a> {
            bytes: Vec<u8>,
            dump: &'a Path,
            released: &'a Cell<bool>,
            confirmed: bool,
        }

        impl Write for Output<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.bytes.write(bytes)
            }

            fn flush(&mut self) -> io::Result<()> {
                if self.bytes == b"RSDLPS02\x01" {
                    assert!(self.dump.is_file());
                    assert!(self.dump.with_extension("hcpe3.json").is_file());
                    assert!(!self.released.get());
                    self.confirmed = true;
                }
                Ok(())
            }
        }

        let temp = tempfile::tempdir()?;
        let psv = temp.path().join("empty.psv");
        File::create(&psv)?;
        let dump = temp.path().join("dump.hcpe3");
        let model = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rshogi-dl/tests/fixtures/token-column.onnx");
        let args = Args::try_parse_from([
            "psv_to_dl_rows",
            "--score-label",
            "dual-base",
            "--model",
            model.to_str().unwrap(),
            "--gpu-id=-1",
            "--batch-size=1",
            "--dump-hcpe3",
            dump.to_str().unwrap(),
            "--confirm-dump",
            psv.to_str().unwrap(),
        ])?;
        let released = Cell::new(false);
        let mut output = Output {
            bytes: Vec::new(),
            dump: &dump,
            released: &released,
            confirmed: false,
        };
        run_policy(&args, Cursor::new([1]), &mut output, |archive| {
            Ok(Models {
                labeling: args.model.load(archive)?,
                released: &released,
            })
        })?;
        assert!(output.confirmed);
        assert!(released.get());
        Ok(())
    }

    #[cfg(feature = "dlshogi-onnx")]
    #[test]
    fn prefetch_orders_partial_batches_and_propagates_errors() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("input.psv");
        let (_, mut row) = fixture()?;
        let mut file = File::create(&path)?;
        for ply in 1..=9 {
            row.game_ply = ply;
            file.write_all(&row.to_bytes())?;
        }
        drop(file);
        let (mut file, size) = open_psv(&path, 2)?;
        let source = ArchiveSource {
            path: &path,
            size,
            moves_psv: None,
            start_row: 2,
            score_label: ScoreLabel::Single,
        };
        let mut batches = Vec::new();
        let mut collect = |batch: &PolicyRows| {
            batches.push(batch.rows.iter().map(|row| row.2).collect::<Vec<_>>());
            Ok(())
        };
        assert_eq!(prefetch_policy(&mut file, 7, 3, &args(), &source, &mut collect)?, 7);
        assert_eq!(batches, [vec![3, 4, 5], vec![6, 7, 8], vec![9]]);
        let error = prefetch_policy(&mut file, 1, 1, &args(), &source, |_| Ok(())).unwrap_err();
        assert!(error.to_string().contains("PSV 行 2"));
        let (mut file, _) = open_psv(&path, 2)?;
        let error =
            prefetch_policy(&mut file, 7, 1, &args(), &source, |_| anyhow::bail!("output closed"))
                .unwrap_err();
        assert_eq!(error.to_string(), "output closed");
        Ok(())
    }

    #[cfg(feature = "dlshogi-onnx")]
    #[test]
    #[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
    fn policy_pipeline_matches_serial_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("input.psv");
        let (_, mut row) = fixture()?;
        let mut file = File::create(&path)?;
        for ply in 1..=9 {
            row.game_ply = ply;
            row.score = ply as i16;
            row.padding = (ply % 2) as u8;
            file.write_all(&row.to_bytes())?;
        }
        drop(file);
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rshogi-dl/tests/fixtures/token-column.onnx");
        let mut args = Args::try_parse_from([
            "psv_to_dl_rows",
            "--score-label",
            "single",
            "--model",
            model.to_str().unwrap(),
            "--gpu-id=-1",
            "--batch-size=2",
            "--read-rows=3",
            "--start-record=2",
            "--with-ply",
            path.to_str().unwrap(),
        ])?;
        let mut baseline = None;
        for (prefetch, parallel) in [(false, false), (false, true), (true, false), (true, true)] {
            args.prefetch_policy = prefetch;
            args.parallel_legal = parallel;
            let dump = temp.path().join(format!("{prefetch}-{parallel}.hcpe3"));
            args.dump_hcpe3 = Some(dump.clone());
            let mut output = Vec::new();
            run(&args, Cursor::new([]), &mut output)?;
            let result = (output, std::fs::read(dump)?);
            if let Some(expected) = &baseline {
                assert_eq!(&result, expected);
            } else {
                baseline = Some(result);
            }
        }
        Ok(())
    }

    fn fixture() -> Result<(Position, PackedSfenValue)> {
        let mut position = Position::new();
        position.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2")?;
        let row = PackedSfenValue {
            sfen: pack_position(&position),
            score: 600,
            move16: 0,
            game_ply: 2,
            game_result: -1,
            padding: 0,
        };
        Ok((position, row))
    }

    fn args() -> Args {
        Args::parse_from(["psv_to_dl_rows", "--score-label", "single", "-"])
    }

    fn value(output: &[u8]) -> f32 {
        f32::from_le_bytes(output[TOKEN_COUNT..TOKEN_COUNT + 4].try_into().unwrap())
    }

    #[test]
    fn value_only_stream_preserves_the_complete_frame() -> Result<()> {
        use sha2::{Digest, Sha256};

        let (mut position, white) = fixture()?;
        position.set_hirate();
        let black = PackedSfenValue {
            sfen: pack_position(&position),
            score: -600,
            game_result: 1,
            padding: 1,
            ..white
        };
        let draw = PackedSfenValue {
            score: 0,
            game_result: 0,
            padding: 2,
            ..white
        };
        let mut args = args();
        args.value_eval_weight = 0.25;
        let mut output = Vec::new();
        run(
            &args,
            Cursor::new([white.to_bytes(), black.to_bytes(), draw.to_bytes()].concat()),
            &mut output,
        )?;
        assert_eq!(
            format!("{:x}", Sha256::digest(&output)),
            "bf79f671c27a6af50b291c747e16c78697ab6e8955169cf8b9d027f99a8f478f"
        );
        Ok(())
    }

    #[test]
    fn encodes_stm_tokens_and_fractional_value_targets() -> Result<()> {
        let (expected, row) = fixture()?;
        let tokens = encode(&expected)?;
        let mut position = Position::new();
        let mut args = args();
        let winrate = 1.0 / (1.0 + (-1.0f32).exp());
        for (weight, expected) in [(0.0, 0.0), (1.0, winrate), (0.25, winrate / 4.0)] {
            args.value_eval_weight = weight;
            let (output, ply) = encode_row(&mut position, &row.to_bytes(), &args)?;
            assert_eq!(ply, row.game_ply);
            assert_eq!(output[..TOKEN_COUNT], tokens);
            assert!((value(&output) - expected).abs() < 1e-7);
        }
        assert_eq!(value_target(1, -600, 0.0, DEFAULT_EVAL_SCALE), 1.0);
        assert_eq!(value_target(0, -600, 0.0, DEFAULT_EVAL_SCALE), 0.5);
        assert_eq!(value_target(-1, -600, 1.0, f64::MAX), 0.0);
        Ok(())
    }

    #[test]
    fn selects_dual_labels_using_the_gate_and_signed_dl_score() -> Result<()> {
        let (_, mut row) = fixture()?;
        row.move16 = (-600i16) as u16;
        let mut args = args();
        let mut position = Position::new();
        for (label, gate, expected) in [
            (ScoreLabel::Single, 2, row.score),
            (ScoreLabel::DualBase, 0, row.score),
            (ScoreLabel::DualDl, 1, -600),
            (ScoreLabel::DualGated, 0, -600),
            (ScoreLabel::DualGated, 1, row.score),
        ] {
            args.score_label = label;
            row.padding = gate;
            let (encoded, _) = encode_row(&mut position, &row.to_bytes(), &args)?;
            assert_eq!(value(&encoded), value_target(-1, expected, 1.0, DEFAULT_EVAL_SCALE));
        }
        row.padding = 2;
        assert!(encode_row(&mut position, &row.to_bytes(), &args).is_err());
        Ok(())
    }

    #[test]
    fn rejects_corrupt_rows_and_partial_stdin() -> Result<()> {
        let (_, mut row) = fixture()?;
        let args = args();
        assert!(run(&args, Cursor::new(&row.to_bytes()[..39]), Vec::new()).is_err());
        row.game_result = 2;
        let err = run(&args, Cursor::new(row.to_bytes()), Vec::new()).unwrap_err();
        assert!(format!("{err:#}").contains("行 0: 不正な game_result"));
        row.game_result = 0;
        row.sfen = [0; 32];
        let err = run(&args, Cursor::new(row.to_bytes()), Vec::new()).unwrap_err();
        assert!(format!("{err:#}").contains("同一マス"));
        row.sfen[1] = 1;
        let err = run(&args, Cursor::new(row.to_bytes()), Vec::new()).unwrap_err();
        assert!(format!("{err:#}").contains("手駒が上限を超過"));
        Ok(())
    }

    #[test]
    fn accepts_piecebox_padding_and_short_zero_tail() -> Result<()> {
        let mut position = Position::new();
        position.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B7/LNSGKGSNL b - 1")?;
        let (_, mut row) = fixture()?;
        row.sfen = pack_position(&position);
        let tokens = encode(&position)?;
        for padding in [row.sfen[31] >> 1, 0x3f] {
            row.sfen[31] = (row.sfen[31] & 1) | (padding << 1);
            let mut output = Vec::new();
            run(&args(), Cursor::new(row.to_bytes()), &mut output)?;
            assert_eq!(output.len(), MAGIC.len() + ROW_SIZE);
            assert_eq!(output[MAGIC.len()..][..TOKEN_COUNT], tokens);
        }
        Ok(())
    }

    #[test]
    fn ply_rows_append_the_psv_game_ply_after_the_value() -> Result<()> {
        let (_, mut row) = fixture()?;
        let mut input = Vec::new();
        for ply in [1u16, 471, 65535] {
            row.game_ply = ply;
            input.extend(row.to_bytes());
        }
        let mut plain = Vec::new();
        run(&args(), Cursor::new(input.clone()), &mut plain)?;
        let mut args = args();
        args.with_ply = true;
        let mut output = Vec::new();
        run(&args, Cursor::new(input), &mut output)?;
        assert_eq!(&output[..PLY_MAGIC.len()], PLY_MAGIC);
        let (rows, remainder) = output[PLY_MAGIC.len()..].as_chunks::<{ ROW_SIZE + 2 }>();
        assert!(remainder.is_empty());
        let (plain_rows, _) = plain[MAGIC.len()..].as_chunks::<ROW_SIZE>();
        for ((row, plain), ply) in rows.iter().zip(plain_rows).zip([1u16, 471, 65535]) {
            assert_eq!(&row[..ROW_SIZE], plain);
            assert_eq!(u16::from_le_bytes([row[ROW_SIZE], row[ROW_SIZE + 1]]), ply);
        }
        Ok(())
    }

    #[test]
    fn seeks_first_file_and_streams_multiple_inputs_in_order() -> Result<()> {
        let (_, mut row) = fixture()?;
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first.psv");
        let second = dir.path().join("second.psv");
        let mut file = File::create(&first)?;
        file.write_all(&[0; PackedSfenValue::SIZE])?;
        file.write_all(&row.to_bytes())?;
        row.score = -600;
        std::fs::write(&second, row.to_bytes())?;
        row.score = 0;
        let mut args = args();
        args.inputs = vec![first, "-".into(), second];
        args.start_record = 1;
        let mut output = Vec::new();
        run(&args, Cursor::new(row.to_bytes()), &mut output)?;
        assert_eq!(&output[..MAGIC.len()], MAGIC);
        let (rows, remainder) = output[MAGIC.len()..].as_chunks::<ROW_SIZE>();
        assert!(remainder.is_empty());
        assert_eq!(
            rows.iter().map(|row| value(row)).collect::<Vec<_>>(),
            [600, 0, -600].map(|score| value_target(-1, score, 1.0, DEFAULT_EVAL_SCALE))
        );
        args.start_record = 3;
        assert!(run(&args, Cursor::new([]), Vec::new()).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "先に tools の psv_to_hcpe3 と hcpe3_to_dl_rows の bin を同じプロファイルでビルドする"]
    fn matches_tokens_from_the_hcpe3_conversion_pipeline() -> Result<()> {
        let (mut position, mut white) = fixture()?;
        white.move16 = move_to_psv_move16(Move::from_usi("3c3d").unwrap());
        position.set_hirate();
        let black = PackedSfenValue {
            sfen: pack_position(&position),
            move16: move_to_psv_move16(Move::from_usi("7g7f").unwrap()),
            score: -600,
            game_result: 1,
            game_ply: 1,
            ..white
        };
        let dir = tempfile::tempdir()?;
        let psv = dir.path().join("fixture.psv");
        let hcpe3 = dir.path().join("fixture.hcpe3");
        std::fs::write(&psv, [black.to_bytes(), white.to_bytes()].concat())?;
        let exe = std::env::current_exe()?;
        // テスト実行ファイルの深さは Cargo の版で変わるので、親をたどって bin を探す。
        let bin = |name: &str| {
            let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            exe.ancestors()
                .skip(1)
                .map(|dir| dir.join(&name))
                .find(|path| path.is_file())
                .with_context(|| format!("{name} が見つからない"))
        };
        let converted = Command::new(bin("psv_to_hcpe3")?)
            .arg("--input")
            .arg(&psv)
            .arg("--output")
            .arg(&hcpe3)
            .args(["--threads", "1"])
            .output()?;
        assert!(converted.status.success(), "{}", String::from_utf8_lossy(&converted.stderr));
        let replay = Command::new(bin("hcpe3_to_dl_rows")?)
            .args([
                "--value-eval-weight",
                "0.25",
                "--value-eval-scale",
                &DEFAULT_EVAL_SCALE.to_string(),
            ])
            .arg(hcpe3)
            .output()?;
        assert!(replay.status.success(), "{}", String::from_utf8_lossy(&replay.stderr));
        let mut args = args();
        args.inputs = vec![psv];
        args.value_eval_weight = 0.25;
        let mut direct = Vec::new();
        run(&args, Cursor::new([]), &mut direct)?;

        const GAME_HEADER: usize = 36;
        const POSITION_HEADER: usize = 2 + TOKEN_COUNT + 6 + 4;
        let mut frame = &replay.stdout[8..];
        assert_eq!(direct.len(), MAGIC.len() + 2 * ROW_SIZE);
        for row in direct[MAGIC.len()..].as_chunks::<ROW_SIZE>().0 {
            assert_eq!(&frame[34..36], &1u16.to_le_bytes());
            let position = &frame[GAME_HEADER..];
            assert_eq!(&row[..TOKEN_COUNT], &position[2..2 + TOKEN_COUNT]);
            let value_offset = POSITION_HEADER - 4;
            assert_eq!(&row[TOKEN_COUNT..], &position[value_offset..POSITION_HEADER]);
            let legal = usize::from(u16::from_le_bytes(
                position[value_offset - 4..value_offset - 2].try_into()?,
            ));
            frame = &position[POSITION_HEADER + legal * 2 + 4..];
        }
        assert!(frame.is_empty());
        Ok(())
    }
}
