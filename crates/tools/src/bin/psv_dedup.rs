/// PSV ファイルの局面重複削除ツール
///
/// PackedSfen（先頭32バイト）が重複するレコードを除去し、
/// 最初に出現したレコードのみを保持する（first-wins 方式）。
///
/// Usage:
///   cargo run --release --bin psv_dedup -- \
///     --input /path/to/data.psv \
///     --output /path/to/deduped.psv
///
///   # ディレクトリ内の全 .psv を一括処理
///   cargo run --release --bin psv_dedup -- \
///     --input-dir /path/to/dir \
///     --output /path/to/deduped.psv
///
use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::PathBuf,
};

use clap::Parser;
use tools::common::dedup::{
    PSV_SIZE, SFEN_SIZE, check_output_not_in_inputs, collect_input_paths, hash_packed_sfen,
    validate_psv_file_sizes,
};
#[cfg(test)]
use tools::job_cli::Mode;
use tools::job_cli::{
    self, ArgSpec, Artifact, ArtifactRole, Danger, ErrorCode, Invocation, Job, OnExisting, Outcome,
    OutputKind, ProgressUnit, ResumeMode, Role, Section, ToolSpec, Unit, Validation,
};

#[derive(Parser, Debug)]
#[command(name = "psv_dedup")]
struct Args {
    /// 入力 PSV ファイル（カンマ区切りで複数可）。--input-dir と排他
    #[arg(long)]
    input: Option<String>,

    /// 入力ディレクトリ。--pattern と組み合わせて使用。--input と排他
    #[arg(long)]
    input_dir: Option<PathBuf>,

    /// --input-dir 使用時の glob パターン
    #[arg(long, default_value = "*.psv")]
    pattern: String,

    /// 出力ファイルパス
    #[arg(long)]
    output: PathBuf,

    /// 処理する最大レコード数（0 = 全件）
    #[arg(long, default_value = "0")]
    max_positions: usize,
}

const JOB_SPEC: ToolSpec = ToolSpec {
    name: "psv_dedup",
    resume_mode: ResumeMode::None,
    resume_args: &[],
    args: &[
        ArgSpec::new("input")
            .role(Role::InputList)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io)
            .dangers(&[Danger::MemoryGrowsWithInput])
            .conflicts_with(&["input_dir"])
            .required_unless(&["input_dir"]),
        ArgSpec::new("input_dir")
            .role(Role::InputDir)
            .section(Section::Io)
            .dangers(&[Danger::MemoryGrowsWithInput])
            .conflicts_with(&["input"])
            .required_unless(&["input"]),
        ArgSpec::new("pattern").format_hint("*.psv").section(Section::Io),
        ArgSpec::new("output")
            .role(Role::OutputFile)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io)
            .dangers(&[Danger::OverwritesOutput]),
        ArgSpec::new("max_positions").unit(Unit::Records),
    ],
};

/// 停止要求の確認と進みの報告をまとめる件数。
const REPORT_INTERVAL: u64 = 1 << 16;

/// 検証で確定した実行内容。
struct Prepared {
    paths: Vec<PathBuf>,
    /// 入力全体のレコード数。
    total_records: u64,
}

/// 入力の指定の誤りを、検証の結果の分類に対応づける。
fn blame_input_error(args: &Args, error: &io::Error, validation: &mut Validation) {
    let code = match (args.input.is_some(), args.input_dir.is_some()) {
        (true, true) => ErrorCode::Conflict,
        (false, false) => ErrorCode::Missing,
        _ if error.kind() == io::ErrorKind::NotFound => ErrorCode::InputNotFound,
        _ => ErrorCode::InvalidValue,
    };
    let ids: &[&str] = match (args.input.is_some(), args.input_dir.is_some()) {
        (true, false) => &["input"],
        (false, true) => &["input_dir", "pattern"],
        _ => &["input", "input_dir"],
    };
    validation.blame(code, ids);
}

/// 重複判定用の `HashSet<u64>` が `records` 件を持つときの大きさの上限。
fn seen_set_bytes(records: u64) -> u64 {
    let buckets = records.saturating_mul(8).div_ceil(7).checked_next_power_of_two();
    buckets.unwrap_or(u64::MAX).saturating_mul(9)
}

/// 引数と入力を副作用なしで検査する。
fn validate(args: &Args, validation: &mut Validation) -> io::Result<Prepared> {
    validation.protect(&args.output);
    if let Some(dir) = &args.input_dir {
        validation.protect(dir);
    }
    let paths = collect_input_paths(args.input.as_deref(), args.input_dir.as_ref(), &args.pattern)
        .inspect_err(|error| blame_input_error(args, error, validation))?;
    for path in &paths {
        validation.protect(path);
    }
    validation.add_output(&args.output, OutputKind::File, OnExisting::Overwrite);
    if paths.is_empty() {
        validation.strict_error(
            ErrorCode::InputNotFound,
            &["input_dir", "pattern"],
            "入力ファイルが見つかりません",
        );
        return Ok(Prepared {
            paths,
            total_records: 0,
        });
    }
    if validation.is_planning() {
        for path in &paths {
            let bytes = std::fs::metadata(path).ok().map(|metadata| metadata.len());
            validation.add_input(path, bytes, bytes.map(|bytes| bytes / PSV_SIZE as u64));
        }
    }

    let total_records =
        validation.tagged(ErrorCode::InvalidValue, &["input"], validate_psv_file_sizes(&paths))?;

    // 入力と出力の重複チェック（出力ファイルが未作成でも検出可能）
    validation.tagged(
        ErrorCode::OutputConflict,
        &["output"],
        check_output_not_in_inputs(&args.output, &paths),
    )?;

    if validation.is_planning() {
        plan_run(args, total_records, validation);
    }
    Ok(Prepared {
        paths,
        total_records,
    })
}

/// 読む件数の上限を当てはめた件数。
fn records_to_read(args: &Args, total_records: u64) -> u64 {
    if args.max_positions > 0 {
        total_records.min(args.max_positions as u64)
    } else {
        total_records
    }
}

/// 検証のときだけ出す、見積もりと出力先の確認。
fn plan_run(args: &Args, total_records: u64, validation: &mut Validation) {
    let process_records = records_to_read(args, total_records);
    validation.set_estimated_output_bytes(process_records.saturating_mul(PSV_SIZE as u64));
    let memory = seen_set_bytes(process_records);
    validation.set_estimated_memory_bytes(memory);
    validation.warn(
        "memory",
        &["input", "input_dir"],
        format!(
            "重複判定の表は入力の局面数に比例して大きくなります (最大で約 {} MiB)",
            memory.div_ceil(1 << 20)
        ),
    );
    if args.output.is_dir() {
        validation.strict_error(
            ErrorCode::OutputConflict,
            &["output"],
            format!("出力先がディレクトリです: {}", args.output.display()),
        );
    } else if let Some(parent) = args.output.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        validation.strict_error(
            ErrorCode::InvalidValue,
            &["output"],
            format!("出力先のディレクトリがありません: {}", parent.display()),
        );
    }
}

fn main() -> io::Result<()> {
    let Invocation {
        cli: args,
        job,
        mode,
    } = job_cli::parse::<Args>(&JOB_SPEC);

    let mut validation = Validation::for_invocation(&job, mode);
    let prepared = validate(&args, &mut validation);
    let job = job_cli::start_job(&JOB_SPEC, &job, mode, validation, &prepared)?;
    let result = prepared.and_then(|prepared| run(&args, &prepared, &job));
    job.finish_with(&result);
    result.map(|_| ())
}

fn run(args: &Args, prepared: &Prepared, job: &Job) -> io::Result<Outcome> {
    let paths = &prepared.paths;
    if paths.is_empty() {
        eprintln!("入力ファイルが見つかりません");
        return Ok(Outcome::Completed);
    }

    let out_file = File::create(&args.output)?;
    let mut writer = BufWriter::with_capacity(1 << 20, out_file);
    job.set_artifacts(vec![Artifact::new(ArtifactRole::Partial, &args.output, false)]);

    let mut seen: HashSet<u64> = HashSet::new();
    let mut total_records = 0u64;
    let mut written_records = 0u64;
    let mut buf = [0u8; PSV_SIZE];

    let start = std::time::Instant::now();

    let expected_records = records_to_read(args, prepared.total_records);
    job.set_phase("dedup", "重複の除去", 1, Some(1));
    job.set_progress(0, Some(expected_records), ProgressUnit::Records);
    let mut reported_records = 0u64;
    let mut stopped = false;

    'files: for path in paths {
        // 読む分が残っていないとき (上限に達した後など) の停止要求は、完了として終える。
        if total_records < expected_records && job.stop_requested() {
            stopped = true;
            break;
        }
        eprintln!("Reading: {}", path.display());
        if job.is_enabled() {
            job.set_current(Some(path.display().to_string()));
        }
        let file = File::open(path)?;
        let mut reader = BufReader::with_capacity(1 << 20, file);

        loop {
            if args.max_positions > 0 && total_records >= args.max_positions as u64 {
                break;
            }
            if total_records - reported_records >= REPORT_INTERVAL {
                job.advance(total_records - reported_records);
                reported_records = total_records;
                if total_records < expected_records && job.stop_requested() {
                    stopped = true;
                    break 'files;
                }
            }

            match reader.read_exact(&mut buf) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            }

            total_records += 1;

            let sfen: &[u8; SFEN_SIZE] = buf[..SFEN_SIZE].try_into().unwrap();
            let h = hash_packed_sfen(sfen);

            if seen.insert(h) {
                writer.write_all(&buf)?;
                written_records += 1;
            }

            if total_records.is_multiple_of(10_000_000) {
                let elapsed = start.elapsed().as_secs_f64();
                eprintln!(
                    "  {} M read, {} M written, {:.1} sec",
                    total_records / 1_000_000,
                    written_records / 1_000_000,
                    elapsed,
                );
            }
        }
    }

    writer.flush()?;
    job.advance(total_records - reported_records);
    job.set_metric("written_records", written_records as f64);

    let elapsed = start.elapsed().as_secs_f64();
    let removed = total_records - written_records;
    let removed_pct = if total_records > 0 {
        100.0 * removed as f64 / total_records as f64
    } else {
        0.0
    };

    println!("=== Dedup Summary ===");
    println!("Input records:   {total_records}");
    println!(
        "Output records:  {} ({:.2}%)",
        written_records,
        100.0 * written_records as f64 / total_records.max(1) as f64,
    );
    println!("Removed:         {removed} ({removed_pct:.2}%)");
    println!("Output file:     {}", args.output.display());
    println!("Elapsed:         {elapsed:.1} sec");

    if stopped {
        eprintln!("Stopped before reading all records; the output is incomplete");
        return Ok(Outcome::Stopped);
    }
    job.set_artifacts(vec![Artifact::new(ArtifactRole::Output, &args.output, true)]);
    Ok(Outcome::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[test]
    fn job_spec_covers_every_argument() {
        assert_eq!(job_cli::check_spec(Args::command(), &JOB_SPEC), Vec::<String>::new());
    }

    #[test]
    fn describe_json_lists_every_argument() {
        let json = serde_json::to_value(job_cli::describe(Args::command(), &JOB_SPEC)).unwrap();
        assert_eq!(json["tool"], "psv_dedup");
        assert_eq!(json["capabilities"]["resume"]["mode"], "none");
        let args = json["command"]["args"].as_array().unwrap();
        assert_eq!(args.len(), JOB_SPEC.args.len() + 4);
        assert!(args.iter().all(|arg| arg["ui"]["gui"] != "blocked"));
    }

    fn validate_args(argv: &[&str]) -> serde_json::Value {
        let args = Args::try_parse_from(std::iter::once("psv_dedup").chain(argv.iter().copied()))
            .expect("parse");
        let mut validation = Validation::new();
        let prepared = validate(&args, &mut validation);
        let error = prepared.as_ref().err().map(ToString::to_string);
        serde_json::to_value(validation.into_report_with_message(error)).expect("json")
    }

    #[test]
    fn input_and_input_dir_relation_is_checked_by_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("out.psv");
        let output = output.to_str().unwrap();
        let input = dir.path().join("in.psv");
        std::fs::write(&input, vec![0u8; 3 * PSV_SIZE]).expect("write input");
        let input = input.to_str().unwrap();
        let dir_arg = dir.path().to_str().unwrap();

        let neither = validate_args(&["--output", output]);
        assert_eq!(neither["errors"][0]["code"], "missing");
        assert_eq!(neither["errors"][0]["args"], serde_json::json!(["input", "input_dir"]));

        let both = validate_args(&["--input", input, "--input-dir", dir_arg, "--output", output]);
        assert_eq!(both["errors"][0]["code"], "conflict");

        let ok = validate_args(&["--input", input, "--output", output]);
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["plan"]["inputs"][0]["records"], 3);
        assert_eq!(ok["plan"]["outputs"][0]["exists"], false);
        assert_eq!(ok["plan"]["estimated_output_bytes"], 3 * PSV_SIZE as u64);
        assert_eq!(ok["warnings"][0]["code"], "memory");
        assert!(!dir.path().join("out.psv").exists());
    }

    #[test]
    fn empty_input_dir_is_an_error_only_when_validating() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("out.psv");
        let report = validate_args(&[
            "--input-dir",
            dir.path().to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ]);
        assert_eq!(report["ok"], false);
        assert_eq!(report["errors"][0]["code"], "input_not_found");

        let args = Args::try_parse_from([
            "psv_dedup",
            "--input-dir",
            dir.path().to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ])
        .expect("parse");
        let prepared = validate(&args, &mut Validation::new()).expect("validate");
        assert_eq!(run(&args, &prepared, &Job::disabled()).expect("run"), Outcome::Completed);
        assert!(!output.exists());
    }

    #[test]
    fn validation_rejects_bad_size_and_output_in_inputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.psv");
        std::fs::write(&input, vec![0u8; PSV_SIZE + 1]).expect("write input");
        let output = dir.path().join("out.psv");
        let report = validate_args(&[
            "--input",
            input.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ]);
        assert_eq!(report["errors"][0]["code"], "invalid_value");

        std::fs::write(&input, vec![0u8; PSV_SIZE]).expect("write input");
        let report = validate_args(&[
            "--input",
            input.to_str().unwrap(),
            "--output",
            input.to_str().unwrap(),
        ]);
        assert_eq!(report["errors"][0]["code"], "output_conflict");
        assert_eq!(std::fs::read(&input).expect("read").len(), PSV_SIZE);
    }

    #[test]
    fn run_keeps_first_occurrence_and_reports_completion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.psv");
        let mut bytes = Vec::new();
        for key in [1u8, 2, 1, 3, 2] {
            let mut record = [0u8; PSV_SIZE];
            record[0] = key;
            record[SFEN_SIZE] = bytes.len() as u8;
            bytes.extend_from_slice(&record);
        }
        std::fs::write(&input, &bytes).expect("write input");
        let output = dir.path().join("out.psv");
        let args = Args::try_parse_from([
            "psv_dedup",
            "--input",
            input.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ])
        .expect("parse");
        let prepared = validate(&args, &mut Validation::new()).expect("validate");
        assert_eq!(run(&args, &prepared, &Job::disabled()).expect("run"), Outcome::Completed);
        let written = std::fs::read(&output).expect("read output");
        assert_eq!(written.len(), 3 * PSV_SIZE);
        assert_eq!(&written[..PSV_SIZE], &bytes[..PSV_SIZE]);
    }

    fn stop_requested_job(dir: &std::path::Path) -> job_cli::JobGuard {
        let stop = dir.join("stop");
        std::fs::write(&stop, b"").expect("write stop");
        let job_args = job_cli::JobArgs {
            job_stop_file: Some(stop),
            ..job_cli::JobArgs::default()
        };
        job_cli::start_job(
            &JOB_SPEC,
            &job_args,
            Mode::Run,
            Validation::new(),
            &Ok::<(), std::io::Error>(()),
        )
        .expect("start job")
    }

    fn run_args(argv: &[&str], job: &Job) -> Outcome {
        let args = Args::try_parse_from(std::iter::once("psv_dedup").chain(argv.iter().copied()))
            .expect("parse");
        let prepared = validate(&args, &mut Validation::new()).expect("validate");
        run(&args, &prepared, job).expect("run")
    }

    #[test]
    fn stop_request_with_nothing_left_to_read_is_completed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let job = stop_requested_job(dir.path());
        let empty = dir.path().join("empty.psv");
        std::fs::write(&empty, []).expect("write input");
        let output = dir.path().join("out.psv");
        let output = output.to_str().unwrap();
        assert_eq!(
            run_args(&["--input", empty.to_str().unwrap(), "--output", output], &job),
            Outcome::Completed
        );

        let input = dir.path().join("in.psv");
        std::fs::write(&input, vec![0u8; 2 * PSV_SIZE]).expect("write input");
        assert_eq!(
            run_args(&["--input", input.to_str().unwrap(), "--output", output], &job),
            Outcome::Stopped
        );
        job.finish(Outcome::Stopped, None);
    }
}
