//! 通常 PSV と sidecar を dual-label PSV に相互変換し、形式を検証する。

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use rshogi_core::position::Position;
use tools::common::io::{partial_path, sync_directory};
use tools::king_zone::{ENTERED_TIER, classify};
use tools::mask_io::BitmapWriter;
use tools::output_path::{
    ensure_created_paths_distinct, ensure_distinct_output_paths, ensure_no_entity_overlap,
    ensure_safe_output_path,
};
use tools::packed_sfen::{
    PackedSfenValue, is_legal_psv_move, psv_move16_to_move, unpack_sfen_to_parts,
};

const RECORD_SIZE: usize = PackedSfenValue::SIZE;
const SCORE_OFFSET: usize = 32;
const DL_SCORE_OFFSET: usize = 34;
const PADDING_OFFSET: usize = 39;
const BUFFER_SIZE: usize = 32 << 20;
const CHUNK_RECORDS: usize = 1 << 18;
// mask の bit 添字を chunk 内 offset で計算するため、chunk 境界を byte 境界に揃える。
const _: () = assert!(CHUNK_RECORDS.is_multiple_of(8));
const DEFAULT_DL_ABS_MAX: u32 = 32_000;
const DEFAULT_MAX_MOVE_LIKE_FRAC: f64 = 0.05;
const DEFAULT_WINRATE_SCALE: f64 = 600.0;
/// この値より小さい勝率の和は、非正規化数の丸め (絶対誤差 5e-324) が相対誤差として効き始める。
const LINEAR_SUM_MIN: f64 = 1e-290;

#[derive(Parser)]
#[command(name = "psv_dual_label", about = "dual-label PSV の生成・抽出・検証")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 元の教師と NNUE の評価値を勝率で混ぜ、学習用の sidecar を書く
    DistillScores {
        /// 元の教師の dual-label PSV
        #[arg(long)]
        dual: PathBuf,
        /// 同じ PSV を同じ行順で評価した NNUE の little-endian i16 sidecar
        #[arg(long)]
        teacher_scores: PathBuf,
        /// NNUE の勝率の重み (0〜1)
        #[arg(long)]
        teacher_weight: f64,
        /// score を勝率に変換する scale (sigmoid(score / scale))
        #[arg(long)]
        scale: f64,
        /// 入玉の行も混ぜるか、元の評価値を残すか
        #[arg(long, value_enum)]
        entered: EnteredPolicy,
        /// 学習に渡す little-endian i16 sidecar
        #[arg(long)]
        out_scores: PathBuf,
    },
    /// 通常 PSV の score 列を sidecar に退避する
    DumpScores {
        /// score を読み出す通常 PSV
        #[arg(long)]
        base: PathBuf,
        /// little-endian i16 × records の score sidecar
        #[arg(long)]
        out_scores: PathBuf,
    },
    /// 行対応の score sidecar を 2 本以上読み、勝率の空間で平均した sidecar を書く
    MeanScores {
        /// 入力の score sidecar (little-endian i16 × records)。2 本以上を同じ records 数で
        #[arg(long = "scores", required = true)]
        scores: Vec<PathBuf>,
        /// cp を勝率に直す係数 (勝率 = sigmoid(cp / scale))。sidecar を作ったときの
        /// `rescore_psv --onnx-eval-scale` と同じ値にする
        #[arg(long, default_value_t = DEFAULT_WINRATE_SCALE)]
        scale: f64,
        /// 出力の score sidecar
        #[arg(long)]
        out_scores: PathBuf,
    },
    /// 通常 PSV と score/mask sidecar を dual-label PSV に埋め込む
    Embed {
        /// base score を持つ通常 PSV
        #[arg(long)]
        base: PathBuf,
        /// little-endian i16 × records の DL score sidecar
        #[arg(long)]
        scores: PathBuf,
        /// LSB-first の entered bitmap
        #[arg(long)]
        mask: PathBuf,
        /// 出力 dual-label PSV
        #[arg(long)]
        out: PathBuf,
    },
    /// dual-label PSV を通常 PSV と sidecar に分解する
    Extract {
        /// 入力 dual-label PSV
        #[arg(long)]
        dual: PathBuf,
        /// move16=0、padding=0 に復元した通常 PSV
        #[arg(long)]
        out_base: Option<PathBuf>,
        /// little-endian i16 × records の DL score sidecar
        #[arg(long)]
        out_scores: Option<PathBuf>,
        /// LSB-first の entered bitmap
        #[arg(long)]
        out_mask: Option<PathBuf>,
    },
    /// dual-label PSV の形式・entered bit・DL 値・move-like 率を検証する
    Validate {
        /// 入力 dual-label PSV
        #[arg(long)]
        dual: PathBuf,
        /// 局面 decode を伴う検査の最大サンプル数（未指定なら全件）
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        sample: Option<u64>,
        /// 許容する DL score の絶対値上限
        #[arg(long, default_value_t = DEFAULT_DL_ABS_MAX)]
        dl_abs_max: u32,
        /// 通常 PSV の move16 に見える行の許容割合。この値を超えたら失敗
        /// (0 は move-like 行を 1 行も許容しない最厳設定)
        #[arg(long, default_value_t = DEFAULT_MAX_MOVE_LIKE_FRAC)]
        max_move_like_frac: f64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum EnteredPolicy {
    KeepOriginal,
    Blend,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct EmbedStats {
    records: u64,
    overwritten_nonzero_move16: u64,
    overwritten_nonzero_padding: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DumpScoresStats {
    records: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ExtractStats {
    records: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ValidationStats {
    records: u64,
    trailing_bytes: u64,
    sampled_records: u64,
    reserved_padding_nonzero: u64,
    entered_mismatches: u64,
    dl_abs_exceeded: u64,
    move_like: u64,
    decode_errors: u64,
    first_reserved_padding_row: Option<u64>,
    first_entered_mismatch_row: Option<u64>,
    first_dl_abs_exceeded_row: Option<u64>,
    first_decode_error_row: Option<u64>,
}

#[derive(Debug, Default)]
struct RecordCheck {
    sampled: bool,
    reserved_padding_nonzero: bool,
    entered_mismatch: bool,
    dl_abs_exceeded: bool,
    move_like: bool,
    decode_error: bool,
}

#[derive(Clone, Copy)]
struct ValidateConfig {
    sample: Option<u64>,
    dl_abs_max: u32,
    max_move_like_frac: f64,
}

fn file_size(path: &Path) -> Result<u64> {
    Ok(fs::metadata(path)
        .with_context(|| format!("{} の情報を取得できません", path.display()))?
        .len())
}

fn checked_psv_records(path: &Path) -> Result<u64> {
    let size = file_size(path)?;
    anyhow::ensure!(
        size.is_multiple_of(RECORD_SIZE as u64),
        "{} のサイズ {size} byte が PSV レコード長 {RECORD_SIZE} の倍数ではありません",
        path.display()
    );
    Ok(size / RECORD_SIZE as u64)
}

fn checked_sidecar_sizes(scores: &Path, mask: &Path, records: u64) -> Result<()> {
    let expected_scores = records * 2;
    let actual_scores = file_size(scores)?;
    anyhow::ensure!(
        actual_scores == expected_scores,
        "score sidecar size mismatch: expected={expected_scores}, actual={actual_scores}"
    );

    let expected_mask = records.div_ceil(8);
    let actual_mask = file_size(mask)?;
    anyhow::ensure!(
        actual_mask == expected_mask,
        "mask size mismatch: expected={expected_mask}, actual={actual_mask}"
    );
    if !records.is_multiple_of(8) {
        let mut file = File::open(mask)?;
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        let used_bits = records % 8;
        anyhow::ensure!(
            last[0] >> used_bits == 0,
            "mask final byte has non-zero unused bits: 0x{:02x}",
            last[0]
        );
    }
    Ok(())
}

fn read_bytes<R: Read>(reader: &mut R, buffer: &mut Vec<u8>, bytes: usize) -> Result<()> {
    buffer.resize(bytes, 0);
    reader.read_exact(buffer)?;
    Ok(())
}

fn embed(base: &Path, scores: &Path, mask: &Path, out: &Path) -> Result<EmbedStats> {
    embed_with_chunk_records(base, scores, mask, out, CHUNK_RECORDS)
}

fn remove_staging(paths: &[PathBuf]) {
    for path in paths {
        if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("staging file cleanup failed: {}: {error}", path.display());
        }
    }
}

fn dump_scores(base: &Path, out_scores: &Path) -> Result<DumpScoresStats> {
    dump_scores_with_chunk_records(base, out_scores, CHUNK_RECORDS)
}

fn dump_scores_with_chunk_records(
    base: &Path,
    out_scores: &Path,
    chunk_records: usize,
) -> Result<DumpScoresStats> {
    anyhow::ensure!(chunk_records > 0, "chunk_records must be positive");
    let staging = partial_path(out_scores);
    // preflight (サイズ・パス検査) の失敗でも過去 run の残骸 .partial を掃除するため、
    // 検査もすべて cleanup 付きクロージャの内側で行う
    let result = (|| {
        let records = checked_psv_records(base)?;
        ensure_safe_output_path(out_scores, base)?;
        ensure_safe_output_path(&staging, base)?;
        ensure_distinct_output_paths(out_scores, &staging)?;
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, File::open(base)?);
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, File::create(&staging)?);
        let mut base_chunk = Vec::with_capacity(chunk_records * RECORD_SIZE);
        let mut score_chunk = Vec::with_capacity(chunk_records * 2);
        let mut stats = DumpScoresStats::default();

        while stats.records < records {
            let current_records = (records - stats.records).min(chunk_records as u64) as usize;
            read_bytes(&mut reader, &mut base_chunk, current_records * RECORD_SIZE)?;
            score_chunk.clear();
            score_chunk.reserve(current_records * 2);
            for record in base_chunk.as_chunks::<RECORD_SIZE>().0 {
                score_chunk.extend_from_slice(&record[SCORE_OFFSET..SCORE_OFFSET + 2]);
            }
            writer.write_all(&score_chunk)?;
            stats.records += current_records as u64;
        }

        writer.flush()?;
        writer.into_inner()?.sync_all()?;
        let expected = records * 2;
        let actual = file_size(&staging)?;
        anyhow::ensure!(
            actual == expected,
            "score output size mismatch: expected={expected}, actual={actual}"
        );
        publish_staged(&[(&staging, out_scores)])?;
        Ok(stats)
    })();
    if result.is_err() {
        // base が「<out>.partial」そのものだと staging == base になる — 入力を消さない
        if ensure_safe_output_path(&staging, base).is_ok() {
            remove_staging(&[staging]);
        }
    }
    result
}

/// ln(1 + e^x) を桁あふれなしに求める。
fn softplus(x: f64) -> f64 {
    x.max(0.0) + (-x.abs()).exp().ln_1p()
}

/// ln(Σ e^{v_i})。
fn log_sum_exp(values: impl Iterator<Item = f64> + Clone) -> f64 {
    let max = values.clone().fold(f64::NEG_INFINITY, f64::max);
    max + values.map(|v| (v - max).exp()).sum::<f64>().ln()
}

/// 各 cp を勝率 sigmoid(cp / scale) にして平均し、cp に戻す。
fn mean_score_in_winrate_space(scores: &[i16], scale: f64) -> i16 {
    if scores.iter().all(|&score| score == scores[0]) {
        return scores[0].max(-i16::MAX);
    }
    blend_in_winrate_space(scores.iter().map(|&score| (score, 1.0)), scale).max(-i16::MAX)
}

fn blend_in_winrate_space(scores: impl Iterator<Item = (i16, f64)> + Clone, scale: f64) -> i16 {
    // 勝率 p と 1 - p を別々に足し、ln p - ln(1 - p) で戻す。1 - p を引き算で作ると
    // 勝率が 1 に近いところで桁が落ちる。
    let mut sum_p = 0.0;
    let mut sum_q = 0.0;
    for (score, weight) in scores.clone() {
        let x = f64::from(score) / scale;
        let e = (-x.abs()).exp();
        let (p, q) = if x >= 0.0 {
            (1.0 / (1.0 + e), e / (1.0 + e))
        } else {
            (e / (1.0 + e), 1.0 / (1.0 + e))
        };
        sum_p += weight * p;
        sum_q += weight * q;
    }
    // e^{-|x|} が非正規化数の域に入ると相対誤差が大きくなる。和がその域に近いときは log 空間で求める
    // (全入力が同じ符号で |cp / scale| がおよそ 668 を超えるときだけ)。
    let logit = if sum_p >= LINEAR_SUM_MIN && sum_q >= LINEAR_SUM_MIN {
        sum_p.ln() - sum_q.ln()
    } else {
        let xs = scores.map(|(score, weight)| (f64::from(score) / scale, weight.ln()));
        log_sum_exp(xs.clone().map(|(x, log_weight)| log_weight - softplus(-x)))
            - log_sum_exp(xs.map(|(x, log_weight)| log_weight - softplus(x)))
    };
    (scale * logit).round() as i16
}

fn blend_distillation_scores(original: i16, teacher: i16, weight: f64, scale: f64) -> i16 {
    if scale > 2.0 * f64::from(i16::MAX) {
        // 2 * sigmoid(x) - 1 = tanh(x / 2)。勝率が 0.5 に近くても差を失わない。
        let original = (0.5 * (f64::from(original) / scale)).tanh();
        let teacher = (0.5 * (f64::from(teacher) / scale)).tanh();
        let centered = (1.0 - weight) * original + weight * teacher;
        return ((2.0 * centered.atanh()) * scale).round() as i16;
    }
    blend_in_winrate_space([(original, 1.0 - weight), (teacher, weight)].into_iter(), scale)
}

fn distill_scores(
    dual: &Path,
    teacher_scores: &Path,
    teacher_weight: f64,
    scale: f64,
    entered: EnteredPolicy,
    out_scores: &Path,
) -> Result<u64> {
    anyhow::ensure!((0.0..=1.0).contains(&teacher_weight), "--teacher-weight must be in [0, 1]");
    anyhow::ensure!(
        scale.is_finite() && scale > 0.0 && (f64::from(i16::MIN) / scale).is_finite(),
        "--scale must be positive and keep all i16 scores finite after division"
    );
    let records = checked_psv_records(dual)?;
    let teacher_records = checked_sidecar_records(teacher_scores)?;
    anyhow::ensure!(
        teacher_records == records,
        "teacher score sidecar has {teacher_records} records, expected {records}"
    );
    for input in [dual, teacher_scores] {
        ensure_safe_output_path(out_scores, input)?;
    }
    let parent = out_scores
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut base = BufReader::with_capacity(BUFFER_SIZE, File::open(dual)?);
    let mut teacher = BufReader::with_capacity(BUFFER_SIZE, File::open(teacher_scores)?);
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, output.as_file_mut());
        let mut base_chunk = Vec::with_capacity(CHUNK_RECORDS * RECORD_SIZE);
        let mut teacher_chunk = Vec::with_capacity(CHUNK_RECORDS * 2);
        let mut done = 0u64;
        while done < records {
            let count = (records - done).min(CHUNK_RECORDS as u64) as usize;
            read_bytes(&mut base, &mut base_chunk, count * RECORD_SIZE)?;
            read_bytes(&mut teacher, &mut teacher_chunk, count * 2)?;
            let base_rows = base_chunk.as_chunks::<RECORD_SIZE>().0;
            if let Some(offset) = base_rows.iter().position(|row| row[PADDING_OFFSET] & !1 != 0) {
                anyhow::bail!("dual padding bit1-7 is non-zero at row {}", done + offset as u64);
            }
            teacher_chunk.as_chunks_mut::<2>().0.par_iter_mut().zip(base_rows).for_each(
                |(score, row)| {
                    let is_entered = row[PADDING_OFFSET] & 1 != 0;
                    let column = if is_entered {
                        SCORE_OFFSET
                    } else {
                        DL_SCORE_OFFSET
                    };
                    let original = i16::from_le_bytes([row[column], row[column + 1]]);
                    let teacher = i16::from_le_bytes(*score);
                    let blended = if teacher_weight == 0.0
                        || (is_entered && matches!(entered, EnteredPolicy::KeepOriginal))
                        || original == teacher
                    {
                        original
                    } else if teacher_weight == 1.0 {
                        teacher
                    } else {
                        blend_distillation_scores(original, teacher, teacher_weight, scale)
                    };
                    *score = blended.to_le_bytes();
                },
            );
            writer.write_all(&teacher_chunk)?;
            done += count as u64;
        }
        writer.flush()?;
    }
    anyhow::ensure!(
        output.as_file().metadata()?.len() == records * 2,
        "score output size mismatch"
    );
    output.as_file().sync_all()?;
    output
        .persist(out_scores)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot publish {}", out_scores.display()))?;
    sync_directory(parent)?;
    Ok(records)
}

fn checked_sidecar_records(path: &Path) -> Result<u64> {
    let size = file_size(path)?;
    anyhow::ensure!(
        size.is_multiple_of(2),
        "score sidecar size is not a multiple of 2: {} ({size} bytes)",
        path.display()
    );
    Ok(size / 2)
}

fn mean_scores(inputs: &[PathBuf], scale: f64, out_scores: &Path) -> Result<u64> {
    mean_scores_with_chunk_records(inputs, scale, out_scores, CHUNK_RECORDS)
}

fn mean_scores_with_chunk_records(
    inputs: &[PathBuf],
    scale: f64,
    out_scores: &Path,
    chunk_records: usize,
) -> Result<u64> {
    anyhow::ensure!(chunk_records > 0, "chunk_records must be positive");
    anyhow::ensure!(inputs.len() >= 2, "mean-scores needs at least two --scores inputs");
    anyhow::ensure!(scale.is_finite() && scale > 0.0, "--scale must be a positive finite value");
    let staging = partial_path(out_scores);
    let result =
        (|| {
            let records = checked_sidecar_records(&inputs[0])?;
            for input in &inputs[1..] {
                let other = checked_sidecar_records(input)?;
                anyhow::ensure!(
                    other == records,
                    "score sidecar record counts differ: {}={records}, {}={other}",
                    inputs[0].display(),
                    input.display()
                );
            }
            for input in inputs {
                ensure_safe_output_path(out_scores, input)?;
                ensure_safe_output_path(&staging, input)?;
            }
            ensure_distinct_output_paths(out_scores, &staging)?;
            let mut readers = inputs
                .iter()
                .map(|path| Ok(BufReader::with_capacity(BUFFER_SIZE, File::open(path)?)))
                .collect::<Result<Vec<_>>>()?;
            let mut writer = BufWriter::with_capacity(BUFFER_SIZE, File::create(&staging)?);
            let mut input_chunks = vec![Vec::with_capacity(chunk_records * 2); inputs.len()];
            let mut out_chunk = Vec::with_capacity(chunk_records * 2);
            let mut done = 0u64;
            while done < records {
                let current = (records - done).min(chunk_records as u64) as usize;
                for (reader, chunk) in readers.iter_mut().zip(input_chunks.iter_mut()) {
                    read_bytes(reader, chunk, current * 2)?;
                }
                out_chunk.clear();
                out_chunk.resize(current * 2, 0);
                out_chunk.par_chunks_mut(2).enumerate().for_each_init(
                    || Vec::with_capacity(input_chunks.len()),
                    |row, (index, out)| {
                        row.clear();
                        row.extend(input_chunks.iter().map(|chunk| {
                            i16::from_le_bytes([chunk[index * 2], chunk[index * 2 + 1]])
                        }));
                        out.copy_from_slice(&mean_score_in_winrate_space(row, scale).to_le_bytes());
                    },
                );
                writer.write_all(&out_chunk)?;
                done += current as u64;
            }
            writer.flush()?;
            writer.into_inner()?.sync_all()?;
            let expected = records * 2;
            let actual = file_size(&staging)?;
            anyhow::ensure!(
                actual == expected,
                "score output size mismatch: expected={expected}, actual={actual}"
            );
            publish_staged(&[(&staging, out_scores)])?;
            Ok(records)
        })();
    if result.is_err()
        && inputs.iter().all(|input| ensure_safe_output_path(&staging, input).is_ok())
    {
        remove_staging(&[staging]);
    }
    result
}

fn publish_staged(outputs: &[(&Path, &Path)]) -> Result<()> {
    let mut published: Vec<&Path> = Vec::new();
    for (index, &(staging, output)) in outputs.iter().enumerate() {
        if let Err(error) = fs::rename(staging, output) {
            let unpublished_outputs: Vec<&Path> =
                outputs[index..].iter().map(|(_, path)| *path).collect();
            let unpublished_staging: Vec<PathBuf> =
                outputs[index..].iter().map(|(path, _)| (*path).to_path_buf()).collect();
            remove_staging(&unpublished_staging);
            let format_paths = |paths: &[&Path]| {
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let unpublished_staging_refs: Vec<&Path> =
                unpublished_staging.iter().map(PathBuf::as_path).collect();
            let publish_state = if published.is_empty() {
                "publish 未完了"
            } else {
                "部分 publish 状態"
            };
            return Err(error).with_context(|| {
                format!(
                    "{} -> {} の publish に失敗（{publish_state}）。publish 済み最終出力=[{}]; 未 publish 最終出力=[{}]; cleanup 対象の未 publish staging=[{}]",
                    staging.display(),
                    output.display(),
                    format_paths(&published),
                    format_paths(&unpublished_outputs),
                    format_paths(&unpublished_staging_refs)
                )
            });
        }
        published.push(output);
    }
    // rename の永続化: crash 後に publish 済みエントリが巻き戻らないよう親 directory を sync。
    let mut synced: Vec<&Path> = Vec::new();
    for (_, output) in outputs {
        let parent =
            output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !synced.contains(&parent) {
            sync_directory(parent)?;
            synced.push(parent);
        }
    }
    Ok(())
}

fn embed_with_chunk_records(
    base: &Path,
    scores: &Path,
    mask: &Path,
    out: &Path,
    chunk_records: usize,
) -> Result<EmbedStats> {
    anyhow::ensure!(
        chunk_records > 0 && chunk_records.is_multiple_of(8),
        "chunk_records must be a positive multiple of 8"
    );
    let records = checked_psv_records(base)?;
    anyhow::ensure!(records > 0, "{} が空です (0 レコード)", base.display());
    checked_sidecar_sizes(scores, mask, records)?;
    let staging = partial_path(out);
    for input in [base, scores, mask] {
        ensure_safe_output_path(out, input)?;
        ensure_safe_output_path(&staging, input)?;
    }
    ensure_distinct_output_paths(out, &staging)?;

    let result = (|| {
        let mut base_reader = BufReader::with_capacity(BUFFER_SIZE, File::open(base)?);
        let mut score_reader = BufReader::with_capacity(BUFFER_SIZE, File::open(scores)?);
        let mut mask_reader = BufReader::with_capacity(BUFFER_SIZE, File::open(mask)?);
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, File::create(&staging)?);
        let mut base_chunk = Vec::with_capacity(chunk_records * RECORD_SIZE);
        let mut score_chunk = Vec::with_capacity(chunk_records * 2);
        let mut mask_chunk = Vec::with_capacity(chunk_records.div_ceil(8));
        let mut stats = EmbedStats::default();

        while stats.records < records {
            let current_records = (records - stats.records).min(chunk_records as u64) as usize;
            read_bytes(&mut base_reader, &mut base_chunk, current_records * RECORD_SIZE)?;
            read_bytes(&mut score_reader, &mut score_chunk, current_records * 2)?;
            read_bytes(&mut mask_reader, &mut mask_chunk, current_records.div_ceil(8))?;

            for (offset, record) in
                base_chunk.as_chunks_mut::<RECORD_SIZE>().0.iter_mut().enumerate()
            {
                if record[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2] != [0, 0] {
                    stats.overwritten_nonzero_move16 += 1;
                }
                if record[PADDING_OFFSET] != 0 {
                    stats.overwritten_nonzero_padding += 1;
                }
                record[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2]
                    .copy_from_slice(&score_chunk[offset * 2..offset * 2 + 2]);
                record[PADDING_OFFSET] = (mask_chunk[offset / 8] >> (offset % 8)) & 1;
            }
            writer.write_all(&base_chunk)?;
            stats.records += current_records as u64;
        }

        writer.flush()?;
        writer.into_inner()?.sync_all()?;
        let expected = records * RECORD_SIZE as u64;
        let actual = file_size(&staging)?;
        anyhow::ensure!(
            actual == expected,
            "output size mismatch: expected={expected}, actual={actual}"
        );
        publish_staged(&[(&staging, out)])?;
        Ok(stats)
    })();
    if result.is_err() {
        remove_staging(&[staging]);
    }
    result
}

fn output_paths<'a>(
    out_base: Option<&'a Path>,
    out_scores: Option<&'a Path>,
    out_mask: Option<&'a Path>,
) -> Vec<&'a Path> {
    [out_base, out_scores, out_mask].into_iter().flatten().collect()
}

fn check_extract_paths(dual: &Path, outputs: &[&Path], staging_paths: &[&Path]) -> Result<()> {
    anyhow::ensure!(!outputs.is_empty(), "少なくとも 1 つの出力を指定してください");
    let all_paths: Vec<&Path> = outputs.iter().chain(staging_paths).copied().collect();
    for path in &all_paths {
        ensure_safe_output_path(path, dual)?;
    }
    for i in 0..all_paths.len() {
        for j in i + 1..all_paths.len() {
            ensure_distinct_output_paths(all_paths[i], all_paths[j])?;
        }
    }
    Ok(())
}

fn create_writer(path: Option<&Path>) -> Result<Option<BufWriter<File>>> {
    path.map(|path| {
        File::create(path)
            .with_context(|| format!("{} を作成できません", path.display()))
            .map(|file| BufWriter::with_capacity(BUFFER_SIZE, file))
    })
    .transpose()
}

fn extract(
    dual: &Path,
    out_base: Option<&Path>,
    out_scores: Option<&Path>,
    out_mask: Option<&Path>,
) -> Result<ExtractStats> {
    extract_with_chunk_records(dual, out_base, out_scores, out_mask, CHUNK_RECORDS)
}

fn extract_with_chunk_records(
    dual: &Path,
    out_base: Option<&Path>,
    out_scores: Option<&Path>,
    out_mask: Option<&Path>,
    chunk_records: usize,
) -> Result<ExtractStats> {
    anyhow::ensure!(
        chunk_records > 0 && chunk_records.is_multiple_of(8),
        "chunk_records must be a positive multiple of 8"
    );
    let records = checked_psv_records(dual)?;
    anyhow::ensure!(records > 0, "{} が空です (0 レコード)", dual.display());
    let outputs = output_paths(out_base, out_scores, out_mask);
    let base_staging = out_base.map(partial_path);
    let scores_staging = out_scores.map(partial_path);
    let mask_staging = out_mask.map(partial_path);
    let staging_paths =
        output_paths(base_staging.as_deref(), scores_staging.as_deref(), mask_staging.as_deref());
    check_extract_paths(dual, &outputs, &staging_paths)?;
    let owned_staging_paths: Vec<PathBuf> =
        staging_paths.iter().map(|path| path.to_path_buf()).collect();

    let result = (|| {
        let mut reader = BufReader::with_capacity(BUFFER_SIZE, File::open(dual)?);
        let mut base_writer = create_writer(base_staging.as_deref())?;
        let mut score_writer = create_writer(scores_staging.as_deref())?;
        let mut mask_writer = create_writer(mask_staging.as_deref())?.map(BitmapWriter::new);
        // 予測パス比較は case-insensitive filesystem の alias を見逃すため、
        // 作成済み staging の実体でも同一性を検査する (書き込み前)。staging の
        // 作成が別出力の最終パスを実体化させるケースがあるため、最終出力との
        // クロス比較も掛ける。
        ensure_created_paths_distinct(&staging_paths)?;
        ensure_no_entity_overlap(&staging_paths, &outputs)?;
        let mut dual_chunk = Vec::with_capacity(chunk_records * RECORD_SIZE);
        let mut score_chunk = Vec::with_capacity(chunk_records * 2);
        let mut stats = ExtractStats::default();

        while stats.records < records {
            let current_records = (records - stats.records).min(chunk_records as u64) as usize;
            read_bytes(&mut reader, &mut dual_chunk, current_records * RECORD_SIZE)?;

            for (offset, record) in dual_chunk.as_chunks::<RECORD_SIZE>().0.iter().enumerate() {
                let row = stats.records + offset as u64;
                anyhow::ensure!(
                    record[PADDING_OFFSET] & !1 == 0,
                    "dual padding bit1-7 is non-zero at row {row}: 0x{:02x}",
                    record[PADDING_OFFSET]
                );
            }

            if let Some(writer) = &mut score_writer {
                score_chunk.clear();
                score_chunk.reserve(current_records * 2);
                for record in dual_chunk.as_chunks::<RECORD_SIZE>().0 {
                    score_chunk.extend_from_slice(&record[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2]);
                }
                writer.write_all(&score_chunk)?;
            }
            if let Some(writer) = &mut mask_writer {
                for record in dual_chunk.as_chunks::<RECORD_SIZE>().0 {
                    writer.push(record[PADDING_OFFSET] & 1 != 0)?;
                }
            }
            // score / mask の gather 後なら dual_chunk を直接 base 化してよい
            // (chunk 全量の複製を避ける)。
            if let Some(writer) = &mut base_writer {
                for record in dual_chunk.as_chunks_mut::<RECORD_SIZE>().0 {
                    record[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2].fill(0);
                    record[PADDING_OFFSET] = 0;
                }
                writer.write_all(&dual_chunk)?;
            }
            stats.records += current_records as u64;
        }

        for writer in [base_writer, score_writer].into_iter().flatten() {
            writer.into_inner()?.sync_all()?;
        }
        if let Some(writer) = mask_writer {
            writer.finish()?.into_inner()?.sync_all()?;
        }

        if let Some(path) = &base_staging {
            let expected = records * RECORD_SIZE as u64;
            anyhow::ensure!(file_size(path)? == expected, "base output size mismatch");
        }
        if let Some(path) = &scores_staging {
            let expected = records * 2;
            anyhow::ensure!(file_size(path)? == expected, "score output size mismatch");
        }
        if let Some(path) = &mask_staging {
            let expected = records.div_ceil(8);
            anyhow::ensure!(file_size(path)? == expected, "mask output size mismatch");
        }

        let publish_outputs: Vec<(&Path, &Path)> = [
            base_staging.as_deref().zip(out_base),
            scores_staging.as_deref().zip(out_scores),
            mask_staging.as_deref().zip(out_mask),
        ]
        .into_iter()
        .flatten()
        .collect();
        publish_staged(&publish_outputs)?;
        Ok(stats)
    })();
    if result.is_err() {
        remove_staging(&owned_staging_paths);
    }
    result
}

fn move16_is_legal(pos: &Position, move16: u16) -> bool {
    let mv = psv_move16_to_move(move16);
    !mv.is_none() && is_legal_psv_move(pos, mv)
}

/// `floor(i * total / count)` (`i=0..count`) で選ばれる等間隔行か判定する。
fn is_sampled_row(row: u64, total: u64, count: u64) -> bool {
    if count == 0 || total == 0 {
        return false;
    }
    if count >= total {
        return true;
    }
    let row = u128::from(row);
    let total = u128::from(total);
    let count = u128::from(count);
    let sample_index = (row * count).div_ceil(total);
    sample_index < count && sample_index * total / count == row
}

fn check_record(
    record: &[u8],
    row: u64,
    records: u64,
    sample_records: u64,
    dl_abs_max: u32,
) -> RecordCheck {
    let padding = record[PADDING_OFFSET];
    let dl_score = i16::from_le_bytes([record[DL_SCORE_OFFSET], record[DL_SCORE_OFFSET + 1]]);
    let sampled = is_sampled_row(row, records, sample_records);
    let mut check = RecordCheck {
        sampled,
        reserved_padding_nonzero: padding & !1 != 0,
        dl_abs_exceeded: i32::from(dl_score).unsigned_abs() > dl_abs_max,
        ..RecordCheck::default()
    };
    if !sampled {
        return check;
    }

    let psv = PackedSfenValue::from_bytes(record).expect("固定長レコード");
    let Ok(parts) = unpack_sfen_to_parts(&psv.sfen) else {
        check.decode_error = true;
        return check;
    };
    let mut pos = Position::new();
    if pos.set_from_parts(&parts.board, &parts.hands, parts.side_to_move).is_err() {
        check.decode_error = true;
        return check;
    }
    let expected_entered = classify(&pos) == ENTERED_TIER;
    check.entered_mismatch = (padding & 1 != 0) != expected_entered;
    check.move_like = move16_is_legal(
        &pos,
        u16::from_le_bytes([record[DL_SCORE_OFFSET], record[DL_SCORE_OFFSET + 1]]),
    );
    check
}

fn scan_dual(path: &Path, config: ValidateConfig) -> Result<ValidationStats> {
    anyhow::ensure!(
        config.max_move_like_frac.is_finite() && (0.0..=1.0).contains(&config.max_move_like_frac),
        "--max-move-like-frac は 0.0..=1.0 の有限値で指定してください"
    );
    let size = file_size(path)?;
    let records = size / RECORD_SIZE as u64;
    let sample_records = config.sample.unwrap_or(records).min(records);
    let mut reader = BufReader::with_capacity(BUFFER_SIZE, File::open(path)?);
    let mut chunk = Vec::with_capacity(CHUNK_RECORDS * RECORD_SIZE);
    let mut stats = ValidationStats {
        records,
        trailing_bytes: size % RECORD_SIZE as u64,
        ..ValidationStats::default()
    };
    let mut first_row = 0u64;

    while first_row < records {
        let chunk_records = (records - first_row).min(CHUNK_RECORDS as u64) as usize;
        read_bytes(&mut reader, &mut chunk, chunk_records * RECORD_SIZE)?;
        let checks: Vec<RecordCheck> = chunk
            .par_chunks_exact(RECORD_SIZE)
            .enumerate()
            .map(|(offset, record)| {
                check_record(
                    record,
                    first_row + offset as u64,
                    records,
                    sample_records,
                    config.dl_abs_max,
                )
            })
            .collect();
        for (offset, check) in checks.into_iter().enumerate() {
            let row = first_row + offset as u64;
            if check.sampled {
                stats.sampled_records += 1;
            }
            if check.reserved_padding_nonzero {
                stats.reserved_padding_nonzero += 1;
                stats.first_reserved_padding_row.get_or_insert(row);
            }
            if check.entered_mismatch {
                stats.entered_mismatches += 1;
                stats.first_entered_mismatch_row.get_or_insert(row);
            }
            if check.dl_abs_exceeded {
                stats.dl_abs_exceeded += 1;
                stats.first_dl_abs_exceeded_row.get_or_insert(row);
            }
            if check.move_like {
                stats.move_like += 1;
            }
            if check.decode_error {
                stats.decode_errors += 1;
                stats.first_decode_error_row.get_or_insert(row);
            }
        }
        first_row += chunk_records as u64;
    }
    Ok(stats)
}

fn move_like_fraction(stats: &ValidationStats) -> f64 {
    if stats.sampled_records == 0 {
        0.0
    } else {
        stats.move_like as f64 / stats.sampled_records as f64
    }
}

fn validation_failures(stats: &ValidationStats, config: ValidateConfig) -> Vec<String> {
    let mut failures = Vec::new();
    if stats.records == 0 {
        failures.push("レコードが 0 件です".to_owned());
    }
    if stats.trailing_bytes != 0 {
        failures.push(format!("末尾に {} byte の端数があります", stats.trailing_bytes));
    }
    if stats.reserved_padding_nonzero != 0 {
        failures.push(format!(
            "padding bit1-7 非ゼロ: {} 行（先頭 row {}）",
            stats.reserved_padding_nonzero,
            stats.first_reserved_padding_row.expect("count is non-zero")
        ));
    }
    if stats.entered_mismatches != 0 {
        failures.push(format!(
            "entered bit 不一致: {} 行（先頭 row {}）",
            stats.entered_mismatches,
            stats.first_entered_mismatch_row.expect("count is non-zero")
        ));
    }
    if stats.dl_abs_exceeded != 0 {
        failures.push(format!(
            "|DL score| > {}: {} 行（先頭 row {}）",
            config.dl_abs_max,
            stats.dl_abs_exceeded,
            stats.first_dl_abs_exceeded_row.expect("count is non-zero")
        ));
    }
    if stats.decode_errors != 0 {
        failures.push(format!(
            "局面 decode エラー: {} 行（先頭 row {}）",
            stats.decode_errors,
            stats.first_decode_error_row.expect("count is non-zero")
        ));
    }
    let fraction = move_like_fraction(stats);
    if stats.sampled_records != 0 && fraction > config.max_move_like_frac {
        failures
            .push(format!("move-like fraction {:.6} > {:.6}", fraction, config.max_move_like_frac));
    }
    failures
}

fn print_validation_stats(stats: &ValidationStats, config: ValidateConfig, passed: bool) {
    println!("status={}", if passed { "PASS" } else { "FAIL" });
    println!("records={}", stats.records);
    println!("trailing_bytes={}", stats.trailing_bytes);
    println!("sampled_records={}", stats.sampled_records);
    println!("reserved_padding_nonzero={}", stats.reserved_padding_nonzero);
    println!("entered_mismatches={}", stats.entered_mismatches);
    println!("dl_abs_exceeded={} (limit={})", stats.dl_abs_exceeded, config.dl_abs_max);
    println!("decode_errors={}", stats.decode_errors);
    println!(
        "move_like={} fraction={:.6} (fail_above={:.6})",
        stats.move_like,
        move_like_fraction(stats),
        config.max_move_like_frac
    );
}

fn validate(path: &Path, config: ValidateConfig) -> Result<ValidationStats> {
    let stats = scan_dual(path, config)?;
    let failures = validation_failures(&stats, config);
    print_validation_stats(&stats, config, failures.is_empty());
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
    Ok(stats)
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::DistillScores {
            dual,
            teacher_scores,
            teacher_weight,
            scale,
            entered,
            out_scores,
        } => {
            let records = distill_scores(
                &dual,
                &teacher_scores,
                teacher_weight,
                scale,
                entered,
                &out_scores,
            )?;
            println!("records={records}");
        }
        Command::MeanScores {
            scores,
            scale,
            out_scores,
        } => {
            let records = mean_scores(&scores, scale, &out_scores)?;
            println!("records={records}");
        }
        Command::DumpScores { base, out_scores } => {
            let stats = dump_scores(&base, &out_scores)?;
            println!("records={}", stats.records);
        }
        Command::Embed {
            base,
            scores,
            mask,
            out,
        } => {
            let stats = embed(&base, &scores, &mask, &out)?;
            println!("records={}", stats.records);
            println!("overwritten_nonzero_move16={}", stats.overwritten_nonzero_move16);
            println!("overwritten_nonzero_padding={}", stats.overwritten_nonzero_padding);
        }
        Command::Extract {
            dual,
            out_base,
            out_scores,
            out_mask,
        } => {
            let stats =
                extract(&dual, out_base.as_deref(), out_scores.as_deref(), out_mask.as_deref())?;
            println!("records={}", stats.records);
        }
        Command::Validate {
            dual,
            sample,
            dl_abs_max,
            max_move_like_frac,
        } => {
            validate(
                &dual,
                ValidateConfig {
                    sample,
                    dl_abs_max,
                    max_move_like_frac,
                },
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::movegen::{MoveList, generate_legal_all};
    use tempfile::tempdir;
    use tools::packed_sfen::{move_to_psv_move16, pack_position};

    fn write_sidecar(path: &Path, scores: &[i16]) {
        let bytes: Vec<u8> = scores.iter().flat_map(|score| score.to_le_bytes()).collect();
        fs::write(path, bytes).unwrap();
    }

    fn read_sidecar(path: &Path) -> Vec<i16> {
        fs::read(path)
            .unwrap()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| i16::from_le_bytes(*bytes))
            .collect()
    }

    #[test]
    fn winrate_mean_matches_the_logistic_average() {
        let reference = |scores: &[i16], scale: f64| {
            let p =
                scores.iter().map(|&s| 1.0 / (1.0 + (-f64::from(s) / scale).exp())).sum::<f64>()
                    / scores.len() as f64;
            (scale * (p / (1.0 - p)).ln()).round() as i16
        };
        for scores in [
            [0, 600].as_slice(),
            &[-1200, 300],
            &[4144, -4144],
            &[10000, 0],
            &[-10000, 2500, 700],
            &[123, 124],
        ] {
            assert_eq!(
                mean_score_in_winrate_space(scores, 600.0),
                reference(scores, 600.0),
                "{scores:?}"
            );
        }
        assert_eq!(mean_score_in_winrate_space(&[600, -600], 600.0), 0);
        // 600 * ln 3: 勝率 0.5 と 1 に近い値の平均は 0.75。
        assert_eq!(mean_score_in_winrate_space(&[0, 32767], 600.0), 659);
        assert_eq!(mean_score_in_winrate_space(&[32767, 32767], 600.0), 32767);
        assert_eq!(mean_score_in_winrate_space(&[i16::MIN, i16::MIN], 600.0), -32767);
        assert_eq!(mean_score_in_winrate_space(&[-32767, -32000], 600.0), -32268);
        // e^{-|x|} が 0 に落ちる小さい scale では log 空間の計算に切り替える。
        assert_eq!(mean_score_in_winrate_space(&[30000, 31000], 1.0), 30001);
        assert_eq!(mean_score_in_winrate_space(&[-30000, -31000], 1.0), -30001);
        // e^{-|x|} が非正規化数になる域。log 空間なら 29790 + 40 ln 2 ≒ 29817.7。
        assert_eq!(mean_score_in_winrate_space(&[29790, 31000], 40.0), 29818);
        assert_eq!(mean_score_in_winrate_space(&[-29790, -31000], 40.0), -29818);
        // 和の大きさで分岐が変わる境の前後でも、log 空間の値と 1 cp 以内で連続する。
        for score in [26000, 26400, 26500, 26600, 27000] {
            let linear = mean_score_in_winrate_space(&[score, 32767], 40.0);
            assert!(
                (i32::from(linear) - (i32::from(score) + 28)).abs() <= 1,
                "{score} -> {linear}"
            );
        }
        for score in [-32767, -4144, -1, 0, 1, 777, 32767] {
            assert_eq!(mean_score_in_winrate_space(&[score, score, score], 290.0), score);
        }
    }

    #[test]
    fn distill_scores_uses_the_gated_original_and_explicit_entered_policy() {
        assert_eq!(blend_distillation_scores(i16::MIN, -32767, 0.25, 600.0), i16::MIN);
        assert_eq!(blend_distillation_scores(100, 200, 0.5, 1e20), 150);
        let dir = tempdir().unwrap();
        let dual = dir.path().join("base.psv");
        let teacher = dir.path().join("teacher.i16");
        let out = dir.path().join("out.i16");
        let mut rows = [[0u8; RECORD_SIZE]; 2];
        for row in &mut rows {
            row[SCORE_OFFSET..SCORE_OFFSET + 2].copy_from_slice(&(-300i16).to_le_bytes());
            row[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2].copy_from_slice(&600i16.to_le_bytes());
        }
        rows[1][PADDING_OFFSET] = 1;
        fs::write(&dual, rows.as_flattened()).unwrap();
        fs::write(&teacher, [0i16; 2].map(i16::to_le_bytes).as_flattened()).unwrap();

        for (weight, policy, expected) in [
            (0.0, EnteredPolicy::Blend, [600i16, -300]),
            (1.0, EnteredPolicy::Blend, [0, 0]),
            (1.0, EnteredPolicy::KeepOriginal, [0, -300]),
            (0.25, EnteredPolicy::Blend, [434, -223]),
            (0.25, EnteredPolicy::KeepOriginal, [434, -300]),
        ] {
            assert_eq!(distill_scores(&dual, &teacher, weight, 600.0, policy, &out).unwrap(), 2);
            assert_eq!(fs::read(&out).unwrap(), expected.map(i16::to_le_bytes).as_flattened());
        }
        let complete = fs::read(&out).unwrap();
        rows[1][PADDING_OFFSET] = 2;
        fs::write(&dual, rows.as_flattened()).unwrap();
        let error =
            distill_scores(&dual, &teacher, 0.25, 600.0, EnteredPolicy::Blend, &out).unwrap_err();
        assert!(error.to_string().contains("row 1"));
        assert_eq!(fs::read(&out).unwrap(), complete);

        fs::write(&teacher, [0u8; 2]).unwrap();
        let error =
            distill_scores(&dual, &teacher, 0.25, 600.0, EnteredPolicy::Blend, &out).unwrap_err();
        assert!(error.to_string().contains("expected 2"));
        assert_eq!(fs::read(&out).unwrap(), complete);
    }

    #[test]
    fn mean_scores_streams_in_chunks_and_checks_inputs() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("a.i16");
        let b = dir.path().join("b.i16");
        let first: Vec<i16> = (0..37).map(|i| i * 97 - 1800).collect();
        let second: Vec<i16> = (0..37).map(|i| 1500 - i * 61).collect();
        write_sidecar(&a, &first);
        write_sidecar(&b, &second);
        let expected: Vec<i16> = first
            .iter()
            .zip(&second)
            .map(|(&x, &y)| mean_score_in_winrate_space(&[x, y], 600.0))
            .collect();
        for chunk in [1, 5, 37, 64] {
            let out = dir.path().join(format!("mean-{chunk}.i16"));
            let records =
                mean_scores_with_chunk_records(&[a.clone(), b.clone()], 600.0, &out, chunk)
                    .unwrap();
            assert_eq!(records, 37);
            assert_eq!(read_sidecar(&out), expected);
        }

        let short = dir.path().join("short.i16");
        write_sidecar(&short, &first[..36]);
        let odd = dir.path().join("odd.i16");
        fs::write(&odd, [0u8; 3]).unwrap();
        let out = dir.path().join("rejected.i16");
        for inputs in [
            vec![a.clone()],
            vec![a.clone(), short],
            vec![a.clone(), odd],
        ] {
            assert!(mean_scores(&inputs, 600.0, &out).is_err(), "{inputs:?}");
            assert!(!out.exists());
            assert!(!partial_path(&out).exists());
        }
        assert!(mean_scores(&[a.clone(), b.clone()], 0.0, &out).is_err());
        assert!(!out.exists());
        assert!(mean_scores(&[a.clone(), b.clone()], 600.0, &a).is_err());
        assert_eq!(read_sidecar(&a), first);

        // 失敗しても既存の最終出力は変わらず、前回の .partial は消える。
        let kept = dir.path().join("kept.i16");
        write_sidecar(&kept, &[7, 8]);
        fs::write(partial_path(&kept), [1u8; 5]).unwrap();
        let reversed = dir.path().join("reversed.i16");
        write_sidecar(&reversed, &first[..36]);
        assert!(mean_scores(&[a.clone(), reversed], 600.0, &kept).is_err());
        assert_eq!(read_sidecar(&kept), [7, 8]);
        assert!(!partial_path(&kept).exists());

        // 入力が <出力>.partial そのものなら、拒否しても入力を消さない。
        let target = dir.path().join("target.i16");
        let staging_input = partial_path(&target);
        write_sidecar(&staging_input, &second);
        assert!(mean_scores(&[a.clone(), staging_input.clone()], 600.0, &target).is_err());
        assert_eq!(read_sidecar(&staging_input), second);

        // 3 本の平均と、空の入力。
        let c = dir.path().join("c.i16");
        let third: Vec<i16> = (0..37).map(|i| (i % 5) * 900 - 1800).collect();
        write_sidecar(&c, &third);
        let three = dir.path().join("three.i16");
        mean_scores(&[a.clone(), b.clone(), c.clone()], 600.0, &three).unwrap();
        let expected_three: Vec<i16> = (0..37)
            .map(|i| mean_score_in_winrate_space(&[first[i], second[i], third[i]], 600.0))
            .collect();
        assert_eq!(read_sidecar(&three), expected_three);
        let empty_a = dir.path().join("empty-a.i16");
        let empty_b = dir.path().join("empty-b.i16");
        fs::write(&empty_a, []).unwrap();
        fs::write(&empty_b, []).unwrap();
        let empty_out = dir.path().join("empty-out.i16");
        assert_eq!(mean_scores(&[empty_a, empty_b], 600.0, &empty_out).unwrap(), 0);
        assert_eq!(fs::metadata(&empty_out).unwrap().len(), 0);
    }

    #[cfg(unix)]
    fn symlink_file(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    #[cfg(windows)]
    fn symlink_file(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(original, link)
    }

    fn record(sfen: &str, score: i16, move16: u16, padding: u8) -> Result<[u8; RECORD_SIZE]> {
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
        Ok(PackedSfenValue {
            sfen: pack_position(&pos),
            score,
            move16,
            game_ply: 1,
            game_result: 0,
            padding,
        }
        .to_bytes())
    }

    fn base_records(count: usize, move16: u16) -> Result<Vec<u8>> {
        let sfens = [
            "4K3k/9/9/9/9/9/9/9/9 b - 1",
            "4k4/9/9/9/4K4/9/9/9/9 b - 1",
            "4k4/9/9/9/9/9/9/9/4K4 b - 1",
        ];
        let mut bytes = Vec::with_capacity(count * RECORD_SIZE);
        for i in 0..count {
            bytes.extend_from_slice(&record(sfens[i % 3], i as i16, move16, 0)?);
        }
        Ok(bytes)
    }

    fn sidecars(count: usize, dl_score: i16) -> (Vec<u8>, Vec<u8>) {
        let mut scores = Vec::with_capacity(count * 2);
        let mut mask = vec![0u8; count.div_ceil(8)];
        for i in 0..count {
            scores.extend_from_slice(&dl_score.to_le_bytes());
            if i % 3 == 0 {
                mask[i / 8] |= 1 << (i % 8);
            }
        }
        (scores, mask)
    }

    fn write_embed_inputs(
        dir: &Path,
        count: usize,
        move16: u16,
        dl_score: i16,
    ) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let base = dir.join("base.psv");
        let scores = dir.join("dl.i16");
        let mask = dir.join("entered.bits");
        let (score_bytes, mask_bytes) = sidecars(count, dl_score);
        fs::write(&base, base_records(count, move16)?)?;
        fs::write(&scores, score_bytes)?;
        fs::write(&mask, mask_bytes)?;
        Ok((base, scores, mask))
    }

    fn valid_config() -> ValidateConfig {
        ValidateConfig {
            sample: None,
            dl_abs_max: DEFAULT_DL_ABS_MAX,
            max_move_like_frac: DEFAULT_MAX_MOVE_LIKE_FRAC,
        }
    }

    #[test]
    fn embed_extract_roundtrip_at_bitmap_boundaries() -> Result<()> {
        for count in [7, 8, 9, 17] {
            let dir = tempdir()?;
            let (base, scores, mask) = write_embed_inputs(dir.path(), count, 0, -1)?;
            let dual = dir.path().join("dual.psv");
            let extracted_base = dir.path().join("extracted.psv");
            let extracted_scores = dir.path().join("extracted.i16");
            let extracted_mask = dir.path().join("extracted.bits");
            embed(&base, &scores, &mask, &dual)?;
            extract(&dual, Some(&extracted_base), Some(&extracted_scores), Some(&extracted_mask))?;
            assert_eq!(fs::read(&extracted_base)?, fs::read(&base)?);
            assert_eq!(fs::read(&extracted_scores)?, fs::read(&scores)?);
            assert_eq!(fs::read(&extracted_mask)?, fs::read(&mask)?);
        }
        Ok(())
    }

    #[test]
    fn dump_embed_extract_scores_roundtrip() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("plain.psv");
        let dumped_scores = dir.path().join("dumped.i16");
        let mask = dir.path().join("entered.bits");
        let dual = dir.path().join("dual.psv");
        let extracted_scores = dir.path().join("extracted.i16");
        fs::write(&base, base_records(17, 0)?)?;
        fs::write(&mask, sidecars(17, 0).1)?;

        let stats = dump_scores(&base, &dumped_scores)?;
        embed(&base, &dumped_scores, &mask, &dual)?;
        extract(&dual, None, Some(&extracted_scores), None)?;

        assert_eq!(stats.records, 17);
        assert_eq!(fs::read(&extracted_scores)?, fs::read(&dumped_scores)?);
        Ok(())
    }

    #[test]
    fn dump_scores_handles_empty_single_and_chunk_boundary_inputs() -> Result<()> {
        const TEST_CHUNK_RECORDS: usize = 3;
        for count in [0, 1, TEST_CHUNK_RECORDS + 1] {
            let dir = tempdir()?;
            let base = dir.path().join("plain.psv");
            let output = dir.path().join("scores.i16");
            fs::write(&base, base_records(count, 0x5678)?)?;

            let stats = dump_scores_with_chunk_records(&base, &output, TEST_CHUNK_RECORDS)?;

            assert_eq!(stats.records, count as u64);
            let actual = fs::read(output)?;
            let expected: Vec<u8> =
                (0..count).flat_map(|score| (score as i16).to_le_bytes()).collect();
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    fn dump_scores_reads_score_column_little_endian_golden() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("plain.psv");
        let output = dir.path().join("scores.i16");
        fs::write(&base, record("4k4/9/9/9/9/9/9/9/4K4 b - 1", 0x1234, 0x5678, 0)?)?;

        dump_scores(&base, &output)?;

        assert_eq!(fs::read(output)?, [0x34, 0x12]);
        Ok(())
    }

    #[test]
    fn dump_scores_rejects_trailing_bytes_without_output() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("plain.psv");
        let output = dir.path().join("scores.i16");
        fs::write(&base, [0u8; RECORD_SIZE + 1])?;

        assert!(dump_scores(&base, &output).is_err());
        assert!(!output.exists());
        assert!(!partial_path(&output).exists());
        Ok(())
    }

    #[test]
    fn dump_scores_rejects_output_equal_to_base_without_truncating() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("plain.psv");
        fs::write(&base, base_records(1, 0)?)?;
        let original = fs::read(&base)?;

        assert!(dump_scores(&base, &base).is_err());
        assert_eq!(fs::read(base)?, original);
        Ok(())
    }

    #[test]
    fn dump_scores_base_named_like_staging_is_rejected_without_deleting_input() -> Result<()> {
        let dir = tempdir()?;
        let out = dir.path().join("scores.i16");
        let base = partial_path(&out);
        let original = base_records(1, 0)?;
        fs::write(&base, &original)?;

        assert!(dump_scores(&base, &out).is_err());
        assert_eq!(fs::read(&base)?, original);
        Ok(())
    }

    #[test]
    fn dump_scores_error_preserves_existing_output_and_removes_staging() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("plain.psv");
        let output = dir.path().join("scores.i16");
        let sentinel = b"existing scores";
        fs::write(&base, [0u8; RECORD_SIZE + 1])?;
        fs::write(&output, sentinel)?;
        fs::write(partial_path(&output), b"stale partial")?;

        assert!(dump_scores(&base, &output).is_err());
        assert_eq!(fs::read(&output)?, sentinel);
        assert!(!partial_path(&output).exists());
        Ok(())
    }

    #[test]
    fn embed_writes_dl_score_little_endian_golden() -> Result<()> {
        // roundtrip は両方向を同じ実装で処理するため byte swap を検出できない。
        // 生成物の生 byte を golden 値で直接固定する。
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 1, 0, 0x1234)?;
        fs::write(&mask, [1u8])?;
        let dual = dir.path().join("dual.psv");
        embed(&base, &scores, &mask, &dual)?;
        let bytes = fs::read(&dual)?;
        assert_eq!(&bytes[DL_SCORE_OFFSET..DL_SCORE_OFFSET + 2], &[0x34, 0x12]);
        assert_eq!(bytes[PADDING_OFFSET], 1);

        let extracted_scores = dir.path().join("extracted.i16");
        extract(&dual, None, Some(&extracted_scores), None)?;
        assert_eq!(fs::read(&extracted_scores)?, vec![0x34, 0x12]);
        Ok(())
    }

    #[test]
    fn embed_and_extract_reject_empty_inputs() -> Result<()> {
        let dir = tempdir()?;
        let base = dir.path().join("base.psv");
        let scores = dir.path().join("dl.i16");
        let mask = dir.path().join("entered.bits");
        let dual = dir.path().join("dual.psv");
        for path in [&base, &scores, &mask, &dual] {
            fs::write(path, [])?;
        }
        assert!(embed(&base, &scores, &mask, &dir.path().join("out.psv")).is_err());
        assert!(extract(&dual, Some(&dir.path().join("out.psv")), None, None).is_err());
        Ok(())
    }

    #[test]
    fn validate_passes_clean_file_at_zero_move_like_threshold() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        let dual = dir.path().join("dual.psv");
        embed(&base, &scores, &mask, &dual)?;
        let config = ValidateConfig {
            max_move_like_frac: 0.0,
            ..valid_config()
        };
        let stats = validate(&dual, config)?;
        assert_eq!(stats.move_like, 0);
        Ok(())
    }

    #[test]
    fn embed_extract_roundtrip_across_streaming_chunk_boundary() -> Result<()> {
        const TEST_CHUNK_RECORDS: usize = 16;
        for count in [
            TEST_CHUNK_RECORDS - 1,
            TEST_CHUNK_RECORDS,
            TEST_CHUNK_RECORDS + 1,
        ] {
            let dir = tempdir()?;
            let (base, scores, mask) = write_embed_inputs(dir.path(), count, 0, -1)?;
            let dual = dir.path().join("dual.psv");
            let extracted_base = dir.path().join("extracted.psv");
            let extracted_scores = dir.path().join("extracted.i16");
            let extracted_mask = dir.path().join("extracted.bits");
            embed_with_chunk_records(&base, &scores, &mask, &dual, TEST_CHUNK_RECORDS)?;
            extract_with_chunk_records(
                &dual,
                Some(&extracted_base),
                Some(&extracted_scores),
                Some(&extracted_mask),
                TEST_CHUNK_RECORDS,
            )?;
            assert_eq!(fs::read(&extracted_base)?, fs::read(&base)?);
            assert_eq!(fs::read(&extracted_scores)?, fs::read(&scores)?);
            assert_eq!(fs::read(&extracted_mask)?, fs::read(&mask)?);
        }
        Ok(())
    }

    #[test]
    fn extract_mask_only_preserves_bits_across_chunk_boundaries() -> Result<()> {
        let bits = [
            true, false, true, false, false, true, false, true, true, false, false, true, true,
            false, false, true, true,
        ];
        let mut dual_bytes = base_records(bits.len(), 0)?;
        for (record, bit) in dual_bytes.as_chunks_mut::<RECORD_SIZE>().0.iter_mut().zip(bits) {
            record[PADDING_OFFSET] = u8::from(bit);
        }
        for chunk_records in [8, 16] {
            let dir = tempdir()?;
            let dual = dir.path().join("dual.psv");
            let mask = dir.path().join("extracted.bits");
            fs::write(&dual, &dual_bytes)?;

            let stats = extract_with_chunk_records(&dual, None, None, Some(&mask), chunk_records)?;

            assert_eq!(stats.records, 17);
            assert_eq!(fs::read(&mask)?, [0xa5, 0x99, 0x01]);
            assert_eq!(fs::read(&dual)?, dual_bytes);
            assert!(!partial_path(&mask).exists());
        }
        Ok(())
    }

    #[test]
    fn embed_counts_overwritten_nonzero_move16() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 42, -1)?;
        let stats = embed(&base, &scores, &mask, &dir.path().join("dual.psv"))?;
        assert_eq!(stats.overwritten_nonzero_move16, 3);
        Ok(())
    }

    #[test]
    fn embed_rejects_mask_size_mismatch() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 9, 0, -1)?;
        fs::write(&mask, [0u8; 1])?;
        assert!(embed(&base, &scores, &mask, &dir.path().join("dual.psv")).is_err());
        Ok(())
    }

    #[test]
    fn embed_rejects_nonzero_unused_mask_bits() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 7, 0, -1)?;
        let mut mask_bytes = fs::read(&mask)?;
        mask_bytes[0] |= 0x80;
        fs::write(&mask, mask_bytes)?;
        assert!(embed(&base, &scores, &mask, &dir.path().join("dual.psv")).is_err());
        Ok(())
    }

    #[test]
    fn embed_overwrites_and_counts_nonzero_base_padding() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        let mut bytes = fs::read(&base)?;
        bytes[PADDING_OFFSET] = 0x02;
        bytes[RECORD_SIZE + PADDING_OFFSET] = 0x03;
        fs::write(&base, bytes)?;
        let dual = dir.path().join("dual.psv");

        let stats = embed(&base, &scores, &mask, &dual)?;

        assert_eq!(stats.overwritten_nonzero_padding, 2);
        let dual_bytes = fs::read(dual)?;
        assert_eq!(dual_bytes[PADDING_OFFSET], 1);
        assert_eq!(dual_bytes[RECORD_SIZE + PADDING_OFFSET], 0);
        assert_eq!(dual_bytes[2 * RECORD_SIZE + PADDING_OFFSET], 0);
        Ok(())
    }

    #[test]
    fn embed_error_preserves_existing_output_and_removes_staging() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        fs::write(&scores, [0u8; 5])?;
        let output = dir.path().join("dual.psv");
        let sentinel = b"existing valid output";
        fs::write(&output, sentinel)?;

        assert!(embed(&base, &scores, &mask, &output).is_err());
        assert_eq!(fs::read(&output)?, sentinel);
        assert!(!partial_path(&output).exists());
        Ok(())
    }

    #[test]
    fn embed_rejects_output_equal_to_input_without_truncating() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        let original = fs::read(&base)?;
        assert!(embed(&base, &scores, &mask, &base).is_err());
        assert_eq!(fs::read(base)?, original);
        Ok(())
    }

    #[test]
    fn embed_rejects_scores_and_mask_as_output_aliases() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        for output in [&scores, &mask] {
            let original = fs::read(output)?;
            assert!(embed(&base, &scores, &mask, output).is_err());
            assert_eq!(fs::read(output)?, original);
        }
        Ok(())
    }

    #[test]
    fn embed_rejects_staging_path_aliasing_input() -> Result<()> {
        let dir = tempdir()?;
        let (_, scores, mask) = write_embed_inputs(dir.path(), 3, 0, -1)?;
        let output = dir.path().join("dual.psv");
        let base = partial_path(&output);
        fs::write(&base, base_records(3, 0)?)?;
        let original = fs::read(&base)?;
        assert!(embed(&base, &scores, &mask, &output).is_err());
        assert_eq!(fs::read(&base)?, original);
        Ok(())
    }

    #[test]
    fn extract_rejects_reserved_padding_bits() -> Result<()> {
        let dir = tempdir()?;
        let dual = dir.path().join("dual.psv");
        fs::write(&dual, record("4k4/9/9/9/9/9/9/9/4K4 b - 1", 0, 1, 2)?)?;
        let error = extract(&dual, Some(&dir.path().join("base.psv")), None, None)
            .expect_err("reserved bit must fail");
        assert!(error.to_string().contains("row 0"));
        Ok(())
    }

    #[test]
    fn extract_error_preserves_all_existing_outputs_and_removes_staging() -> Result<()> {
        let dir = tempdir()?;
        let dual = dir.path().join("dual.psv");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&record("4k4/9/9/9/9/9/9/9/4K4 b - 1", 0, 1, 0)?);
        bytes.extend_from_slice(&record("4k4/9/9/9/9/9/9/9/4K4 b - 1", 0, 1, 2)?);
        fs::write(&dual, bytes)?;
        let outputs = [
            dir.path().join("base.psv"),
            dir.path().join("scores.i16"),
            dir.path().join("mask.bits"),
        ];
        let sentinels: [&[u8]; 3] = [b"base sentinel", b"scores sentinel", b"mask sentinel"];
        for (path, sentinel) in outputs.iter().zip(sentinels) {
            fs::write(path, sentinel)?;
        }

        assert!(extract(&dual, Some(&outputs[0]), Some(&outputs[1]), Some(&outputs[2])).is_err());
        for (path, sentinel) in outputs.iter().zip(sentinels) {
            assert_eq!(fs::read(path)?, sentinel);
            assert!(!partial_path(path).exists());
        }
        Ok(())
    }

    #[test]
    fn extract_publish_failure_keeps_already_published_output() -> Result<()> {
        let dir = tempdir()?;
        let staging_a = dir.path().join("a.partial");
        let staging_b = dir.path().join("b.partial");
        let output_a = dir.path().join("a.out");
        let output_b = dir.path().join("missing-parent").join("b.out");
        fs::write(&output_a, b"sentinel")?;
        fs::write(&staging_a, b"new validated a")?;
        fs::write(&staging_b, b"new validated b")?;

        let error = publish_staged(&[(&staging_a, &output_a), (&staging_b, &output_b)])
            .expect_err("the second publish must fail");

        assert!(!staging_a.exists());
        assert!(!staging_b.exists());
        assert_eq!(fs::read(&output_a)?, b"new validated a");
        assert!(!output_b.exists());
        let message = error.to_string();
        assert!(message.contains("部分 publish 状態"));
        assert!(message.contains("publish 済み最終出力"));
        assert!(message.contains(output_a.to_string_lossy().as_ref()));
        assert!(message.contains("未 publish 最終出力"));
        assert!(message.contains(output_b.to_string_lossy().as_ref()));
        Ok(())
    }

    #[test]
    fn extract_path_aliases_are_rejected_table_driven() -> Result<()> {
        let dir = tempdir()?;
        let dual = dir.path().join("dual.psv");
        fs::write(&dual, [0u8; RECORD_SIZE])?;

        let same = dir.path().join("same.out");
        let hardlink_a = dir.path().join("hardlink-a.out");
        let hardlink_b = dir.path().join("hardlink-b.out");
        fs::write(&hardlink_a, b"output")?;
        fs::hard_link(&hardlink_a, &hardlink_b)?;
        let dual_hardlink = dir.path().join("dual-hardlink.out");
        fs::hard_link(&dual, &dual_hardlink)?;
        let symlink_target = dir.path().join("symlink-target.out");
        let symlink_output = dir.path().join("symlink-output.out");
        fs::write(&symlink_target, b"target")?;

        let mut cases: Vec<(&str, [&Path; 2])> = vec![
            ("same path", [&same, &same]),
            ("output hardlink", [&hardlink_a, &hardlink_b]),
            ("output-dual hardlink", [&dual_hardlink, &same]),
        ];
        match symlink_file(&symlink_target, &symlink_output) {
            Ok(()) => cases.push(("symlink output", [&symlink_output, &same])),
            #[cfg(windows)]
            Err(error) if error.raw_os_error() == Some(1314) => {}
            Err(error) => return Err(error.into()),
        }
        for (name, outputs) in cases {
            assert!(check_extract_paths(&dual, &outputs, &[]).is_err(), "{name}");
        }
        Ok(())
    }

    #[test]
    fn validate_accepts_correct_dual_file() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 17, 0, -1)?;
        let dual = dir.path().join("dual.psv");
        embed(&base, &scores, &mask, &dual)?;
        validate(&dual, valid_config())?;
        Ok(())
    }

    #[test]
    fn validate_rejects_flipped_entered_bit() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 17, 0, -1)?;
        let dual = dir.path().join("dual.psv");
        embed(&base, &scores, &mask, &dual)?;
        let mut bytes = fs::read(&dual)?;
        bytes[PADDING_OFFSET] ^= 1;
        fs::write(&dual, bytes)?;
        assert!(validate(&dual, valid_config()).is_err());
        Ok(())
    }

    #[test]
    fn validate_rejects_normal_psv_as_move_like() -> Result<()> {
        let dir = tempdir()?;
        let input = dir.path().join("normal.psv");
        let mut pos = Position::new();
        pos.set_hirate();
        let mut legal_moves = MoveList::new();
        generate_legal_all(&pos, &mut legal_moves);
        let move16 = move_to_psv_move16(*legal_moves.iter().next().expect("legal move"));
        let psv = PackedSfenValue {
            sfen: pack_position(&pos),
            score: 0,
            move16,
            game_ply: 1,
            game_result: 0,
            padding: 0,
        }
        .to_bytes();
        let mut bytes = Vec::new();
        for _ in 0..20 {
            bytes.extend_from_slice(&psv);
        }
        fs::write(&input, bytes)?;
        assert!(validate(&input, valid_config()).is_err());
        Ok(())
    }

    #[test]
    fn validate_rejects_dl_score_over_limit() -> Result<()> {
        let dir = tempdir()?;
        let (base, scores, mask) = write_embed_inputs(dir.path(), 3, 0, 101)?;
        let dual = dir.path().join("dual.psv");
        embed(&base, &scores, &mask, &dual)?;
        let mut config = valid_config();
        config.dl_abs_max = 100;
        assert!(validate(&dual, config).is_err());
        Ok(())
    }

    #[test]
    fn validate_rejects_empty_file() -> Result<()> {
        let dir = tempdir()?;
        let input = dir.path().join("empty.psv");
        fs::write(&input, [])?;
        let error = validate(&input, valid_config()).expect_err("empty input must fail");
        assert!(error.to_string().contains("0 件"));
        Ok(())
    }

    #[test]
    fn deterministic_sampling_selects_requested_count_and_first_row() {
        for total in 1..30 {
            for requested in 1..=total {
                let selected: Vec<u64> =
                    (0..total).filter(|row| is_sampled_row(*row, total, requested)).collect();
                assert_eq!(selected.len(), requested as usize);
                assert_eq!(selected[0], 0);
            }
        }
    }
}
