//! preprocess_psv - PSVファイルにqsearch leaf置換を適用
//!
//! PackedSfenValue形式（40バイト/レコード）のPSVファイルに対して
//! qsearch leaf置換を適用する。
//!
//! # 使用例
//!
//! ```bash
//! # 基本的な使用法（Material評価）
//! cargo run -p tools --bin preprocess_psv -- \
//!   --input data.psv --output processed.psv
//!
//! # NNUEモデルを使用
//! cargo run -p tools --bin preprocess_psv -- \
//!   --input data.psv --output processed.psv --nnue model.nnue
//!
//! # 並列処理（4スレッド）
//! cargo run -p tools --bin preprocess_psv -- \
//!   --input data.psv --output processed.psv --threads 4
//!
//! # 局面が変わった出力行の bitmap mask も生成
//! cargo run -p tools --bin preprocess_psv -- \
//!   --input data.psv --output processed.psv \
//!   --moved-mask moved.bits
//! ```
//!
//! # moved mask の契約
//!
//! packed SFEN（先頭32 byte）が変わった行を 1 とする LSB-first bitmap を出力できる。
//! `--output` があれば bit は出力行番号、省略時は入力の物理レコード番号に対応する。
//! `--moved-leaf` と `--moved-leaf-index` は変更行の末端局面と入力番号を保存する。

use anyhow::{Context, Result};
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tools::job_cli::{
    self, ArgSpec, Artifact, ArtifactRole, Danger, ErrorCode, Invocation, Job, JobArgs, Mode,
    OnExisting, Outcome, OutputKind, ProgressUnit, ResumeMode, Role, Section, ToolSpec, Unit,
    Validation,
};
use tools::mask_io::BitmapWriter;
use tools::nnue_routing::{
    NativeRouting, ProgressCoefficients, apply_fv_scale, parse_native_layer_stack_bucket_mode,
    validate_fv_scale, validate_routing_header,
};

use std::cell::RefCell;

use rshogi_core::nnue::{get_network, init_nnue};
use rshogi_core::position::Position;
use tools::packed_sfen::{PackedSfenValue, pack_position, unpack_sfen};
use tools::qsearch_pv::{
    MaterialEvaluator, NnueStacks, QsearchResult, qsearch_with_pv, qsearch_with_pv_nnue,
};

/// PackedSfenValue形式のPSVファイルにqsearch leaf置換を適用
#[derive(Parser)]
#[command(
    name = "preprocess_psv",
    version,
    about = "PSVファイルにqsearch leaf置換を適用\n\n各局面をqsearchのPV末端局面に置換して出力"
)]
struct Cli {
    /// 入力PSVファイル
    #[arg(short, long)]
    input: PathBuf,

    /// 出力PSVファイル（省略時は --moved-mask が必須）
    #[arg(short, long, required_unless_present = "moved_mask")]
    output: Option<PathBuf>,

    /// packed SFEN が変わった行を示す LSB-first bitmap の出力先
    #[arg(long)]
    moved_mask: Option<PathBuf>,

    /// packed SFEN が変わった行の末端 PSV レコードの出力先
    #[arg(long, requires = "moved_leaf_index")]
    moved_leaf: Option<PathBuf>,

    /// 末端 PSV 各行に対応する入力レコード番号（0 始まりの u64 LE）の出力先
    #[arg(long, requires = "moved_leaf")]
    moved_leaf_index: Option<PathBuf>,

    /// qsearchの最大深さ（ノード制限と併用で爆発防止）
    #[arg(long, default_value_t = 16)]
    max_ply: i32,

    /// 並列処理スレッド数（0=自動）
    #[arg(short, long, default_value_t = 1)]
    threads: usize,

    /// NNUEモデルファイル（省略時はMaterial評価、--rescoreには必須）
    #[arg(long)]
    nnue: Option<PathBuf>,

    /// 内蔵 NNUE の FV_SCALE（0 は自動判定、正の値は指定値で上書き）。
    #[arg(long, default_value_t = 0)]
    fv_scale: i32,

    /// LayerStacks bucket mode。ヘッダに ls_bucket がない LayerStacks NNUE では必須。
    #[arg(long)]
    ls_bucket_mode: Option<String>,

    /// 進行度方式が推論に使う bucket 数。
    #[arg(long)]
    ls_progress_buckets: Option<usize>,

    /// 進行度方式 (progresskpabs / progresskpabsq16) 用の進行度係数ファイル。
    #[arg(long)]
    ls_progress_coeff: Option<PathBuf>,

    /// 処理するレコード数の上限（0=無制限）
    #[arg(long, default_value_t = 0)]
    limit: u64,

    /// 詳細出力
    #[arg(short, long)]
    verbose: bool,

    /// 手番反転時にscoreとgame_resultの符号を補正しない（デバッグ用）
    /// qsearch leaf置換で手番が変わった場合でもscoreとgame_resultを反転しない
    #[arg(long)]
    no_fix_stm_sign: bool,

    /// qsearch leaf置換後にNNUEで再評価（推奨）
    /// 元の評価値を破棄し、指定したNNUEモデルで評価し直す
    /// これにより局面とスコアの整合性が保証される
    #[arg(long)]
    rescore: bool,

    /// 王手局面をスキップ（--output が必要）
    #[arg(long, requires = "output")]
    skip_in_check: bool,

    /// スコアのクリップ範囲（±この値にクリップ、--rescore時のみ有効）
    #[arg(long, default_value_t = 10000)]
    score_clip: i16,
}

const JOB_SPEC: ToolSpec = ToolSpec {
    name: "preprocess_psv",
    resume_mode: ResumeMode::None,
    resume_args: &[],
    args: &[
        ArgSpec::new("input")
            .role(Role::InputFile)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io),
        ArgSpec::new("output")
            .role(Role::OutputFile)
            .file_kinds(&["psv", "bin"])
            .section(Section::Io)
            .dangers(&[Danger::OverwritesOutput])
            .required_unless(&["moved_mask"]),
        ArgSpec::new("moved_mask")
            .role(Role::OutputFile)
            .dangers(&[Danger::OverwritesOutput]),
        ArgSpec::new("moved_leaf")
            .role(Role::OutputFile)
            .file_kinds(&["psv", "bin"])
            .dangers(&[Danger::OverwritesOutput])
            .requires(&["moved_leaf_index"]),
        ArgSpec::new("moved_leaf_index")
            .role(Role::OutputFile)
            .dangers(&[Danger::OverwritesOutput])
            .requires(&["moved_leaf"]),
        ArgSpec::new("max_ply").unit(Unit::Plies),
        ArgSpec::new("threads").unit(Unit::Threads).section(Section::Basic),
        ArgSpec::new("nnue")
            .role(Role::NnueFile)
            .file_kinds(&["bin", "nnue"])
            .section(Section::Basic),
        ArgSpec::new("fv_scale").section(Section::Engine).range(Some(0.0), None),
        ArgSpec::new("ls_bucket_mode").format_hint("progresskpabsq16"),
        ArgSpec::new("ls_progress_buckets"),
        ArgSpec::new("ls_progress_coeff").role(Role::ProgressCoeffFile),
        ArgSpec::new("limit").unit(Unit::Records),
        ArgSpec::new("verbose"),
        ArgSpec::new("no_fix_stm_sign"),
        ArgSpec::new("rescore").section(Section::Basic).requires(&["nnue"]),
        ArgSpec::new("skip_in_check").section(Section::Basic).requires(&["output"]),
        ArgSpec::new("score_clip")
            .unit(Unit::Cp)
            .range(Some(0.0), Some(i16::MAX as f64)),
    ],
};

/// 停止要求か Ctrl-C で、出力を確定せずに終えたことを表すエラー。
#[derive(Debug)]
struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Interrupted; output files were not updated")
    }
}

impl std::error::Error for Interrupted {}

/// 処理中にCtrl-Cが押されたかを追跡
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// qsearchの初期alpha値
const QSEARCH_ALPHA_INIT: i32 = -30000;
/// qsearchの初期beta値
const QSEARCH_BETA_INIT: i32 = 30000;

/// チャンクサイズ（レコード数）。chunk バッファ約40MB + results バッファ約40MB = ピーク約80MB/チャンク。
const CHUNK_SIZE: usize = 1_000_000;

/// I/Oバッファサイズ（8MB）
const IO_BUF_SIZE: usize = 8 * 1024 * 1024;

/// 処理結果
enum ProcessResult {
    /// 正常に処理完了
    Ok([u8; PackedSfenValue::SIZE]),
    /// スキップ（王手局面など）
    Skip,
    /// エラー
    Error(anyhow::Error),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ResultCounts {
    skipped: u64,
    errors: u64,
    succeeded: u64,
    moved: u64,
}

struct TemporaryFiles {
    paths: Vec<PathBuf>,
}

impl TemporaryFiles {
    fn new() -> Self {
        Self { paths: Vec::new() }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    /// rename 済みのパスを Drop の削除対象から外す。
    fn untrack(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
    }
}

impl Drop for TemporaryFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 処理オプション
#[derive(Clone, Copy)]
struct ProcessOptions {
    max_ply: i32,
    fix_stm_sign: bool,
    rescore: bool,
    skip_in_check: bool,
    score_clip: i16,
}

/// 検証で確定した実行内容。
#[derive(Clone, Copy)]
struct Prepared {
    file_size: u64,
    record_count: u64,
    process_count: u64,
}

/// 引数どうしの関係と出力先を副作用なしで検査する。NNUE モデルは読まない。
fn validate(cli: &Cli, validation: &mut Validation) -> Result<()> {
    validation.tagged(ErrorCode::InvalidValue, &["fv_scale"], validate_fv_scale(cli.fv_scale))?;
    if cli.fv_scale > 0 && cli.nnue.is_none() {
        validation.blame(ErrorCode::Missing, &["fv_scale", "nnue"]);
        anyhow::bail!("--fv-scale requires --nnue");
    }
    protect_job_paths(cli, validation);

    // 入力ファイルの存在確認
    if !cli.input.exists() {
        validation.blame(ErrorCode::InputNotFound, &["input"]);
        anyhow::bail!("Input file not found: {}", cli.input.display());
    }

    // --rescoreは--nnueが必須
    if cli.rescore {
        if cli.nnue.is_none() {
            validation.blame(ErrorCode::Missing, &["nnue", "rescore"]);
        }
        anyhow::ensure!(cli.nnue.is_some(), "--rescore requires --nnue option");
        if cli.score_clip < 0 {
            validation.blame(ErrorCode::InvalidValue, &["score_clip"]);
        }
        anyhow::ensure!(cli.score_clip >= 0, "--score-clip must be non-negative");
    }

    const OUTPUT_IDS: [&str; 4] = ["output", "moved_mask", "moved_leaf", "moved_leaf_index"];
    for path in output_paths(cli).into_iter().flatten() {
        validation.add_output(path, OutputKind::File, OnExisting::Overwrite);
    }
    validation.tagged(ErrorCode::OutputConflict, &OUTPUT_IDS, validate_all_output_paths(cli))?;
    if validation.is_planning() {
        for (id, path) in OUTPUT_IDS.into_iter().zip(output_paths(cli)) {
            if let Some(parent) = path.and_then(Path::parent)
                && !parent.as_os_str().is_empty()
                && !parent.is_dir()
            {
                validation.strict_error(
                    ErrorCode::InvalidValue,
                    &[id],
                    format!("出力先のディレクトリがありません: {}", parent.display()),
                );
            }
        }
        let input_bytes = std::fs::metadata(&cli.input).ok().map(|metadata| metadata.len());
        validation.add_input(
            &cli.input,
            input_bytes,
            input_bytes.map(|bytes| bytes / PackedSfenValue::SIZE as u64),
        );
    }
    if let Some(ref nnue_path) = cli.nnue {
        if !nnue_path.exists() {
            validation.blame(ErrorCode::InputNotFound, &["nnue"]);
            anyhow::bail!("NNUE model file not found: {}", nnue_path.display());
        }
        // モデルと係数は実行が読むだけのファイルなので、入力として plan に載せる。
        if validation.is_planning() {
            for resource in [Some(nnue_path), cli.ls_progress_coeff.as_ref()].into_iter().flatten()
            {
                let bytes = std::fs::metadata(resource).ok().map(|metadata| metadata.len());
                validation.add_input(resource, bytes, None);
            }
        }
    }
    Ok(())
}

/// 状態ファイル・停止要求ファイルを置かせない場所を、引数の検査より前に足す。
///
/// 出力は、書きかけの `.tmp` も守る (plan には載らない)。
fn protect_job_paths(cli: &Cli, validation: &mut Validation) {
    if !validation.is_guarding() {
        return;
    }
    for path in read_only_resource_paths(cli) {
        validation.protect(path);
    }
    for path in output_paths(cli).into_iter().flatten() {
        validation.protect(path);
        if let Ok(staging) = temporary_path(path) {
            validation.protect(&staging);
        }
    }
}

/// モデルを読まずに確かめられる、モデルに関わる引数の検査。検証だけのときに呼ぶ。
///
/// 実行は同じ検査をモデルの読み込みの中と後で行う。
fn validate_model_args(cli: &Cli, validation: &mut Validation) -> Result<()> {
    if cli.nnue.is_none() {
        return Ok(());
    }
    if let Some(path) = &cli.nnue
        && let Err(error) = validate_routing_header(
            path,
            cli.ls_bucket_mode.as_deref(),
            cli.ls_progress_buckets,
            cli.ls_progress_coeff.is_some(),
        )
    {
        validation.strict_error(
            ErrorCode::InvalidValue,
            &[
                "nnue",
                "ls_bucket_mode",
                "ls_progress_buckets",
                "ls_progress_coeff",
            ],
            format!("{error:#}"),
        );
    }
    validation.defer(
        "nnue_format",
        "評価関数の形式と LayerStacks の bucket の指定は、モデルの読み込み時に確かめます",
    );
    if let Some(mode) = cli.ls_bucket_mode.as_deref() {
        validation.tagged(
            ErrorCode::InvalidValue,
            &["ls_bucket_mode"],
            parse_native_layer_stack_bucket_mode(mode),
        )?;
    }
    if let Some(coeff) = &cli.ls_progress_coeff {
        if coeff.is_file() {
            validation.defer(
                "progress_coeff",
                "進行度係数ファイルの中身は、モデルの読み込み後に確かめます",
            );
        } else {
            validation.strict_error(
                ErrorCode::InputNotFound,
                &["ls_progress_coeff"],
                format!("進行度係数ファイルがありません: {}", coeff.display()),
            );
        }
    }
    Ok(())
}

/// 入力の大きさから処理件数を決める。末尾の端数を捨てられない指定はエラーにする。
fn inspect_input(cli: &Cli, validation: &mut Validation) -> Result<Prepared> {
    // 入力ファイルサイズからレコード数を計算
    let file_size = validation
        .tagged(ErrorCode::InputNotFound, &["input"], std::fs::metadata(&cli.input))?
        .len();
    let record_count = file_size / PackedSfenValue::SIZE as u64;

    if file_size % PackedSfenValue::SIZE as u64 != 0 {
        if cli.output.is_none() && (cli.limit == 0 || cli.limit > record_count) {
            validation.blame(ErrorCode::InvalidValue, &["input"]);
            anyhow::bail!("Failed to read input record {record_count}: incomplete PSV record");
        }
        if validation.is_planning() {
            validation.warn(
                "trailing_bytes",
                &["input"],
                format!(
                    "入力の大きさ ({file_size} バイト) がレコード長 {} の倍数ではありません。末尾の端数は捨てます",
                    PackedSfenValue::SIZE
                ),
            );
        }
    }

    let process_count = if cli.limit > 0 && cli.limit < record_count {
        cli.limit
    } else {
        record_count
    };
    let prepared = Prepared {
        file_size,
        record_count,
        process_count,
    };
    if !validation.is_planning() {
        return Ok(prepared);
    }
    // 変更行だけを書く補助の出力は大きさが入力の中身で決まるので、主な出力だけのときに見積もる。
    if let [Some(_), None, None, None] = output_paths(cli) {
        validation.set_estimated_output_bytes(process_count * PackedSfenValue::SIZE as u64);
    }
    let model_bytes = cli
        .nnue
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map_or(0, |metadata| metadata.len());
    let chunk_bytes = CHUNK_SIZE * (PackedSfenValue::SIZE + size_of::<ProcessResult>());
    let buffers = IO_BUF_SIZE * (1 + output_paths(cli).into_iter().flatten().count());
    validation.set_estimated_memory_bytes((chunk_bytes + buffers) as u64 + model_bytes);

    Ok(prepared)
}

/// NNUE モデルを読み、LayerStacks の bucket の割り当てを適用する。モデルを使うなら `true`。
fn load_nnue(cli: &Cli) -> Result<bool> {
    let Some(ref nnue_path) = cli.nnue else {
        return Ok(false);
    };
    apply_fv_scale(cli.fv_scale);
    init_nnue(nnue_path).context("Failed to load NNUE model")?;
    eprintln!("NNUE model loaded: {}", nnue_path.display());
    let network = get_network().context("NNUE was not initialized")?;
    let mode = cli
        .ls_bucket_mode
        .as_deref()
        .map(parse_native_layer_stack_bucket_mode)
        .transpose()?;
    if let Some(plan) = NativeRouting::prepare(
        network.layer_stack_num_buckets(),
        network.layer_stack_bucket_spec(),
        mode,
        cli.ls_progress_buckets,
        cli.ls_progress_coeff.is_some(),
    )
    .context("native routing: --ls-bucket-mode / --ls-progress-buckets / --ls-progress-coeff")?
    {
        plan.apply(|| {
            cli.ls_progress_coeff.as_deref().map(ProgressCoefficients::load).transpose()
        })?;
    }
    Ok(true)
}

fn main() -> Result<()> {
    env_logger::init();
    let Invocation { cli, job, mode } = job_cli::parse::<Cli>(&JOB_SPEC);

    let mut validation = Validation::for_invocation(&job, mode);
    let prepared = validate(&cli, &mut validation).and_then(|()| match mode {
        // 実行は、モデルの読み込みの後に同じ検査を行う (エラーと表示の順序を保つ)。
        Mode::Run => Ok(()),
        Mode::ValidateOnly => validate_model_args(&cli, &mut validation)
            .and_then(|()| inspect_input(&cli, &mut validation).map(|_| ())),
    });
    let job = job_cli::start_job(&JOB_SPEC, &job, mode, validation, &prepared)?;
    job.bind_stop_flag(&INTERRUPTED);
    let result = prepared.and_then(|()| run(&cli, &job));
    if result.as_ref().is_err_and(|error| error.is::<Interrupted>()) {
        job.finish(Outcome::Stopped, None);
    }
    job.finish_with(&result);
    result.map(|_| ())
}

fn run(cli: &Cli, job: &Job) -> Result<Outcome> {
    let phases = if cli.nnue.is_some() { 2 } else { 1 };
    if cli.nnue.is_some() {
        job.set_phase("load_nnue", "評価関数の読み込み", 1, Some(phases));
    }

    if INTERRUPTED.load(Ordering::Acquire) {
        return Err(Interrupted.into());
    }

    // NNUEモデルのロード
    let use_nnue = load_nnue(cli)?;

    // Ctrl-Cハンドラを設定
    ctrlc::set_handler(|| {
        eprintln!("\nInterrupted!");
        INTERRUPTED.store(true, Ordering::Release);
    })
    .context("Failed to set Ctrl-C handler")?;

    // スレッド数を設定
    if cli.threads > 0 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(cli.threads)
            .build_global()
            .unwrap_or_else(|e| {
                eprintln!("Warning: Failed to set thread count: {e}");
            });
    }

    let Prepared {
        file_size,
        record_count,
        process_count,
    } = inspect_input(cli, &mut Validation::for_invocation(&JobArgs::default(), Mode::Run))?;
    if file_size % PackedSfenValue::SIZE as u64 != 0 {
        eprintln!(
            "Warning: File size ({file_size}) is not a multiple of record size ({}). Trailing bytes will be ignored.",
            PackedSfenValue::SIZE
        );
    }

    eprintln!(
        "Input file: {} ({} bytes, {} records)",
        cli.input.display(),
        file_size,
        record_count
    );
    eprintln!("Processing {} records with {} thread(s)", process_count, cli.threads);
    eprintln!("Max ply: {}", cli.max_ply);
    let fix_stm_sign = !cli.no_fix_stm_sign;
    eprintln!("STM sign fix: {}", if fix_stm_sign { "enabled" } else { "disabled" });
    eprintln!("Rescore with NNUE: {}", if cli.rescore { "yes" } else { "no" });
    eprintln!("Skip in-check positions: {}", if cli.skip_in_check { "yes" } else { "no" });
    if let Some(path) = &cli.moved_mask {
        eprintln!("Moved mask: {}", path.display());
    }
    if cli.rescore {
        eprintln!("Score clip: ±{}", cli.score_clip);
    }

    // 処理オプションを構築
    let opts = ProcessOptions {
        max_ply: cli.max_ply,
        fix_stm_sign,
        rescore: cli.rescore,
        skip_in_check: cli.skip_in_check,
        score_clip: cli.score_clip,
    };

    // 処理実行
    job.set_phase("process", "qsearch leaf 置換", phases, Some(phases));
    process_file(cli, process_count, use_nnue, opts, job)?;

    for (label, path) in ["Output", "Moved mask", "Moved leaf", "Moved leaf index"]
        .into_iter()
        .zip(output_paths(cli))
    {
        if let Some(path) = path {
            eprintln!("{label}: {}", path.display());
        }
    }
    job.set_artifacts(
        output_paths(cli)
            .into_iter()
            .flatten()
            .map(|path| Artifact::new(ArtifactRole::Output, path, true))
            .collect(),
    );

    Ok(Outcome::Completed)
}

struct OutputWriters<W> {
    psv: Option<W>,
    mask: Option<BitmapWriter<W>>,
    leaf: Option<(W, W)>,
}

impl<W: Write> OutputWriters<W> {
    fn finish(self) -> Result<()> {
        if let Some(mut writer) = self.psv {
            writer.flush()?;
        }
        if let Some(mask) = self.mask {
            mask.finish()?;
        }
        if let Some((mut leaf, mut index)) = self.leaf {
            leaf.flush()?;
            index.flush()?;
        }
        Ok(())
    }
}

fn collect_results<W: Write>(
    original_records: &[[u8; PackedSfenValue::SIZE]],
    results: &[ProcessResult],
    writers: &mut OutputWriters<W>,
    input_start: u64,
    verbose: bool,
) -> Result<ResultCounts> {
    anyhow::ensure!(
        original_records.len() == results.len(),
        "Internal error: input/result count mismatch ({} != {})",
        original_records.len(),
        results.len()
    );
    let mut counts = ResultCounts::default();
    for (offset, (original, result)) in original_records.iter().zip(results).enumerate() {
        let input_index = input_start + offset as u64;
        match result {
            ProcessResult::Ok(new_record) => {
                if let Some(writer) = &mut writers.psv {
                    writer.write_all(new_record)?;
                }
                let moved = new_record[..32] != original[..32];
                if let Some(mask) = &mut writers.mask {
                    mask.push(moved)?;
                }
                if moved {
                    if let Some((leaf, index)) = &mut writers.leaf {
                        leaf.write_all(new_record)?;
                        index.write_all(&input_index.to_le_bytes())?;
                    }
                    counts.moved += 1;
                }
                counts.succeeded += 1;
            }
            ProcessResult::Skip => {
                // --output なしの mask は bit を入力の物理行に対応させるので、行を詰められない。
                anyhow::ensure!(
                    writers.psv.is_some(),
                    "Internal error: input record {input_index} was skipped without --output"
                );
                counts.skipped += 1;
            }
            ProcessResult::Error(error) => {
                if writers.psv.is_none() {
                    anyhow::bail!("Error processing input record {input_index}: {error:#}");
                }
                counts.errors += 1;
                if verbose {
                    eprintln!("Error processing input record {input_index}: {error}");
                }
            }
        }
    }
    Ok(counts)
}

fn output_paths(cli: &Cli) -> [Option<&Path>; 4] {
    [
        cli.output.as_deref(),
        cli.moved_mask.as_deref(),
        cli.moved_leaf.as_deref(),
        cli.moved_leaf_index.as_deref(),
    ]
}

fn temporary_path(path: &Path) -> Result<PathBuf> {
    let file_name = path
        .file_name()
        .with_context(|| format!("Output path has no file name: {}", path.display()))?;
    let mut temporary_name = file_name.to_os_string();
    temporary_name.push(".tmp");
    Ok(path.with_file_name(temporary_name))
}

fn staging_paths(cli: &Cli) -> Result<[Option<PathBuf>; 4]> {
    let [psv, mask, leaf, index] = output_paths(cli);
    Ok([
        psv.map(temporary_path).transpose()?,
        mask.map(temporary_path).transpose()?,
        leaf.map(temporary_path).transpose()?,
        index.map(temporary_path).transpose()?,
    ])
}

fn validate_all_output_paths(cli: &Cli) -> Result<()> {
    validate_temporary_paths(cli, &staging_paths(cli)?)
}

/// 処理中に読み込むだけでディスク上に残す前提のファイル (書き込み先と衝突させない)。
fn read_only_resource_paths(cli: &Cli) -> impl Iterator<Item = &Path> {
    [cli.input.as_path()]
        .into_iter()
        .chain([cli.nnue.as_deref(), cli.ls_progress_coeff.as_deref()].into_iter().flatten())
}

fn validate_temporary_paths(cli: &Cli, staging: &[Option<PathBuf>; 4]) -> Result<()> {
    let outputs: Vec<_> = output_paths(cli)
        .into_iter()
        .flatten()
        .chain(staging.iter().filter_map(Option::as_deref))
        .collect();
    for path in &outputs {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) => anyhow::ensure!(
                metadata.is_file() || metadata.is_symlink(),
                "Output path is not a regular file: {}",
                path.display()
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to inspect output {}", path.display()));
            }
        }
    }
    let resources: Vec<_> = read_only_resource_paths(cli).collect();
    tools::output_path::ensure_safe_output_paths(&outputs, &resources)
}

fn open_staging_files(
    cli: &Cli,
    paths: &[&Path],
    cleanup: &mut TemporaryFiles,
) -> Result<Vec<File>> {
    let resources: Vec<_> = read_only_resource_paths(cli).collect();
    let mut new_files = TemporaryFiles::new();
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => {
                new_files.track(path.to_path_buf());
                Ok(file)
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                OpenOptions::new().write(true).open(path)
            }
            Err(err) => Err(err),
        }
        .with_context(|| format!("Failed to open staging {}", path.display()))?;
        let others: Vec<&Path> = output_paths(cli)
            .into_iter()
            .flatten()
            .chain(paths.iter().copied().filter(|other| other != path))
            .collect();
        tools::output_path::ensure_safe_output_file(&file, path, &resources, &others)?;
        files.push(file);
    }
    // 後続の open が別の最終出力と同じ実体を作る場合も、truncate 前に拒否する。
    for (index, file) in files.iter().enumerate() {
        let others: Vec<&Path> = output_paths(cli)
            .into_iter()
            .flatten()
            .chain(
                paths
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .map(|(_, path)| *path),
            )
            .collect();
        tools::output_path::ensure_safe_output_file(file, paths[index], &resources, &others)?;
    }
    for path in paths {
        new_files.untrack(path);
        cleanup.track(path.to_path_buf());
    }
    for file in &files {
        file.set_len(0)?;
    }
    Ok(files)
}

/// ファイルをチャンクストリーミングで処理
fn process_file(
    cli: &Cli,
    process_count: u64,
    use_nnue: bool,
    opts: ProcessOptions,
    job: &Job,
) -> Result<()> {
    let staging = staging_paths(cli)?;
    validate_temporary_paths(cli, &staging)?;
    let mut temporary_files = TemporaryFiles::new();

    // 進捗バー設定
    let progress = ProgressBar::new(process_count);
    progress.set_style(
        ProgressStyle::default_bar()
            .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} ({per_sec}) {msg}")
            .expect("valid template"),
    );
    job.track_bar(&progress, ProgressUnit::Records);

    // 入力ファイルを読み込み
    let in_file = File::open(&cli.input)
        .with_context(|| format!("Failed to open {}", cli.input.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_SIZE, in_file);

    let paths: Vec<_> = staging.iter().filter_map(Option::as_deref).collect();
    let mut files = open_staging_files(cli, &paths, &mut temporary_files)?.into_iter();
    let [psv, mask, leaf, index] = staging.each_ref().map(|path| {
        path.as_ref().map(|_| {
            BufWriter::with_capacity(IO_BUF_SIZE, files.next().expect("opened staging file"))
        })
    });
    let mut writers = OutputWriters {
        psv,
        mask: mask.map(BitmapWriter::new),
        leaf: leaf.zip(index),
    };

    if use_nnue {
        eprintln!("Using NNUE evaluation (with incremental updates)");
    } else {
        eprintln!("Using Material evaluation");
    }

    // カウンタ（メインスレッドのみで加算するため通常の u64）
    let mut error_count = 0u64;
    let mut skipped_count = 0u64;
    let mut moved_count = 0u64;

    let verbose = cli.verbose;
    let mut remaining = process_count;
    let mut chunk: Vec<[u8; PackedSfenValue::SIZE]> = Vec::with_capacity(CHUNK_SIZE);
    let mut total_succeeded = 0u64;
    let mut total_processed = 0u64;
    let mut buffer = [0u8; PackedSfenValue::SIZE];

    progress.set_message("Processing...");

    // チャンク単位でストリーミング処理
    while remaining > 0 {
        if INTERRUPTED.load(Ordering::Acquire) {
            progress.abandon_with_message("Interrupted");
            // 何も公開していないので、ラッパースクリプトが後段へ進まないよう
            // 成功 (exit 0) にはしない。
            return Err(Interrupted.into());
        }

        // チャンクを読み込み
        chunk.clear();
        let chunk_target = remaining.min(CHUNK_SIZE as u64);
        for offset in 0..chunk_target {
            match reader.read_exact(&mut buffer) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && cli.output.is_some() => {
                    break;
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("Failed to read input record {}", total_processed + offset)
                    });
                }
            }
            chunk.push(buffer);
        }

        if chunk.is_empty() {
            break;
        }

        remaining -= chunk.len() as u64;

        // 並列処理
        let results: Vec<ProcessResult> = if use_nnue {
            chunk
                .par_iter()
                .map(|record| {
                    if INTERRUPTED.load(Ordering::Acquire) {
                        return ProcessResult::Ok(*record);
                    }

                    // スレッドローカルでNnueStacksを管理
                    thread_local! {
                        static NNUE_STACKS: RefCell<NnueStacks> = RefCell::new(NnueStacks::new());
                    }

                    NNUE_STACKS.with(|stacks| {
                        let mut stacks = stacks.borrow_mut();
                        stacks.reset();
                        process_record_nnue(record, &mut stacks, opts)
                    })
                })
                .collect()
        } else {
            let evaluator = MaterialEvaluator;
            chunk
                .par_iter()
                .map(|record| {
                    if INTERRUPTED.load(Ordering::Acquire) {
                        return ProcessResult::Ok(*record);
                    }
                    process_record_material(record, &evaluator, opts)
                })
                .collect()
        };

        // 結果を集計・書き出し
        let chunk_count = results.len() as u64;
        let counts = collect_results(&chunk, &results, &mut writers, total_processed, verbose)?;
        total_succeeded += counts.succeeded;
        error_count += counts.errors;
        skipped_count += counts.skipped;
        moved_count += counts.moved;
        total_processed += chunk_count;

        // チャンク処理完了後にまとめて進捗更新
        progress.inc(chunk_count);
    }

    // 最終チャンクの並列処理中に割り込まれた場合も成果物を確定しない。
    if INTERRUPTED.load(Ordering::Acquire) {
        progress.abandon_with_message("Interrupted");
        return Err(Interrupted.into());
    }

    writers.finish()?;
    validate_temporary_paths(cli, &staging)?;
    if INTERRUPTED.load(Ordering::Acquire) {
        progress.abandon_with_message("Interrupted");
        return Err(Interrupted.into());
    }

    publish_outputs(cli, &staging, &mut temporary_files)?;
    // EOF で早期終了した場合でも進捗バーが100%になるよう実処理件数に合わせる
    progress.set_length(total_processed);
    progress.finish_with_message("Done");

    if total_processed != process_count {
        eprintln!("Note: processed {} records (expected {})", total_processed, process_count);
    }

    let final_errors = error_count;
    let final_skipped = skipped_count;
    if final_errors > 0 {
        eprintln!("Note: {final_errors} positions had errors");
    }
    if final_skipped > 0 {
        if total_processed > 0 {
            eprintln!(
                "Skipped: {} ({:.2}%)",
                final_skipped,
                final_skipped as f64 / total_processed as f64 * 100.0
            );
        } else {
            eprintln!("Skipped: {}", final_skipped);
        }
    }

    let moved_rate = if total_succeeded == 0 {
        0.0
    } else {
        moved_count as f64 / total_succeeded as f64 * 100.0
    };
    if cli.output.is_some() && total_succeeded == 0 {
        eprintln!("Moved: {moved_count}");
    } else {
        eprintln!("Moved: {moved_count} ({moved_rate:.2}%)");
    }
    if cli.output.is_some() {
        eprintln!("Wrote {total_succeeded} records");
    } else {
        eprintln!("Processed {total_succeeded} records");
    }

    Ok(())
}

fn publish_outputs(
    cli: &Cli,
    staging: &[Option<PathBuf>; 4],
    temporary_files: &mut TemporaryFiles,
) -> Result<()> {
    let outputs = output_paths(cli);
    // 後続の rename が失敗しても別実行のファイルが揃って見えないようにする。
    if outputs.iter().flatten().count() > 1 {
        for path in outputs[1..].iter().flatten() {
            if let Err(err) = std::fs::remove_file(path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(err)
                    .with_context(|| format!("Failed to remove stale output {}", path.display()));
            }
        }
    }

    // rename 済みの出力は後続の rename が失敗しても残す (完成した PSV を作り直さずに済むように)。
    for (tmp, output) in staging.iter().flatten().zip(outputs.into_iter().flatten()) {
        std::fs::rename(tmp, output).with_context(|| {
            format!("Failed to rename {} -> {}", tmp.display(), output.display())
        })?;
        temporary_files.untrack(tmp);
    }
    Ok(())
}

/// 1レコードを処理（Material評価版）
/// 注意: --rescoreオプションはNNUEモードでのみ有効
fn process_record_material(
    record: &[u8; PackedSfenValue::SIZE],
    evaluator: &MaterialEvaluator,
    opts: ProcessOptions,
) -> ProcessResult {
    // PackedSfenValueを読み込み
    let psv = match PackedSfenValue::from_bytes(record) {
        Some(p) => p,
        None => {
            return ProcessResult::Error(anyhow::anyhow!("Failed to parse PackedSfenValue"));
        }
    };

    // PackedSfen → SFEN → Position
    let sfen = match unpack_sfen(&psv.sfen) {
        Ok(s) => s,
        Err(e) => {
            return ProcessResult::Error(anyhow::anyhow!("Failed to unpack SFEN: {e}"));
        }
    };

    let mut pos = Position::new();
    if let Err(e) = pos.set_sfen(&sfen) {
        return ProcessResult::Error(anyhow::anyhow!("Failed to set SFEN: {e:?}"));
    }

    // 王手中の局面の処理
    if pos.in_check() {
        if opts.skip_in_check {
            return ProcessResult::Skip;
        }
        // 王手中はqsearchをスキップして元のレコードを返す
        return ProcessResult::Ok(*record);
    }

    // 元の手番を記録
    let original_stm = pos.side_to_move();

    // qsearch_with_pvを実行
    let result = qsearch_with_pv(
        &mut pos,
        evaluator,
        QSEARCH_ALPHA_INIT,
        QSEARCH_BETA_INIT,
        0,
        opts.max_ply,
    );

    // 結果をPackedSfenValueに変換（Material評価版はrescore非対応）
    finalize_result(&mut pos, &psv, result, original_stm, opts, None)
}

/// 1レコードを処理（NNUE評価版、差分更新）
fn process_record_nnue(
    record: &[u8; PackedSfenValue::SIZE],
    stacks: &mut NnueStacks,
    opts: ProcessOptions,
) -> ProcessResult {
    // PackedSfenValueを読み込み
    let psv = match PackedSfenValue::from_bytes(record) {
        Some(p) => p,
        None => {
            return ProcessResult::Error(anyhow::anyhow!("Failed to parse PackedSfenValue"));
        }
    };

    // PackedSfen → SFEN → Position
    let sfen = match unpack_sfen(&psv.sfen) {
        Ok(s) => s,
        Err(e) => {
            return ProcessResult::Error(anyhow::anyhow!("Failed to unpack SFEN: {e}"));
        }
    };

    let mut pos = Position::new();
    if let Err(e) = pos.set_sfen(&sfen) {
        return ProcessResult::Error(anyhow::anyhow!("Failed to set SFEN: {e:?}"));
    }

    // 王手中の局面の処理
    if pos.in_check() {
        if opts.skip_in_check {
            return ProcessResult::Skip;
        }
        // 王手中はqsearchをスキップして元のレコードを返す
        return ProcessResult::Ok(*record);
    }

    // 元の手番を記録
    let original_stm = pos.side_to_move();

    // qsearch_with_pv_nnueを実行（差分更新版）
    let result = qsearch_with_pv_nnue(
        &mut pos,
        stacks,
        QSEARCH_ALPHA_INIT,
        QSEARCH_BETA_INIT,
        0,
        opts.max_ply,
    );

    // 結果をPackedSfenValueに変換（rescore対応）
    finalize_result(&mut pos, &psv, result, original_stm, opts, Some(stacks))
}

/// qsearch結果をPackedSfenValueに変換
///
/// # Arguments
/// * `pos` - qsearch実行後の局面（まだPV進行していない）
/// * `psv` - 元のPackedSfenValue
/// * `result` - qsearchの結果
/// * `original_stm` - 元の局面の手番
/// * `opts` - 処理オプション
/// * `stacks` - NNUE評価用スタック（rescore時に使用、NoneならMaterial評価版）
fn finalize_result(
    pos: &mut Position,
    psv: &PackedSfenValue,
    result: QsearchResult,
    original_stm: rshogi_core::types::Color,
    opts: ProcessOptions,
    stacks: Option<&mut NnueStacks>,
) -> ProcessResult {
    // PVに沿って局面を進める
    for mv in &result.pv {
        let gives_check = pos.gives_check(*mv);
        let _ = pos.do_move(*mv, gives_check);
    }

    // 手番が変わったかチェック
    let stm_changed = pos.side_to_move() != original_stm;

    // スコアの決定
    let new_score = if opts.rescore {
        // --rescore: NNUEで再評価（推奨）
        // leaf位置の局面をNNUEで評価し、局面とスコアの整合性を保証
        if let Some(stacks) = stacks {
            stacks.reset();
            let raw_score = stacks.evaluate(pos);
            // スコアをクリップ
            raw_score.clamp(-opts.score_clip as i32, opts.score_clip as i32) as i16
        } else {
            // Material評価版は--rescore非対応なので元スコアを使用
            if opts.fix_stm_sign && stm_changed {
                psv.score.saturating_neg()
            } else {
                psv.score
            }
        }
    } else {
        // 元スコアを使用（従来の動作）
        // 注意: これは局面とスコアの不整合を引き起こす可能性がある
        if opts.fix_stm_sign && stm_changed {
            psv.score.saturating_neg()
        } else {
            psv.score
        }
    };

    // game_resultの決定（手番が変わった場合は反転）
    let new_game_result = if opts.fix_stm_sign && stm_changed {
        let Some(reversed) = psv.game_result.checked_neg() else {
            return ProcessResult::Error(anyhow::anyhow!(
                "Invalid game result: {}",
                psv.game_result
            ));
        };
        reversed
    } else {
        psv.game_result
    };

    // 新しいPackedSfenValueを作成
    let new_sfen = pack_position(pos);

    // move16は0（無効値）に設定
    // 理由: PV末端局面に置換した後、元のmoveやqsearch結果のPVは
    // 置換後局面での合法手ではない。nnue-pytorchの--smart-fen-skipping
    // オプションはmove16を使ってisCapturingMove()を判定するため、
    // 非合法手が設定されていると未定義動作やスキップ判定の破綻を招く。
    let new_move16 = 0;

    // game_plyはPV長分を加算
    // 理由: PVで局面を進めた分だけ手数が増えている
    let new_game_ply = psv.game_ply.saturating_add(result.pv.len() as u16);

    let new_psv = PackedSfenValue {
        sfen: new_sfen,
        score: new_score,
        move16: new_move16,
        game_ply: new_game_ply,
        game_result: new_game_result,
        padding: psv.padding_after_move16_rewrite(),
    };

    ProcessResult::Ok(new_psv.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;
    use std::sync::Mutex;

    static PROCESS_FILE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn material_preprocessing_preserves_tree_sample_padding() {
        let opts = ProcessOptions {
            max_ply: 1,
            fix_stm_sign: true,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        };
        let mut pos = Position::new();
        pos.set_hirate();
        let mut input = PackedSfenValue {
            sfen: pack_position(&pos),
            score: 0,
            move16: 123,
            game_ply: 1,
            game_result: 0,
            padding: 3,
        };
        let ProcessResult::Ok(bytes) =
            process_record_material(&input.to_bytes(), &MaterialEvaluator, opts)
        else {
            panic!("expected a preprocessed record");
        };
        let output = PackedSfenValue::from_bytes(&bytes).unwrap();
        assert_eq!(output.move16, 0);
        assert_eq!(output.padding, 2);

        pos.set_sfen("4k4/9/9/9/4r4/9/9/9/4K4 b - 1").unwrap();
        assert!(pos.in_check());
        input.sfen = pack_position(&pos);
        let ProcessResult::Ok(bytes) =
            process_record_material(&input.to_bytes(), &MaterialEvaluator, opts)
        else {
            panic!("expected the original record");
        };
        assert_eq!(bytes, input.to_bytes());
    }

    fn test_cli(input: PathBuf, output: PathBuf, moved_mask: Option<PathBuf>) -> Cli {
        Cli {
            input,
            output: Some(output),
            moved_mask,
            moved_leaf: None,
            moved_leaf_index: None,
            max_ply: 16,
            threads: 1,
            nnue: None,
            fv_scale: 0,
            ls_bucket_mode: None,
            ls_progress_buckets: None,
            ls_progress_coeff: None,
            limit: 0,
            verbose: false,
            no_fix_stm_sign: false,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        }
    }

    #[test]
    fn moved_mask_byte_boundaries() {
        for (count, expected) in [
            (0, vec![]),
            (1, vec![1]),
            (7, vec![127]),
            (8, vec![255]),
            (9, vec![255, 1]),
        ] {
            let mut writer = BitmapWriter::new(Vec::new());
            for _ in 0..count {
                writer.push(true).unwrap();
            }
            assert_eq!(writer.finish().unwrap(), expected, "records={count}");
        }
    }

    #[test]
    fn newly_materialized_case_alias_preserves_existing_staging() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("CaseProbe");
        std::fs::write(&probe, []).unwrap();
        if !dir.path().join("caseprobe").exists() {
            return;
        }
        let input = dir.path().join("input.psv");
        let output = dir.path().join("MASK.TMP");
        let mask = dir.path().join("mask");
        let first = temporary_path(&output).unwrap();
        let second = temporary_path(&mask).unwrap();
        std::fs::write(&input, b"input").unwrap();
        std::fs::write(&first, b"previous staging").unwrap();
        let cli = test_cli(input.clone(), output.clone(), Some(mask));
        validate_all_output_paths(&cli).unwrap();
        let mut cleanup = TemporaryFiles::new();
        assert!(open_staging_files(&cli, &[&first, &second], &mut cleanup).is_err());
        drop(cleanup);
        assert_eq!(std::fs::read(first).unwrap(), b"previous staging");
        assert_eq!(std::fs::read(input).unwrap(), b"input");
        assert!(!output.exists());
    }

    #[test]
    fn newly_materialized_final_case_alias_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("CaseProbe"), []).unwrap();
        if !dir.path().join("caseprobe").exists() {
            return;
        }
        let input = dir.path().join("input.psv");
        let output = dir.path().join("Leaf.psv");
        let mask = dir.path().join("leaf.psv");
        std::fs::write(&input, b"input").unwrap();
        let cli = test_cli(input.clone(), output.clone(), Some(mask.clone()));
        validate_all_output_paths(&cli).unwrap();
        let first = temporary_path(&output).unwrap();
        let second = temporary_path(&mask).unwrap();
        let mut cleanup = TemporaryFiles::new();
        assert!(open_staging_files(&cli, &[&first, &second], &mut cleanup).is_err());
        drop(cleanup);
        assert_eq!(std::fs::read(input).unwrap(), b"input");
        assert!(!output.exists());
        assert!(!mask.exists());
    }

    #[test]
    fn staging_handle_rejection_preserves_existing_files() {
        for protect_final in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let input = dir.path().join("input.psv");
            let output = dir.path().join("output.psv");
            let mask = dir.path().join("mask.bits");
            let first = temporary_path(&output).unwrap();
            let second = temporary_path(&mask).unwrap();
            std::fs::write(&input, b"input").unwrap();
            std::fs::write(&output, b"final").unwrap();
            std::fs::write(&first, b"previous staging").unwrap();
            let protected = if protect_final { &output } else { &input };
            std::fs::hard_link(protected, &second).unwrap();
            let cli = test_cli(input.clone(), output.clone(), Some(mask));
            let mut cleanup = TemporaryFiles::new();
            assert!(open_staging_files(&cli, &[&first, &second], &mut cleanup).is_err());
            drop(cleanup);
            assert_eq!(std::fs::read(&first).unwrap(), b"previous staging");
            assert_eq!(std::fs::read(&input).unwrap(), b"input");
            assert_eq!(std::fs::read(&output).unwrap(), b"final");
            assert!(second.exists());
        }
    }

    #[test]
    fn staging_handles_reject_each_other_without_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let first = temporary_path(&output).unwrap();
        let second = dir.path().join("mask.tmp");
        std::fs::write(&input, b"input").unwrap();
        std::fs::write(&first, b"staging").unwrap();
        std::fs::hard_link(&first, &second).unwrap();
        let cli = test_cli(input, output, None);
        let mut cleanup = TemporaryFiles::new();
        assert!(open_staging_files(&cli, &[&first, &second], &mut cleanup).is_err());
        drop(cleanup);
        assert_eq!(std::fs::read(first).unwrap(), b"staging");
        assert_eq!(std::fs::read(second).unwrap(), b"staging");
    }

    #[test]
    fn publish_validation_rechecks_changed_resource_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let mask = dir.path().join("mask.bits");
        std::fs::write(&input, b"input").unwrap();
        let cli = test_cli(input.clone(), output, Some(mask.clone()));
        validate_all_output_paths(&cli).unwrap();
        std::fs::hard_link(&input, &mask).unwrap();
        assert!(validate_all_output_paths(&cli).is_err());
        assert_eq!(std::fs::read(input).unwrap(), b"input");
        assert_eq!(std::fs::read(mask).unwrap(), b"input");
    }

    #[test]
    fn moved_mask_is_lsb_first_and_clears_unused_bits() {
        let mut mask = BitmapWriter::new(Vec::new());
        for moved in [
            true, false, false, false, false, false, false, true, true, false,
        ] {
            mask.push(moved).unwrap();
        }

        let bytes = mask.finish().unwrap();
        assert_eq!(bytes, [0b1000_0001, 0b0000_0001]);
    }

    #[test]
    fn collect_results_uses_only_packed_sfen_and_drops_error_rows() {
        let unchanged = [0x11; PackedSfenValue::SIZE];
        let mut metadata_only = unchanged;
        metadata_only[32] = 0x22;
        let error_original = [0x66; PackedSfenValue::SIZE];
        let mut moved_original = [0x33; PackedSfenValue::SIZE];
        moved_original[32] = 0x44;
        let mut moved = moved_original;
        moved[31] = 0x55;
        // エラー行を moved 行より前に置き、bit が出力行番号へ詰まることを確認する
        let originals = [unchanged, error_original, moved_original];
        let results = [
            ProcessResult::Ok(metadata_only),
            ProcessResult::Error(anyhow::anyhow!("test error")),
            ProcessResult::Ok(moved),
        ];
        let mut writers = OutputWriters {
            psv: Some(Vec::new()),
            mask: Some(BitmapWriter::new(Vec::new())),
            leaf: None,
        };
        let counts = collect_results(&originals, &results, &mut writers, 0, false).unwrap();
        let output = writers.psv.unwrap();
        let mask = writers.mask.unwrap().finish().unwrap();

        assert_eq!(
            counts,
            ResultCounts {
                errors: 1,
                succeeded: 2,
                moved: 1,
                ..Default::default()
            }
        );
        // エラー行は出力にも mask にも現れない: 出力 2 行、moved は出力 row 1
        assert_eq!(mask, [0b0000_0010]);
        assert_eq!(output.len(), PackedSfenValue::SIZE * 2);
        assert_eq!(&output[..PackedSfenValue::SIZE], &metadata_only);
        assert_eq!(&output[PackedSfenValue::SIZE..], &moved);
    }

    #[test]
    fn generated_mask_passes_consumer_validate_mask_contract() {
        // 8 の倍数でない出力件数 (10 行) の mask が、consumer 側
        // (psv_select_by_mask / psv_scatter_by_mask) の契約検証をそのまま通ること。
        let dir = tempfile::tempdir().unwrap();
        let mask_path = dir.path().join("moved.bits");
        let mut mask = BitmapWriter::new(Vec::new());
        for i in 0..10 {
            mask.push(i % 3 == 0).unwrap();
        }
        std::fs::write(&mask_path, mask.finish().unwrap()).unwrap();
        tools::mask_io::validate_mask(&mask_path, 10).unwrap();
        // サイズ不一致 (7 件なら ceil(7/8)=1 byte のはず) は拒否される
        assert!(tools::mask_io::validate_mask(&mask_path, 7).is_err());
    }

    #[test]
    fn error_rows_are_dropped_identically_without_mask() {
        let ok_record = [0x11; PackedSfenValue::SIZE];
        let error_original = [0x66; PackedSfenValue::SIZE];
        let originals = [error_original, ok_record];
        let results = [
            ProcessResult::Error(anyhow::anyhow!("test error")),
            ProcessResult::Ok(ok_record),
        ];
        let mut writers = OutputWriters {
            psv: Some(Vec::new()),
            mask: None,
            leaf: None,
        };
        let counts = collect_results(&originals, &results, &mut writers, 0, false).unwrap();
        let output = writers.psv.unwrap();

        assert_eq!(
            counts,
            ResultCounts {
                errors: 1,
                succeeded: 1,
                moved: 0,
                ..Default::default()
            }
        );
        assert_eq!(output, ok_record);
    }

    #[test]
    fn skipped_rows_do_not_shift_output_mask_indices() {
        let skipped = [0x10; PackedSfenValue::SIZE];
        let moved_original = [0x20; PackedSfenValue::SIZE];
        let mut moved = moved_original;
        moved[0] = 0x21;
        let unchanged = [0x30; PackedSfenValue::SIZE];
        let originals = [skipped, moved_original, unchanged];
        let results = [
            ProcessResult::Skip,
            ProcessResult::Ok(moved),
            ProcessResult::Ok(unchanged),
        ];
        let mut writers = OutputWriters {
            psv: Some(Vec::new()),
            mask: Some(BitmapWriter::new(Vec::new())),
            leaf: None,
        };
        let counts = collect_results(&originals, &results, &mut writers, 0, false).unwrap();
        let output = writers.psv.unwrap();
        let mask = writers.mask.unwrap().finish().unwrap();

        assert_eq!(counts.skipped, 1);
        assert_eq!(counts.succeeded, 2);
        assert_eq!(mask, [0b0000_0001]);
        assert_eq!(output.len(), PackedSfenValue::SIZE * 2);
    }

    #[test]
    fn moved_mask_rejects_input_or_output_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        std::fs::write(&input, []).unwrap();
        let output = dir.path().join("output.psv");

        let input_collision = test_cli(input.clone(), output.clone(), Some(input.clone()));
        assert!(validate_all_output_paths(&input_collision).is_err());

        let output_collision = test_cli(input, output.clone(), Some(output));
        assert!(validate_all_output_paths(&output_collision).is_err());
    }

    #[test]
    fn nnue_model_path_is_rejected_as_write_target() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let nnue = dir.path().join("model.nnue");
        std::fs::write(&input, []).unwrap();
        std::fs::write(&nnue, [0u8]).unwrap();

        // 出力 / mask が NNUE モデルと同一実体なら拒否する。
        let mut mask_collision =
            test_cli(input.clone(), dir.path().join("output.psv"), Some(nnue.clone()));
        mask_collision.nnue = Some(nnue.clone());
        assert!(validate_all_output_paths(&mask_collision).is_err());

        let mut output_collision =
            test_cli(input.clone(), nnue.clone(), Some(dir.path().join("moved.bits")));
        output_collision.nnue = Some(nnue.clone());
        assert!(validate_all_output_paths(&output_collision).is_err());

        // progress 係数も同じ read-only resource として拒否する。
        let mut coeff_collision =
            test_cli(input.clone(), dir.path().join("output.psv"), Some(nnue.clone()));
        coeff_collision.ls_progress_coeff = Some(nnue.clone());
        assert!(validate_all_output_paths(&coeff_collision).is_err());

        // `.tmp` が NNUE モデル / 係数と同一実体でも拒否する (truncate / 終了時削除を防ぐ)。
        let output = dir.path().join("output.psv");
        let mask = dir.path().join("moved.bits");
        for set_resource in [
            (|cli: &mut Cli, p: PathBuf| cli.nnue = Some(p)) as fn(&mut Cli, PathBuf),
            |cli, p| cli.ls_progress_coeff = Some(p),
        ] {
            let mut cli = test_cli(input.clone(), output.clone(), Some(mask.clone()));
            let resource = temporary_path(&mask).unwrap();
            std::fs::write(&resource, [0u8]).unwrap();
            set_resource(&mut cli, resource);
            assert!(validate_all_output_paths(&cli).is_err());
        }
    }

    #[test]
    fn successful_processing_renames_both_temporary_files() {
        let _lock = PROCESS_FILE_TEST_LOCK.lock().unwrap();
        INTERRUPTED.store(false, Ordering::Release);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let moved_mask = dir.path().join("moved.bits");
        std::fs::write(&input, []).unwrap();
        std::fs::write(temporary_path(&output).unwrap(), b"old psv staging").unwrap();
        std::fs::write(temporary_path(&moved_mask).unwrap(), b"old mask staging").unwrap();
        let cli = test_cli(input, output.clone(), Some(moved_mask.clone()));
        let opts = ProcessOptions {
            max_ply: 16,
            fix_stm_sign: true,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        };

        process_file(&cli, 0, false, opts, &Job::disabled()).unwrap();

        assert!(std::fs::read(&output).unwrap().is_empty());
        assert!(std::fs::read(&moved_mask).unwrap().is_empty());
        assert!(!temporary_path(&output).unwrap().exists());
        assert!(!temporary_path(&moved_mask).unwrap().exists());
    }

    #[test]
    fn failed_processing_leaves_no_final_or_partial_files() {
        let _lock = PROCESS_FILE_TEST_LOCK.lock().unwrap();
        INTERRUPTED.store(false, Ordering::Release);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let moved_mask = dir.path().join("moved.bits");
        std::fs::write(&input, []).unwrap();
        std::fs::create_dir(temporary_path(&moved_mask).unwrap()).unwrap();
        let cli = test_cli(input, output.clone(), Some(moved_mask.clone()));
        let opts = ProcessOptions {
            max_ply: 16,
            fix_stm_sign: true,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        };

        assert!(process_file(&cli, 0, false, opts, &Job::disabled()).is_err());

        assert!(!output.exists());
        assert!(!moved_mask.exists());
        assert!(!temporary_path(&output).unwrap().exists());
    }

    #[test]
    fn stale_final_mask_is_removed_before_psv_publish() {
        let _lock = PROCESS_FILE_TEST_LOCK.lock().unwrap();
        INTERRUPTED.store(false, Ordering::Release);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let moved_mask = dir.path().join("moved.bits");
        std::fs::write(&input, []).unwrap();
        std::fs::write(&moved_mask, b"stale").unwrap();
        let opts = ProcessOptions {
            max_ply: 16,
            fix_stm_sign: true,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        };

        let cli = test_cli(input.clone(), output.clone(), Some(moved_mask.clone()));
        process_file(&cli, 0, false, opts, &Job::disabled()).unwrap();
        // 前回 run の mask は新しい mask で置き換わる (0 レコードなので空)。
        assert!(std::fs::read(&moved_mask).unwrap().is_empty());

        // 旧 mask を消せない場合は PSV を公開する前に失敗する
        // (新 PSV + 旧 mask の組を作らない)。
        std::fs::write(&output, b"previous psv").unwrap();
        std::fs::remove_file(&moved_mask).unwrap();
        std::fs::create_dir(&moved_mask).unwrap();
        let error = process_file(&cli, 0, false, opts, &Job::disabled()).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("Output path is not a regular file"), "{message}");
        assert_eq!(std::fs::read(&output).unwrap(), b"previous psv");
        assert!(!temporary_path(&output).unwrap().exists());
        assert!(!temporary_path(&moved_mask).unwrap().exists());
    }

    #[test]
    fn interruption_before_publish_removes_all_temporary_files() {
        let _lock = PROCESS_FILE_TEST_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let moved_mask = dir.path().join("moved.bits");
        std::fs::write(&input, []).unwrap();
        let mut cli = test_cli(input, output, Some(moved_mask));
        cli.moved_leaf = Some(dir.path().join("moved.psv"));
        cli.moved_leaf_index = Some(dir.path().join("moved.idx"));
        let opts = ProcessOptions {
            max_ply: 16,
            fix_stm_sign: true,
            rescore: false,
            skip_in_check: false,
            score_clip: 10000,
        };
        INTERRUPTED.store(true, Ordering::Release);

        let result = process_file(&cli, 0, false, opts, &Job::disabled());
        INTERRUPTED.store(false, Ordering::Release);

        // 何も公開しなかった run を成功 (exit 0) にすると、ラッパースクリプトが
        // 欠けた成果物のまま後段へ進んでしまう。
        assert!(result.is_err());
        for path in output_paths(&cli).into_iter().flatten() {
            assert!(!path.exists());
            assert!(!temporary_path(path).unwrap().exists());
        }
    }

    #[test]
    fn job_spec_covers_every_argument() {
        assert_eq!(job_cli::check_spec(Cli::command(), &JOB_SPEC), Vec::<String>::new());
    }

    #[test]
    fn describe_json_lists_every_argument() {
        let json = serde_json::to_value(job_cli::describe(Cli::command(), &JOB_SPEC)).unwrap();
        assert_eq!(json["tool"], "preprocess_psv");
        assert_eq!(json["capabilities"]["resume"]["mode"], "none");
        let args = json["command"]["args"].as_array().unwrap();
        assert_eq!(args.len(), JOB_SPEC.args.len() + 4);
        assert!(args.iter().all(|arg| arg["ui"]["gui"] != "blocked"));
    }

    fn validate_cli(argv: &[&str]) -> serde_json::Value {
        let cli =
            Cli::try_parse_from(std::iter::once("preprocess_psv").chain(argv.iter().copied()))
                .expect("parse");
        let mut validation = Validation::new();
        let prepared = validate(&cli, &mut validation)
            .and_then(|()| validate_model_args(&cli, &mut validation))
            .and_then(|()| inspect_input(&cli, &mut validation));
        serde_json::to_value(validation.into_report(prepared.as_ref().err())).expect("json")
    }

    #[test]
    fn job_fv_scale_requires_nnue() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        std::fs::write(&input, [0; 40]).unwrap();
        let report = validate_cli(&[
            "-i",
            input.to_str().unwrap(),
            "-o",
            "out.psv",
            "--fv-scale",
            "14",
        ]);
        assert_eq!(report["errors"][0]["args"], serde_json::json!(["fv_scale", "nnue"]));
    }

    #[test]
    fn declared_argument_relations_match_clap() {
        let parse = |argv: &[&str]| {
            Cli::try_parse_from(std::iter::once("preprocess_psv").chain(argv.iter().copied()))
        };
        assert!(parse(&["-i", "in.psv"]).is_err());
        assert!(parse(&["-i", "in.psv", "--moved-mask", "m.bits"]).is_ok());
        assert!(parse(&["-i", "in.psv", "-o", "o.psv", "--moved-leaf", "l.psv"]).is_err());
        assert!(parse(&["-i", "in.psv", "-o", "o.psv", "--moved-leaf-index", "l.idx"]).is_err());
        assert!(
            parse(&[
                "-i",
                "in.psv",
                "-o",
                "o.psv",
                "--moved-leaf",
                "l.psv",
                "--moved-leaf-index",
                "l.idx"
            ])
            .is_ok()
        );
        assert!(parse(&["-i", "in.psv", "--moved-mask", "m.bits", "--skip-in-check"]).is_err());
        assert!(parse(&["-i", "in.psv", "-o", "o.psv", "--skip-in-check"]).is_ok());
    }

    #[test]
    fn validation_reports_argument_errors_before_loading_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        std::fs::write(&input, vec![0u8; 2 * PackedSfenValue::SIZE + 3]).unwrap();
        let input_arg = input.to_str().unwrap();
        let output = dir.path().join("output.psv");
        let output_arg = output.to_str().unwrap();
        let mask = dir.path().join("moved.bits");
        let model = dir.path().join("model.nnue");
        std::fs::write(&model, b"not a model").unwrap();
        let model_arg = model.to_str().unwrap();

        let no_model = validate_cli(&["-i", input_arg, "-o", output_arg, "--rescore"]);
        assert_eq!(no_model["errors"][0]["code"], "missing");
        assert_eq!(no_model["errors"][0]["args"], serde_json::json!(["nnue", "rescore"]));

        let bad_mode = validate_cli(&[
            "-i",
            input_arg,
            "-o",
            output_arg,
            "--nnue",
            model_arg,
            "--ls-bucket-mode",
            "nosuchmode",
        ]);
        assert_eq!(bad_mode["errors"][0]["code"], "invalid_value");
        assert_eq!(bad_mode["errors"][0]["args"], serde_json::json!(["ls_bucket_mode"]));

        let trailing = validate_cli(&[
            "-i",
            input_arg,
            "--moved-mask",
            mask.to_str().unwrap(),
            "--nnue",
            model_arg,
        ]);
        assert_eq!(trailing["errors"][0]["code"], "invalid_value");
        assert_eq!(trailing["errors"][0]["args"], serde_json::json!(["input"]));

        let ok = validate_cli(&["-i", input_arg, "-o", output_arg, "--nnue", model_arg]);
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["plan"]["inputs"][0]["records"], 2);
        assert_eq!(ok["plan"]["outputs"][0]["on_existing"], "overwrite");
        assert_eq!(ok["warnings"][0]["code"], "trailing_bytes");
        assert_eq!(ok["deferred_checks"][0]["code"], "nnue_format");
        assert_eq!(ok["plan"]["inputs"].as_array().unwrap().len(), 2);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        std::fs::remove_file(&model).unwrap();

        let coeff = dir.path().join("progress.coeff");
        std::fs::write(&coeff, b"x").unwrap();
        let no_model = validate_cli(&[
            "-i",
            input_arg,
            "-o",
            output_arg,
            "--ls-progress-coeff",
            coeff.to_str().unwrap(),
            "--ls-bucket-mode",
            "nosuchmode",
        ]);
        assert_eq!(no_model["ok"], true, "{no_model}");
        let with_leaf = validate_cli(&[
            "-i",
            input_arg,
            "-o",
            output_arg,
            "--moved-mask",
            mask.to_str().unwrap(),
        ]);
        assert!(with_leaf["plan"]["estimated_output_bytes"].is_null());
    }

    #[test]
    fn run_checks_the_model_before_the_input_size() {
        let _lock = PROCESS_FILE_TEST_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        std::fs::write(&input, vec![0u8; PackedSfenValue::SIZE + 3]).unwrap();
        let model = dir.path().join("model.nnue");
        std::fs::write(&model, b"not a model").unwrap();
        let mask = dir.path().join("moved.bits");
        let cli = Cli::try_parse_from([
            "preprocess_psv",
            "-i",
            input.to_str().unwrap(),
            "--moved-mask",
            mask.to_str().unwrap(),
            "--nnue",
            model.to_str().unwrap(),
            "--ls-bucket-mode",
            "nosuchmode",
        ])
        .unwrap();
        validate(&cli, &mut Validation::new()).unwrap();
        let error = run(&cli, &Job::disabled()).unwrap_err();
        assert!(error.to_string().contains("Failed to load NNUE model"), "{error:#}");
    }

    #[test]
    fn model_and_coefficients_are_protected_as_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        std::fs::write(&input, []).unwrap();
        let model = dir.path().join("model.nnue");
        std::fs::write(&model, b"not a model").unwrap();
        let mut cli = test_cli(input, dir.path().join("output.psv"), None);
        cli.nnue = Some(model.clone());
        let mut validation = Validation::new();
        let prepared = validate(&cli, &mut validation);
        let job_args = JobArgs {
            job_status_file: Some(model.clone()),
            ..JobArgs::default()
        };
        assert!(
            job_cli::start_job(&JOB_SPEC, &job_args, Mode::Run, validation, &prepared).is_err()
        );
        assert_eq!(std::fs::read(&model).unwrap(), b"not a model");
    }

    #[test]
    fn job_files_on_staging_paths_are_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output.psv");
        let staging = temporary_path(&output).unwrap();
        // 入力が無くて引数の検査が失敗するときも、一時ファイルの名前には書かない。
        for input_exists in [true, false] {
            let input = dir.path().join("input.psv");
            if input_exists {
                std::fs::write(&input, []).unwrap();
            } else {
                std::fs::remove_file(&input).unwrap();
            }
            let cli = test_cli(input, output.clone(), None);
            for as_status in [true, false] {
                let job_args = JobArgs {
                    job_status_file: as_status.then(|| staging.clone()),
                    job_stop_file: (!as_status).then(|| staging.clone()),
                    ..JobArgs::default()
                };
                let mut validation = Validation::for_invocation(&job_args, Mode::Run);
                let prepared = validate(&cli, &mut validation);
                assert_eq!(prepared.is_ok(), input_exists);
                assert!(
                    job_cli::start_job(&JOB_SPEC, &job_args, Mode::Run, validation, &prepared)
                        .is_err()
                );
                assert!(!staging.exists());
            }
        }
    }
}
