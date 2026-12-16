//! validate_psv - PSV バイナリファイルの不正局面を検出・除去
//!
//! PackedSfenValue 形式（40バイト/レコード）の PSV ファイルを読み込み、
//! 不正局面を検出して統計を出力する。`--output` 指定時は正常レコードのみ書き出す。
//!
//! # 使用方法
//!
//! ```bash
//! # 不正局面の検出のみ（除去なし）
//! cargo run --release -p tools --bin validate_psv -- \
//!   --data /path/to/data.psv
//!
//! # ディレクトリ指定
//! cargo run --release -p tools --bin validate_psv -- \
//!   --input-dir /path/to/dir --pattern "*.bin"
//!
//! # 不正レコードを除去して出力
//! cargo run --release -p tools --bin validate_psv -- \
//!   --data /path/to/data.psv --output /path/to/clean.psv
//!
//! # 並列処理（8スレッド）
//! cargo run --release -p tools --bin validate_psv -- \
//!   --data /path/to/data.psv --threads 8
//! ```
//!
//! # チェック項目
//!
//! 1. ファイルサイズが 40 バイトの倍数でない（末尾端数）
//! 2. PackedSfen の unpack 失敗（ハフマン符号破損等）
//! 3. SFEN パースエラー（Position::set_sfen 失敗）
//! 4. 玉の不在（先手・後手いずれかの玉がない）
//! 5. 駒数超過（盤上＋手駒の合計が駒種ごとの上限を超過）
//! 6. 行き所のない駒（歩・香が敵陣1段目、桂が敵陣1-2段目に未成で存在）
//! 7. 二歩（同一筋に同色の未成歩が2枚以上）
//! 8. 手番でない側の玉に王手がかかっている
//! 9. game_result が {-1, 0, 1} 以外

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;

use rshogi_core::position::Position;
use tools::common::dedup::{PSV_SIZE, check_output_not_in_inputs, collect_input_paths};
use tools::job_cli::{
    self, ArgSpec, Artifact, ArtifactRole, Danger, ErrorCode, Invocation, Job, Mode, OnExisting,
    Outcome, OutputKind, ProgressUnit, ResumeMode, Role, Section, ToolSpec, Unit, Validation,
};
use tools::packed_sfen::{PackedSfenValue, unpack_sfen};
use tools::position_rules::validate_position;

/// チャンクサイズ（レコード数）
const CHUNK_SIZE: usize = 64 * 1024;

#[derive(Parser)]
#[command(
    name = "validate_psv",
    about = "PSV バイナリファイルの不正局面を検出・除去"
)]
struct Cli {
    /// PSV ファイル（カンマ区切りで複数指定可）
    #[arg(long, conflicts_with = "input_dir")]
    data: Option<String>,

    /// 入力ディレクトリ。--pattern と組み合わせて使用。--data と排他
    #[arg(long, conflicts_with = "data")]
    input_dir: Option<PathBuf>,

    /// --input-dir 使用時の glob パターン
    #[arg(long, default_value = "*.bin")]
    pattern: String,

    /// 出力ファイルパス（指定時は正常レコードのみ書き出し）
    #[arg(long)]
    output: Option<PathBuf>,

    /// 不正レコードの詳細を表示する最大件数
    #[arg(long, default_value_t = 100)]
    max_errors: usize,

    /// スレッド数（0 = 自動）
    #[arg(short = 't', long, default_value_t = 0)]
    threads: usize,
}

const JOB_SPEC: ToolSpec = ToolSpec {
    name: "validate_psv",
    resume_mode: ResumeMode::None,
    resume_args: &[],
    args: &[
        ArgSpec::new("data")
            .role(Role::InputList)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io)
            .required_unless(&["input_dir"]),
        ArgSpec::new("input_dir")
            .role(Role::InputDir)
            .section(Section::Io)
            .required_unless(&["data"]),
        ArgSpec::new("pattern").format_hint("*.bin").section(Section::Io),
        ArgSpec::new("output")
            .role(Role::OutputFile)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io)
            .dangers(&[Danger::OverwritesOutput]),
        ArgSpec::new("max_errors"),
        ArgSpec::new("threads").unit(Unit::Threads),
    ],
};

/// 不正理由の分類
#[derive(Default)]
struct ErrorStats {
    unpack_failed: u64,
    parse_failed: u64,
    no_king: u64,
    piece_overflow: u64,
    dead_piece: u64,
    double_pawn: u64,
    enemy_in_check: u64,
    bad_game_result: u64,
}

impl ErrorStats {
    fn total(&self) -> u64 {
        self.unpack_failed
            + self.parse_failed
            + self.no_king
            + self.piece_overflow
            + self.dead_piece
            + self.double_pawn
            + self.enemy_in_check
            + self.bad_game_result
    }
}

/// レコード単位の検証結果
enum ValidateResult {
    /// 正常レコード（output 用にバイト列を保持）
    Valid([u8; PSV_SIZE]),
    /// 不正レコード
    Invalid {
        category: &'static str,
        message: String,
    },
}

/// 1レコードを検証する（スレッドセーフ）
fn validate_record(record: &[u8; PSV_SIZE]) -> ValidateResult {
    // game_result チェック
    // SAFETY: record は常に PSV_SIZE バイトの配列なので from_bytes は必ず Some を返す
    let psv = PackedSfenValue::from_bytes(record).expect("PSV_SIZE バイトのバッファ");
    if !(-1..=1).contains(&psv.game_result) {
        return ValidateResult::Invalid {
            category: "bad_game_result",
            message: format!("game_result が不正: {}", psv.game_result),
        };
    }

    // PackedSfen → SFEN 文字列
    let sfen = match unpack_sfen(&psv.sfen) {
        Ok(s) => s,
        Err(e) => {
            return ValidateResult::Invalid {
                category: "unpack_failed",
                message: format!("unpack 失敗: {e}"),
            };
        }
    };

    // SFEN → Position
    let mut pos = Position::new();
    if let Err(e) = pos.set_sfen(&sfen) {
        return ValidateResult::Invalid {
            category: "parse_failed",
            message: format!("パースエラー: {e} | {sfen}"),
        };
    }

    // ルール違反チェック
    if let Some((category, reason)) = validate_position(&pos) {
        return ValidateResult::Invalid {
            category,
            message: format!("{reason} | {sfen}"),
        };
    }

    ValidateResult::Valid(*record)
}

/// reader から最大 buf.len() バイト読み込み、実際に読んだバイト数を返す
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// 検証で確定した実行内容。
struct Prepared {
    paths: Vec<PathBuf>,
    total_expected: u64,
    trailing_bytes_total: u64,
}

/// スレッドプールを作らずに求めた並列数。検証だけのときに使う。
fn planned_threads(threads: usize) -> usize {
    if threads > 0 {
        return threads;
    }
    std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&threads| threads > 0)
        .or_else(|| std::thread::available_parallelism().ok().map(usize::from))
        .unwrap_or(1)
}

/// 引数と入力を副作用なしで検査する。
fn validate(cli: &Cli, mode: Mode, validation: &mut Validation) -> Result<Prepared> {
    for path in cli.output.iter().chain(&cli.input_dir) {
        validation.protect(path);
    }
    let paths = collect_input_paths(cli.data.as_deref(), cli.input_dir.as_ref(), &cli.pattern)
        .inspect_err(|error| {
            let (code, ids): (_, &[&str]) = match (&cli.data, &cli.input_dir) {
                (None, None) => (ErrorCode::Missing, &["data", "input_dir"]),
                (Some(_), _) if error.kind() == io::ErrorKind::NotFound => {
                    (ErrorCode::InputNotFound, &["data"])
                }
                (Some(_), _) => (ErrorCode::InvalidValue, &["data"]),
                (None, Some(_)) if error.kind() == io::ErrorKind::NotFound => {
                    (ErrorCode::InputNotFound, &["input_dir"])
                }
                (None, Some(_)) => (ErrorCode::InvalidValue, &["input_dir", "pattern"]),
            };
            validation.blame(code, ids);
        })
        .context("入力パスの収集に失敗")?;

    for path in &paths {
        validation.protect(path);
    }

    if paths.is_empty() {
        validation.strict_error(
            ErrorCode::InputNotFound,
            &["input_dir", "pattern"],
            "入力ファイルが見つかりません",
        );
        return Ok(Prepared {
            paths,
            total_expected: 0,
            trailing_bytes_total: 0,
        });
    }

    let num_threads = match mode {
        Mode::Run => rayon::current_num_threads(),
        Mode::ValidateOnly => planned_threads(cli.threads),
    };
    eprintln!("{} ファイルを処理します（{} スレッド）", paths.len(), num_threads);

    // 全ファイルの総レコード数を事前計算（プログレスバー用）
    let mut total_expected = 0u64;
    let mut trailing_bytes_total = 0u64;
    for path in &paths {
        let file_size = validation
            .tagged(
                ErrorCode::InputNotFound,
                &["data", "input_dir"],
                std::fs::metadata(path)
                    .with_context(|| format!("ファイル情報の取得に失敗: {}", path.display())),
            )?
            .len();
        let trailing = file_size % PSV_SIZE as u64;
        if trailing != 0 {
            eprintln!(
                "Warning: {} のサイズが40バイトの倍数ではない（末尾 {} バイト余り）",
                path.display(),
                trailing
            );
            if validation.is_planning() {
                validation.warn(
                    "trailing_bytes",
                    &["data", "input_dir"],
                    format!(
                        "{} のサイズが 40 バイトの倍数ではありません（末尾 {trailing} バイト余り）",
                        path.display()
                    ),
                );
            }
            trailing_bytes_total += trailing;
        }
        total_expected += file_size / PSV_SIZE as u64;
        validation.add_input(path, Some(file_size), Some(file_size / PSV_SIZE as u64));
    }

    // 出力先と入力ファイルの重複チェック
    if let Some(ref output_path) = cli.output {
        validation.add_output(output_path, OutputKind::File, OnExisting::Overwrite);
        validation.tagged(
            ErrorCode::OutputConflict,
            &["output"],
            check_output_not_in_inputs(output_path, &paths)
                .context("出力先が入力ファイルと重複しています"),
        )?;
        if !validation.is_planning() {
            // 出力先の確認は検証だけで行い、通常の実行にファイルの確認を足さない。
        } else if output_path.is_dir() {
            validation.strict_error(
                ErrorCode::OutputConflict,
                &["output"],
                format!("出力先がディレクトリです: {}", output_path.display()),
            );
        } else if let Some(parent) = output_path.parent()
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
    validation
        .set_estimated_memory_bytes((CHUNK_SIZE * PSV_SIZE * 3 + 2 * 64 * 1024 * 1024) as u64);

    Ok(Prepared {
        paths,
        total_expected,
        trailing_bytes_total,
    })
}

fn main() -> Result<()> {
    let Invocation { cli, job, mode } = job_cli::parse::<Cli>(&JOB_SPEC);

    if mode == Mode::Run && cli.threads > 0 {
        rayon::ThreadPoolBuilder::new().num_threads(cli.threads).build_global().ok();
    }

    let mut validation = Validation::for_invocation(&job, mode);
    let prepared = validate(&cli, mode, &mut validation);
    let job = job_cli::start_job(&JOB_SPEC, &job, mode, validation, &prepared)?;
    let result = prepared.and_then(|prepared| run(&cli, &prepared, &job));
    job.finish_with(&result);
    result.map(|_| ())
}

fn run(cli: &Cli, prepared: &Prepared, job: &Job) -> Result<Outcome> {
    let paths = &prepared.paths;
    if paths.is_empty() {
        eprintln!("入力ファイルが見つかりません");
        return Ok(Outcome::Completed);
    }
    let trailing_bytes_total = prepared.trailing_bytes_total;

    let progress = ProgressBar::new(prepared.total_expected);
    progress.set_style(
        ProgressStyle::default_bar()
            .template(
                "[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} ({per_sec}, ETA {eta}) {msg}",
            )
            .expect("valid template"),
    );
    job.set_phase("validate", "局面の検証", 1, Some(1));
    job.track_bar(&progress, ProgressUnit::Records);

    let mut writer = cli
        .output
        .as_ref()
        .map(|path| {
            File::create(path)
                .with_context(|| format!("出力ファイルを作成できません: {}", path.display()))
                .map(|f| BufWriter::with_capacity(64 * 1024 * 1024, f))
        })
        .transpose()?;
    if let Some(path) = &cli.output {
        job.set_artifacts(vec![Artifact::new(ArtifactRole::Partial, path, false)]);
    }
    let mut stopped = false;

    let mut total_records = 0u64;
    let mut valid_records = 0u64;
    let mut errors = ErrorStats::default();
    let mut errors_shown = 0usize;

    let mut chunk: Vec<[u8; PSV_SIZE]> = Vec::with_capacity(CHUNK_SIZE);
    let mut bulk_buf = vec![0u8; CHUNK_SIZE * PSV_SIZE];

    'files: for path in paths {
        progress.set_message(format!("{}", path.file_name().unwrap_or_default().to_string_lossy()));
        if job.is_enabled() {
            job.set_current(Some(path.display().to_string()));
        }
        let file = File::open(path)
            .with_context(|| format!("ファイルを開けません: {}", path.display()))?;
        let mut reader = BufReader::with_capacity(64 * 1024 * 1024, file);

        loop {
            // 読む分が残っていないときの停止要求は、完了として終える。
            if total_records < prepared.total_expected && job.stop_requested() {
                stopped = true;
                break 'files;
            }
            // バルク読み込み
            let read_bytes = read_up_to(&mut reader, &mut bulk_buf)?;
            let complete_records = read_bytes / PSV_SIZE;
            if read_bytes % PSV_SIZE != 0 {
                progress.suspend(|| {
                    eprintln!(
                        "Warning: 不完全なレコード（{} バイト）をスキップ",
                        read_bytes % PSV_SIZE
                    );
                });
            }

            if complete_records == 0 {
                break;
            }

            // チャンクにコピー
            chunk.clear();
            for i in 0..complete_records {
                let offset = i * PSV_SIZE;
                let mut record = [0u8; PSV_SIZE];
                record.copy_from_slice(&bulk_buf[offset..offset + PSV_SIZE]);
                chunk.push(record);
            }

            // チャンク内を並列検証
            let results: Vec<ValidateResult> = chunk.par_iter().map(validate_record).collect();

            // 結果を集計（逐次、書き込み順序を保持）
            let chunk_base = total_records;
            for (i, result) in results.into_iter().enumerate() {
                let record_no = chunk_base + i as u64 + 1;
                match result {
                    ValidateResult::Valid(record) => {
                        valid_records += 1;
                        if let Some(ref mut w) = writer {
                            w.write_all(&record)?;
                        }
                    }
                    ValidateResult::Invalid { category, message } => {
                        match category {
                            "unpack_failed" => errors.unpack_failed += 1,
                            "parse_failed" => errors.parse_failed += 1,
                            "no_king" => errors.no_king += 1,
                            "piece_overflow" => errors.piece_overflow += 1,
                            "dead_piece" => errors.dead_piece += 1,
                            "double_pawn" => errors.double_pawn += 1,
                            "enemy_in_check" => errors.enemy_in_check += 1,
                            "bad_game_result" => errors.bad_game_result += 1,
                            _ => unreachable!("未知のカテゴリ: {category}"),
                        }
                        if errors_shown < cli.max_errors {
                            progress.suspend(|| {
                                eprintln!("[レコード#{record_no}] {message}");
                            });
                            errors_shown += 1;
                        }
                    }
                }
            }
            total_records += complete_records as u64;
            progress.set_position(total_records);
        }
    }

    if stopped {
        // finish は位置を末尾まで進めるので、止めた所の進みを残すには abandon を使う。
        progress.abandon();
    } else {
        progress.finish_and_clear();
    }

    let elapsed = progress.elapsed().as_secs_f64();
    let invalid = errors.total();
    job.set_metric("invalid_records", invalid as f64);

    eprintln!();
    println!("=== PSV 検証結果 ===");
    println!("総レコード数:       {total_records}");
    println!(
        "正常:               {valid_records} ({:.2}%)",
        100.0 * valid_records as f64 / total_records.max(1) as f64
    );
    println!(
        "不正:               {invalid} ({:.2}%)",
        100.0 * invalid as f64 / total_records.max(1) as f64
    );

    if invalid > 0 {
        println!();
        println!("--- 不正の内訳 ---");
        if errors.unpack_failed > 0 {
            println!("  unpack 失敗:      {}", errors.unpack_failed);
        }
        if errors.parse_failed > 0 {
            println!("  パースエラー:     {}", errors.parse_failed);
        }
        if errors.no_king > 0 {
            println!("  玉不在:           {}", errors.no_king);
        }
        if errors.piece_overflow > 0 {
            println!("  駒数超過:         {}", errors.piece_overflow);
        }
        if errors.dead_piece > 0 {
            println!("  行き所のない駒:   {}", errors.dead_piece);
        }
        if errors.double_pawn > 0 {
            println!("  二歩:             {}", errors.double_pawn);
        }
        if errors.enemy_in_check > 0 {
            println!("  相手玉に王手:     {}", errors.enemy_in_check);
        }
        if errors.bad_game_result > 0 {
            println!("  game_result 不正: {}", errors.bad_game_result);
        }
    }

    if trailing_bytes_total > 0 {
        println!();
        println!("末尾端数バイト:     {trailing_bytes_total}");
    }

    println!();
    if elapsed > 0.0 {
        println!(
            "処理時間:           {elapsed:.1} sec ({:.1} M rec/s)",
            total_records as f64 / elapsed / 1_000_000.0
        );
    } else {
        println!("処理時間:           {elapsed:.1} sec");
    }
    if let Some(ref path) = cli.output {
        println!("出力先:             {}", path.display());
        println!("出力レコード数:     {valid_records}");
    }

    // 残りの書き出しは、破棄のときと同じく 1 回だけ試す。失敗は終了コードに反映しない動きを保ち、
    // 状態ファイルにだけ残す。
    if let Some(Err(error)) = writer.map(BufWriter::into_inner) {
        let (error, writer) = error.into_parts();
        // 失敗した writer をそのまま破棄すると残りをもう一度書こうとするので、書かずに解体する。
        let _unwritten = writer.into_parts();
        job.finish(Outcome::Failed, Some(format!("出力ファイルの書き込みに失敗: {error}")));
    }
    if stopped {
        eprintln!("停止要求により、全レコードを読む前に終了しました");
        return Ok(Outcome::Stopped);
    }
    if let Some(path) = &cli.output {
        job.set_artifacts(vec![Artifact::new(ArtifactRole::Output, path, true)]);
    }
    Ok(Outcome::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[test]
    fn job_spec_covers_every_argument() {
        assert_eq!(job_cli::check_spec(Cli::command(), &JOB_SPEC), Vec::<String>::new());
    }

    #[test]
    fn describe_json_lists_every_argument() {
        let json = serde_json::to_value(job_cli::describe(Cli::command(), &JOB_SPEC)).unwrap();
        assert_eq!(json["tool"], "validate_psv");
        assert_eq!(json["capabilities"]["resume"]["mode"], "none");
        let args = json["command"]["args"].as_array().unwrap();
        assert_eq!(args.len(), JOB_SPEC.args.len() + 4);
        assert!(args.iter().all(|arg| arg["ui"]["gui"] != "blocked"));
    }

    fn validate_args(argv: &[&str]) -> serde_json::Value {
        let cli = Cli::try_parse_from(std::iter::once("validate_psv").chain(argv.iter().copied()))
            .expect("parse");
        let mut validation = Validation::new();
        let prepared = validate(&cli, Mode::ValidateOnly, &mut validation);
        serde_json::to_value(validation.into_report(prepared.as_ref().err())).expect("json")
    }

    #[test]
    fn data_or_input_dir_is_required_and_exclusive() {
        assert!(Cli::try_parse_from(["validate_psv", "--data", "a", "--input-dir", "d"]).is_err());
        let neither = validate_args(&[]);
        assert_eq!(neither["ok"], false);
        assert_eq!(neither["errors"][0]["code"], "missing");
        assert_eq!(neither["errors"][0]["args"], serde_json::json!(["data", "input_dir"]));
    }

    #[test]
    fn validation_plans_inputs_and_output_without_creating_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.bin");
        std::fs::write(&input, vec![0u8; 2 * PSV_SIZE + 5]).expect("write input");
        let output = dir.path().join("clean.bin");
        let report = validate_args(&[
            "--data",
            input.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ]);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["plan"]["inputs"][0]["records"], 2);
        assert_eq!(report["plan"]["outputs"][0]["on_existing"], "overwrite");
        assert_eq!(report["warnings"][0]["code"], "trailing_bytes");
        assert!(!output.exists());

        let report = validate_args(&[
            "--data",
            input.to_str().unwrap(),
            "--output",
            input.to_str().unwrap(),
        ]);
        assert_eq!(report["errors"][0]["code"], "output_conflict");
    }

    #[test]
    fn empty_input_dir_is_an_error_only_when_validating() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = validate_args(&["--input-dir", dir.path().to_str().unwrap()]);
        assert_eq!(report["ok"], false);
        assert_eq!(report["errors"][0]["code"], "input_not_found");

        let missing = dir.path().join("none.bin");
        let report = validate_args(&["--data", missing.to_str().unwrap()]);
        assert_eq!(report["errors"][0]["code"], "input_not_found");
        assert_eq!(report["errors"][0]["args"], serde_json::json!(["data"]));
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
        let cli = Cli::try_parse_from(std::iter::once("validate_psv").chain(argv.iter().copied()))
            .expect("parse");
        let prepared =
            validate(&cli, Mode::ValidateOnly, &mut Validation::new()).expect("validate");
        run(&cli, &prepared, job).expect("run")
    }

    #[test]
    fn stop_request_with_nothing_left_to_read_is_completed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let job = stop_requested_job(dir.path());
        let tail_only = dir.path().join("tail.bin");
        std::fs::write(&tail_only, vec![0u8; 5]).expect("write input");
        assert_eq!(run_args(&["--data", tail_only.to_str().unwrap()], &job), Outcome::Completed);

        let input = dir.path().join("in.bin");
        std::fs::write(&input, vec![0u8; 2 * PSV_SIZE]).expect("write input");
        assert_eq!(run_args(&["--data", input.to_str().unwrap()], &job), Outcome::Stopped);
        job.finish(Outcome::Stopped, None);
    }

    #[test]
    fn output_is_flushed_when_run_returns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = dir.path().join("in.bin");
        std::fs::write(&input, vec![0u8; 2 * PSV_SIZE]).expect("write input");
        let output = dir.path().join("out.bin");
        let outcome = run_args(
            &[
                "--data",
                input.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
            ],
            &Job::disabled(),
        );
        assert_eq!(outcome, Outcome::Completed);
        assert!(output.is_file());
    }
}
