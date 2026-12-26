//! split_psv - PSV ファイルを複数ファイルへ分割
//!
//! PackedSfenValue 形式（40 バイト/レコード）の PSV ファイルを、
//! 1 ファイルあたりの局面数または容量を指定して分割する。
//! 入力全体をメモリへ載せず、ストリーミングで少しずつ書き出す。
//!
//! # 使用例
//!
//! ```bash
//! # 1 ファイル 1 億局面で分割
//! cargo run -p tools --release --bin split_psv -- \
//!   --input data.psv \
//!   --output-prefix out/train \
//!   --records-per-file 100000000
//!
//! # 1 ファイル 4GB 目安で分割
//! cargo run -p tools --release --bin split_psv -- \
//!   --input data.psv \
//!   --output-prefix out/train \
//!   --bytes-per-file 4GB
//!
//! # 40 万局面ずつ読み書きしてメモリ使用量を抑える
//! cargo run -p tools --release --bin split_psv -- \
//!   --input data.psv \
//!   --output-prefix out/train \
//!   --records-per-file 100000000 \
//!   --write-chunk-records 400000
//! ```

use anyhow::{Context, Result, bail};
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use log::{info, warn};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use tools::common::dedup::canonicalize_maybe_new;
use tools::job_cli::{
    self, ArgSpec, Artifact, ArtifactRole, Danger, ErrorCode, Invocation, Job, JobArgs, Mode,
    OnExisting, Outcome, ProgressUnit, ResumeMode, Role, Section, ToolSpec, Unit, Validation,
};
use tools::packed_sfen::PackedSfenValue;

const RECORD_SIZE: usize = PackedSfenValue::SIZE;
const IO_BUF_SIZE: usize = 8 * 1024 * 1024;
const DEFAULT_WRITE_CHUNK_RECORDS: usize = 1_000_000;
const MAX_WRITE_CHUNK_BYTES: usize = 512 * 1024 * 1024;
const MAX_WRITE_CHUNK_RECORDS: usize = MAX_WRITE_CHUNK_BYTES / RECORD_SIZE;

#[derive(Parser, Debug)]
#[command(
    name = "split_psv",
    version,
    about = "PSV ファイルを複数ファイルへ分割",
    long_about = "PackedSfenValue 形式（40 バイト/レコード）の PSV ファイルを、\
1 ファイルあたりの局面数または容量で分割して出力します。\
入出力はストリーミングで行うため、大きなファイルでも少しずつ書き出せます。"
)]
struct Cli {
    /// 入力 PSV ファイル
    #[arg(short, long)]
    input: PathBuf,

    /// 出力プレフィックス（例: out/train -> out/train_000.bin）
    #[arg(long)]
    output_prefix: PathBuf,

    /// 1 ファイルあたりの局面数
    #[arg(long, conflicts_with = "bytes_per_file")]
    records_per_file: Option<u64>,

    /// 1 ファイルあたりの容量（例: 4GB, 3500MiB, 4000000000）
    #[arg(long, conflicts_with = "records_per_file")]
    bytes_per_file: Option<String>,

    /// 1 回の読み書きで扱う局面数
    #[arg(long, default_value_t = DEFAULT_WRITE_CHUNK_RECORDS)]
    write_chunk_records: usize,

    /// 出力ファイルの開始インデックス
    #[arg(long, default_value_t = 0)]
    start_index: u64,

    /// 出力ファイル番号の最小桁数
    #[arg(long, default_value_t = 3)]
    digits: usize,

    /// 出力ファイル拡張子
    #[arg(long, default_value = ".bin")]
    suffix: String,
}

#[derive(Debug, Clone)]
struct SplitConfig {
    records_per_file: u64,
    write_chunk_records: usize,
    start_index: u64,
    digits: usize,
    suffix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SplitStats {
    total_records: u64,
    part_count: u64,
}

const JOB_SPEC: ToolSpec = ToolSpec {
    name: "split_psv",
    resume_mode: ResumeMode::None,
    resume_args: &[],
    args: &[
        ArgSpec::new("input")
            .role(Role::InputFile)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io),
        ArgSpec::new("output_prefix")
            .role(Role::OutputPrefix)
            .section(Section::Io)
            .dangers(&[Danger::OverwritesOutput]),
        ArgSpec::new("records_per_file")
            .unit(Unit::Records)
            .section(Section::Basic)
            .range(Some(1.0), None)
            .required_unless(&["bytes_per_file"]),
        ArgSpec::new("bytes_per_file")
            .unit(Unit::Bytes)
            .format_hint("4GB")
            .section(Section::Basic)
            .required_unless(&["records_per_file"]),
        ArgSpec::new("write_chunk_records")
            .unit(Unit::Records)
            .range(Some(1.0), Some(MAX_WRITE_CHUNK_RECORDS as f64)),
        ArgSpec::new("start_index"),
        ArgSpec::new("digits"),
        ArgSpec::new("suffix").format_hint(".bin"),
    ],
};

/// 検証で確定した実行内容。
struct Prepared {
    config: SplitConfig,
    plan: SplitPlan,
}

/// 引数と入力を検査する。ファイルもディレクトリも作らない。
fn validate(
    cli: &Cli,
    job_args: &JobArgs,
    mode: Mode,
    validation: &mut Validation,
) -> Result<Prepared> {
    validation.protect(&cli.input);
    refuse_job_paths_on_parts(cli, job_args, validation);
    validation.tagged(ErrorCode::InputNotFound, &["input"], ensure_input_is_file(&cli.input))?;

    let records_per_file = resolve_records_per_file(cli).inspect_err(|_| {
        match (&cli.records_per_file, &cli.bytes_per_file) {
            (None, None) => {
                validation.blame(ErrorCode::Missing, &["records_per_file", "bytes_per_file"])
            }
            (Some(_), None) => validation.blame(ErrorCode::InvalidValue, &["records_per_file"]),
            (None, Some(_)) => validation.blame(ErrorCode::InvalidValue, &["bytes_per_file"]),
            (Some(_), Some(_)) => {
                validation.blame(ErrorCode::Conflict, &["records_per_file", "bytes_per_file"])
            }
        }
    })?;
    let config = SplitConfig {
        records_per_file,
        write_chunk_records: cli.write_chunk_records,
        start_index: cli.start_index,
        digits: cli.digits.max(1),
        suffix: cli.suffix.clone(),
    };

    let plan = plan_split(&cli.input, &cli.output_prefix, &config, mode, validation)?;
    Ok(Prepared { config, plan })
}

/// 状態ファイル・停止要求ファイルが出力ファイルの名前に当たるなら、書き始める前に断る。
///
/// 引数の検査より前に見るので、出力ファイルの数は使わず、開始番号以降の全部の番号と比べる。
fn refuse_job_paths_on_parts(cli: &Cli, job_args: &JobArgs, validation: &mut Validation) {
    let naming = SplitConfig {
        records_per_file: 1,
        write_chunk_records: 1,
        start_index: cli.start_index,
        digits: cli.digits.max(1),
        suffix: cli.suffix.clone(),
    };
    for (flag, path) in [
        ("--job-status-file", &job_args.job_status_file),
        ("--job-stop-file", &job_args.job_stop_file),
    ] {
        if let Some(path) = path
            && canonicalize_maybe_new(path)
                .is_ok_and(|path| is_written_part(&path, &cli.output_prefix, &naming, u64::MAX))
        {
            validation.refuse_job_paths(format!(
                "{flag} が分割の出力ファイルの名前と衝突します: {}",
                path.display()
            ));
        }
    }
}

fn main() -> Result<()> {
    env_logger::init();
    let Invocation { cli, job, mode } = job_cli::parse::<Cli>(&JOB_SPEC);

    let mut validation = Validation::for_invocation(&job, mode);
    let prepared = validate(&cli, &job, mode, &mut validation);
    let job = job_cli::start_job(&JOB_SPEC, &job, mode, validation, &prepared)?;
    let result = prepared.and_then(|prepared| run(&cli, prepared, &job));
    job.finish_with(&result);
    result.map(|_| ())
}

fn run(cli: &Cli, prepared: Prepared, job: &Job) -> Result<Outcome> {
    let Prepared { config, plan } = prepared;
    let config = &config;
    let (stats, outcome) = execute_split(&cli.input, &cli.output_prefix, config, plan, job)?;
    if outcome == Outcome::Stopped {
        warn!(
            "停止要求により中断しました。書き始めた出力ファイルは {} 個で、最後のものは途中までの場合があります",
            stats.part_count
        );
        return Ok(outcome);
    }

    info!("総局面数: {}", stats.total_records);
    info!("出力ファイル数: {}", stats.part_count);
    if stats.part_count > 0
        && let Some(offset) = stats.part_count.checked_sub(1)
    {
        if let Some(last_index) = cli.start_index.checked_add(offset) {
            info!(
                "出力範囲: {}_{}..{}{}",
                cli.output_prefix.display(),
                zero_pad(cli.start_index, config.digits),
                zero_pad(last_index, config.digits),
                config.suffix,
            );
        } else {
            warn!(
                "出力範囲の表示を省略しました: start_index ({}) と part_count ({}) から最終インデックスを安全に計算できません",
                cli.start_index, stats.part_count,
            );
        }
    }

    Ok(outcome)
}

/// [`plan_split`] の結果。
struct SplitPlan {
    /// 入力の大きさ。実行のときに取れなかった場合は、出力先の親ディレクトリを作った後に
    /// このエラーを返す。
    file_size: Result<u64>,
}

fn log_input(input_path: &Path, file_size: u64, config: &SplitConfig) {
    let trailing_bytes = file_size % RECORD_SIZE as u64;
    if trailing_bytes != 0 {
        warn!(
            "入力ファイル末尾の {} バイトは完全なレコードではないため無視します",
            trailing_bytes
        );
    }

    info!(
        "入力: {} ({} bytes, {} records)",
        input_path.display(),
        file_size,
        file_size / RECORD_SIZE as u64
    );
    info!("分割単位: {} records/file", config.records_per_file);
    info!("書き出しチャンク: {} records", config.write_chunk_records);
}

const EMPTY_INPUT_MESSAGE: &str = "完全なレコードが 0 件のため、出力ファイルは作成しません";

/// 最初に見つかる既存の祖先がディレクトリでなければ、そのパスを返す。
fn blocking_ancestor(dir: &Path) -> Option<&Path> {
    dir.ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .find(|ancestor| ancestor.symlink_metadata().is_ok())
        .filter(|ancestor| !ancestor.is_dir())
}

/// 分割の設定と入力を検査する。ファイルもディレクトリも作らない。
///
/// 実行のときは、出力先の親ディレクトリを作る前に出るエラーだけを返す。入力の大きさの表示と
/// 0 件の扱いは、親ディレクトリを作った後の [`execute_split`] が行う。
fn plan_split(
    input_path: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    mode: Mode,
    validation: &mut Validation,
) -> Result<SplitPlan> {
    validation.tagged(ErrorCode::InputNotFound, &["input"], ensure_input_is_file(input_path))?;
    if config.records_per_file == 0 {
        validation.blame(ErrorCode::InvalidValue, &["records_per_file", "bytes_per_file"]);
        bail!(
            "--records-per-file / --bytes-per-file から算出される局面数は 1 以上である必要があります"
        );
    }
    if config.write_chunk_records == 0 {
        validation.blame(ErrorCode::InvalidValue, &["write_chunk_records"]);
        bail!("--write-chunk-records は 1 以上を指定してください");
    }
    validation.tagged(
        ErrorCode::InvalidValue,
        &["write_chunk_records"],
        validate_write_chunk_records(config.write_chunk_records),
    )?;

    let first_part =
        build_part_path(output_prefix, config.start_index, config.digits, &config.suffix);
    if mode == Mode::ValidateOnly {
        for dir in [output_prefix.parent(), first_part.parent()].into_iter().flatten() {
            if let Some(blocker) = blocking_ancestor(dir) {
                validation.strict_error(
                    ErrorCode::InvalidValue,
                    &["output_prefix"],
                    format!(
                        "出力先の親ディレクトリを作れません (ディレクトリでないパスがあります): {}",
                        blocker.display()
                    ),
                );
                break;
            }
        }
    }

    let file_size = match std::fs::metadata(input_path)
        .with_context(|| format!("入力ファイル情報の取得に失敗しました: {}", input_path.display()))
    {
        Ok(metadata) => metadata.len(),
        Err(error) if mode == Mode::ValidateOnly => {
            validation.blame(ErrorCode::InputNotFound, &["input"]);
            return Err(error);
        }
        Err(error) => {
            return Ok(SplitPlan {
                file_size: Err(error),
            });
        }
    };
    let total_records = file_size / RECORD_SIZE as u64;
    validation.add_input(input_path, Some(file_size), Some(total_records));
    if mode == Mode::ValidateOnly {
        log_input(input_path, file_size, config);
        let trailing_bytes = file_size % RECORD_SIZE as u64;
        if trailing_bytes != 0 {
            validation.warn(
                "trailing_bytes",
                &["input"],
                format!(
                    "入力ファイル末尾の {trailing_bytes} バイトは完全なレコードではないため無視します"
                ),
            );
        }
    }

    if total_records == 0 {
        if mode == Mode::ValidateOnly {
            warn!("{EMPTY_INPUT_MESSAGE}");
            validation.warn("empty_input", &["input"], EMPTY_INPUT_MESSAGE);
        }
        return Ok(SplitPlan {
            file_size: Ok(file_size),
        });
    }

    let family =
        check_output_paths_do_not_hit_input(input_path, output_prefix, config, total_records)
            .inspect_err(|_| {
                // 実行では入力の表示がこのエラーより前に出る。
                if mode == Mode::Run {
                    log_input(input_path, file_size, config);
                }
                validation.blame(
                    ErrorCode::OutputConflict,
                    &["output_prefix", "start_index", "digits", "suffix"],
                );
            })?;
    let exists = mode == Mode::ValidateOnly
        && any_part_exists(&first_part, output_prefix, config, family.last_index);
    validation.add_prefix_output(output_prefix, exists, OnExisting::Overwrite);
    validation.set_estimated_output_bytes(total_records * RECORD_SIZE as u64);
    let chunk_records = (config.write_chunk_records as u64).min(config.records_per_file);
    validation.set_estimated_memory_bytes(
        chunk_records
            .saturating_mul(RECORD_SIZE as u64)
            .saturating_add(2 * IO_BUF_SIZE as u64),
    );

    Ok(SplitPlan {
        file_size: Ok(file_size),
    })
}

/// `text` の中の数字の並びから取れる、`start_index..=last_index` の出力ファイル番号の候補。
fn part_index_candidates(text: &str, config: &SplitConfig, last_index: u64) -> Vec<u64> {
    let bytes = text.as_bytes();
    let mut candidates = Vec::new();
    for start in 0..bytes.len() {
        for end in start + 1..=bytes.len() {
            if !bytes[end - 1].is_ascii_digit() {
                break;
            }
            let Ok(index) = text[start..end].parse::<u64>() else {
                break;
            };
            if (config.start_index..=last_index).contains(&index) && !candidates.contains(&index) {
                candidates.push(index);
            }
        }
    }
    candidates
}

/// 正規化済みの `path` が、書き出す出力ファイルのどれかと同じ場所か。
///
/// 出力ファイルの名前は必ず番号の数字を含むので、`path` の数字の並びから番号の候補を取り、
/// 実際に組み立てたパスと比べる。
fn is_written_part(
    path: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    last_index: u64,
) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    part_index_candidates(text, config, last_index).into_iter().any(|index| {
        let part = build_part_path(output_prefix, index, config.digits, &config.suffix);
        canonicalize_maybe_new(&part).is_ok_and(|part| part == path)
    })
}

/// 書き出す出力ファイルと同じ名前のファイルが、出力先にもう 1 つでもあるか。
fn any_part_exists(
    first_part: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    last_index: u64,
) -> bool {
    let dir = match first_part.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            return false;
        };
        part_index_candidates(text, config, last_index).into_iter().any(|index| {
            let part = build_part_path(output_prefix, index, config.digits, &config.suffix);
            part.parent() == first_part.parent() && part.file_name() == Some(name.as_os_str())
        })
    })
}

/// [`plan_split`] の結果に従って、出力先の親ディレクトリを作り、出力ファイルへ順に書く。
fn execute_split(
    input_path: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    plan: SplitPlan,
    job: &Job,
) -> Result<(SplitStats, Outcome)> {
    ensure_parent_dir(output_prefix)?;

    let file_size = plan.file_size?;
    log_input(input_path, file_size, config);
    let total_records = file_size / RECORD_SIZE as u64;
    if total_records == 0 {
        warn!("{EMPTY_INPUT_MESSAGE}");
        return Ok((
            SplitStats {
                total_records: 0,
                part_count: 0,
            },
            Outcome::Completed,
        ));
    }
    write_parts(input_path, output_prefix, config, total_records, job)
}

/// 入力の先頭から `total_records` 件を、出力ファイルへ順に書く。
///
/// 停止要求を受けたら、書いた所までで終える (最後の出力ファイルは途中まで)。
fn write_parts(
    input_path: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    total_records: u64,
    job: &Job,
) -> Result<(SplitStats, Outcome)> {
    let file = File::open(input_path)
        .with_context(|| format!("入力ファイルを開けませんでした: {}", input_path.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_SIZE, file);

    let chunk_records_u64 = (config.write_chunk_records as u64).min(config.records_per_file);
    let chunk_records =
        usize::try_from(chunk_records_u64).context("チャンク局面数を usize に変換できません")?;
    let buffer_len = chunk_records
        .checked_mul(RECORD_SIZE)
        .context("書き出しチャンクが大きすぎます")?;
    let mut buffer = vec![0u8; buffer_len];

    let progress = ProgressBar::new(total_records);
    progress.set_style(progress_style("Splitting"));
    job.set_phase("split", "分割", 1, Some(1));
    job.track_bar(&progress, ProgressUnit::Records);
    job.set_artifacts(vec![Artifact::new(ArtifactRole::Partial, output_prefix, false)]);

    let mut remaining = total_records;
    let mut part_index = config.start_index;
    let mut part_count = 0u64;
    let mut outcome = Outcome::Completed;

    while remaining > 0 {
        if job.stop_requested() {
            outcome = Outcome::Stopped;
            break;
        }
        let output_path = build_part_path(output_prefix, part_index, config.digits, &config.suffix);
        ensure_parent_dir(&output_path)?;

        let out_file = tools::output_path::create_safe_output_file(&output_path, &[input_path])
            .with_context(|| {
                format!("出力ファイルを作成できませんでした: {}", output_path.display())
            })?;
        let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, out_file);
        if job.is_enabled() {
            job.set_current(Some(output_path.display().to_string()));
        }

        let mut written_in_part = 0u64;
        while written_in_part < config.records_per_file && remaining > 0 {
            if job.stop_requested() {
                outcome = Outcome::Stopped;
                break;
            }
            let to_read_records = remaining
                .min(config.records_per_file - written_in_part)
                .min(chunk_records as u64) as usize;
            let byte_len = to_read_records
                .checked_mul(RECORD_SIZE)
                .context("読み込みサイズが大きすぎます")?;
            reader.read_exact(&mut buffer[..byte_len]).with_context(|| {
                format!("入力ファイル読み込み中に失敗しました: {}", input_path.display())
            })?;
            writer.write_all(&buffer[..byte_len]).with_context(|| {
                format!("出力ファイル書き込み中に失敗しました: {}", output_path.display())
            })?;
            written_in_part += to_read_records as u64;
            remaining -= to_read_records as u64;
            progress.inc(to_read_records as u64);
        }

        writer.flush().with_context(|| {
            format!("出力ファイル flush に失敗しました: {}", output_path.display())
        })?;
        info!("part {}: {} ({} records)", part_index, output_path.display(), written_in_part);

        part_count =
            part_count.checked_add(1).context("出力ファイル数が u64 の上限を超えました")?;
        if outcome == Outcome::Stopped {
            break;
        }
        if remaining > 0 {
            part_index =
                part_index.checked_add(1).context("出力ファイル番号が u64 の上限を超えました")?;
        }
    }

    if outcome == Outcome::Completed {
        progress.finish_and_clear();
        job.set_artifacts(vec![Artifact::new(ArtifactRole::Output, output_prefix, true)]);
    } else {
        // finish は位置を末尾まで進めるので、止めた所の進みを残すには abandon を使う。
        progress.abandon();
    }

    Ok((
        SplitStats {
            total_records,
            part_count,
        },
        outcome,
    ))
}

fn ensure_input_is_file(input_path: &Path) -> Result<()> {
    if !input_path.exists() {
        bail!("入力ファイルが存在しません: {}", input_path.display());
    }
    if !input_path.is_file() {
        bail!("入力パスはファイルである必要があります: {}", input_path.display());
    }
    Ok(())
}

fn resolve_records_per_file(cli: &Cli) -> Result<u64> {
    match (&cli.records_per_file, &cli.bytes_per_file) {
        (Some(records), None) => {
            if *records == 0 {
                bail!("--records-per-file は 1 以上を指定してください");
            }
            Ok(*records)
        }
        (None, Some(bytes_str)) => {
            let bytes = parse_byte_size(bytes_str)?;
            if bytes < RECORD_SIZE as u64 {
                bail!("--bytes-per-file は少なくとも {} bytes 以上を指定してください", RECORD_SIZE);
            }
            let records = bytes / RECORD_SIZE as u64;
            let aligned_bytes = records * RECORD_SIZE as u64;
            if aligned_bytes != bytes {
                warn!(
                    "--bytes-per-file={} はレコード境界に合わないため、{} bytes ({} records) に切り下げます",
                    bytes_str, aligned_bytes, records
                );
            }
            Ok(records)
        }
        (Some(_), Some(_)) => {
            bail!("--records-per-file と --bytes-per-file は同時に指定できません")
        }
        (None, None) => {
            bail!("--records-per-file または --bytes-per-file のいずれかを指定してください")
        }
    }
}

fn parse_byte_size(input: &str) -> Result<u64> {
    let normalized = input.trim().replace('_', "").to_ascii_lowercase();
    if normalized.is_empty() {
        bail!("容量指定が空です");
    }

    let split_at = normalized.find(|c: char| !c.is_ascii_digit()).unwrap_or(normalized.len());
    let (value_str, suffix) = normalized.split_at(split_at);
    if value_str.is_empty() {
        bail!("容量の数値部分を解釈できません: {input}");
    }
    let value: u64 = value_str
        .parse()
        .with_context(|| format!("容量の数値部分を解釈できません: {input}"))?;

    let multiplier = match suffix {
        "" | "b" => 1u64,
        "k" | "kb" => 1_000u64,
        "m" | "mb" => 1_000_000u64,
        "g" | "gb" => 1_000_000_000u64,
        "t" | "tb" => 1_000_000_000_000u64,
        "ki" | "kib" => 1024u64,
        "mi" | "mib" => 1024u64.pow(2),
        "gi" | "gib" => 1024u64.pow(3),
        "ti" | "tib" => 1024u64.pow(4),
        _ => bail!("未対応の容量単位です: {input}"),
    };

    value
        .checked_mul(multiplier)
        .with_context(|| format!("容量が大きすぎます: {input}"))
}

fn build_part_path(prefix: &Path, index: u64, digits: usize, suffix: &str) -> PathBuf {
    let mut path = OsString::from(prefix.as_os_str());
    path.push(format!("_{}{suffix}", zero_pad(index, digits)));
    PathBuf::from(path)
}

fn validate_write_chunk_records(write_chunk_records: usize) -> Result<()> {
    if write_chunk_records > MAX_WRITE_CHUNK_RECORDS {
        bail!(
            "--write-chunk-records={} は大きすぎます。最大値は {} records ({} bytes) です",
            write_chunk_records,
            MAX_WRITE_CHUNK_RECORDS,
            MAX_WRITE_CHUNK_BYTES,
        );
    }
    Ok(())
}

fn check_output_paths_do_not_hit_input(
    input_path: &Path,
    output_prefix: &Path,
    config: &SplitConfig,
    total_records: u64,
) -> Result<SplitOutputFamily> {
    let input_canonical = input_path
        .canonicalize()
        .with_context(|| format!("入力パスを正規化できませんでした: {}", input_path.display()))?;
    let output_family = SplitOutputFamily::new(output_prefix, config, total_records)
        .context("出力パス系列を解決できませんでした")?;

    if output_family.contains(&input_canonical) {
        bail!(
            "出力ファイルが入力ファイルと衝突します: {}\n\
             --output-prefix / --start-index / --digits / --suffix を見直してください",
            input_path.display(),
        );
    }

    Ok(output_family)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SplitOutputFamily {
    canonical_parent: PathBuf,
    filename_prefix: String,
    suffix: String,
    digits: usize,
    start_index: u64,
    last_index: u64,
}

impl SplitOutputFamily {
    fn new(output_prefix: &Path, config: &SplitConfig, total_records: u64) -> Result<Self> {
        let part_count = total_records.div_ceil(config.records_per_file);
        let last_index = config
            .start_index
            .checked_add(part_count.saturating_sub(1))
            .context("出力ファイル番号が u64 の上限を超えました")?;
        let canonical_parent = canonicalize_output_parent(output_prefix)?;
        let filename_prefix = output_prefix
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();

        Ok(Self {
            canonical_parent,
            filename_prefix,
            suffix: config.suffix.clone(),
            digits: config.digits,
            start_index: config.start_index,
            last_index,
        })
    }

    fn contains(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        if parent != self.canonical_parent {
            return false;
        }

        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };

        let prefix = format!("{}_", self.filename_prefix);
        let Some(digits_str) = file_name
            .strip_prefix(prefix.as_str())
            .and_then(|rest| rest.strip_suffix(self.suffix.as_str()))
        else {
            return false;
        };
        if digits_str.is_empty() || !digits_str.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }

        let Ok(index) = digits_str.parse::<u64>() else {
            return false;
        };
        if index < self.start_index || index > self.last_index {
            return false;
        }

        zero_pad(index, self.digits) == digits_str
    }
}

fn canonicalize_output_parent(output_prefix: &Path) -> Result<PathBuf> {
    let parent = output_prefix.parent().unwrap_or(Path::new("."));
    let marker = parent.join("__rshogi_split_output_parent_check__");
    let canonical_marker = canonicalize_maybe_new(&marker).with_context(|| {
        format!("出力先親ディレクトリを正規化できませんでした: {}", parent.display())
    })?;
    canonical_marker
        .parent()
        .map(Path::to_path_buf)
        .context("出力先親ディレクトリを特定できませんでした")
}

fn zero_pad(value: u64, digits: usize) -> String {
    format!("{value:0digits$}")
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("親ディレクトリを作成できませんでした: {}", parent.display())
        })?;
    }
    Ok(())
}

fn progress_style(label: &str) -> ProgressStyle {
    ProgressStyle::default_bar()
        .template(&format!(
            "[{{elapsed_precise}}] {{bar:40.cyan/blue}} {{pos}}/{{len}} ({{per_sec}}) {label}"
        ))
        .expect("valid template")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    fn split_file(
        input_path: &Path,
        output_prefix: &Path,
        config: &SplitConfig,
    ) -> Result<SplitStats> {
        let plan =
            plan_split(input_path, output_prefix, config, Mode::Run, &mut Validation::new())?;
        execute_split(input_path, output_prefix, config, plan, &Job::disabled())
            .map(|(stats, _)| stats)
    }
    use std::fs;
    use tempfile::tempdir;

    fn make_records(count: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(count * RECORD_SIZE);
        for i in 0..count {
            let mut record = [0u8; RECORD_SIZE];
            record[0..8].copy_from_slice(&(i as u64).to_le_bytes());
            record[32..34].copy_from_slice(&(i as i16).to_le_bytes());
            record[36..38].copy_from_slice(&(i as u16).to_le_bytes());
            bytes.extend_from_slice(&record);
        }
        bytes
    }

    #[test]
    fn split_file_streams_into_multiple_outputs() {
        let dir = tempdir().unwrap();
        let input_path = dir.path().join("input.psv");
        let output_prefix = dir.path().join("split/train");
        let original = make_records(23);
        fs::write(&input_path, &original).unwrap();

        let stats = split_file(
            &input_path,
            &output_prefix,
            &SplitConfig {
                records_per_file: 10,
                write_chunk_records: 3,
                start_index: 7,
                digits: 3,
                suffix: ".bin".to_string(),
            },
        )
        .unwrap();

        assert_eq!(
            stats,
            SplitStats {
                total_records: 23,
                part_count: 3
            }
        );

        let part0 = fs::read(dir.path().join("split/train_007.bin")).unwrap();
        let part1 = fs::read(dir.path().join("split/train_008.bin")).unwrap();
        let part2 = fs::read(dir.path().join("split/train_009.bin")).unwrap();
        assert_eq!(part0.len(), 10 * RECORD_SIZE);
        assert_eq!(part1.len(), 10 * RECORD_SIZE);
        assert_eq!(part2.len(), 3 * RECORD_SIZE);

        let mut merged = Vec::new();
        merged.extend_from_slice(&part0);
        merged.extend_from_slice(&part1);
        merged.extend_from_slice(&part2);
        assert_eq!(merged, original);
    }

    #[test]
    fn split_rejects_output_path_that_hits_input() {
        let dir = tempdir().unwrap();
        let input_path = dir.path().join("train_000.bin");
        fs::write(&input_path, make_records(5)).unwrap();

        let err = split_file(
            &input_path,
            &dir.path().join("train"),
            &SplitConfig {
                records_per_file: 2,
                write_chunk_records: 1,
                start_index: 0,
                digits: 3,
                suffix: ".bin".to_string(),
            },
        )
        .unwrap_err();

        assert!(err.to_string().contains("出力ファイルが入力ファイルと衝突します"));
    }

    #[test]
    fn job_spec_covers_every_argument() {
        assert_eq!(job_cli::check_spec(Cli::command(), &JOB_SPEC), Vec::<String>::new());
    }
}
