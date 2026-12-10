use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Parser;
use rshogi_core::position::Position;
use rshogi_dl::onnx::{ModelEvaluator, OnnxConfig, TensorRtOptions};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tools::{
    common::io::path_entry_exists,
    hcpe3::{write_game_header, write_ply},
    king_zone::EnteredClass,
    packed_sfen::{PackedSfenValue, validate_psv_move16_format},
    psv_policy::{Condition, MoveSource, PolicyLabeler, Route, decode_row},
    psv_score::ScoreLabel,
};

const RECORD_SIZE: u64 = PackedSfenValue::SIZE as u64;
const BUFFER_SIZE: usize = 1 << 20;

#[derive(Parser)]
#[command(about = "PSV に ONNX の方策を付けて HCPE3 に変換する")]
struct Args {
    #[arg(long)]
    input: PathBuf,
    /// 出力先。拡張子は .hcpe3。
    #[arg(long)]
    output: PathBuf,
    /// 条件に一致しない行を評価する ONNX モデル。
    #[arg(long)]
    model: PathBuf,
    /// 指定順に判定するルート (padding:0=MODEL または entered:none|one|both=MODEL)。
    #[arg(long, value_parser = parse_route, value_name = "CONDITION=MODEL")]
    route: Vec<Route>,
    /// 合法手の上位何手を保存するか。
    #[arg(long, default_value_t = 16)]
    top_k: usize,
    /// 方策 softmax の温度。
    #[arg(long, default_value_t = 1.0)]
    temperature: f64,
    /// 入力形式と使用する評価値。
    #[arg(long, value_enum, default_value = "single")]
    score_label: ScoreLabel,
    /// dual-label PSV と同じ行順で実着手を含む通常 PSV (任意)。
    #[arg(long)]
    moves_psv: Option<PathBuf>,
    /// 1 回の推論に渡す最大局面数。
    #[arg(long, default_value = "256")]
    batch_size: NonZeroUsize,
    /// モデル別にまとめて処理する入力行数。省略時は --batch-size の 4 倍。
    #[arg(long)]
    read_rows: Option<NonZeroUsize>,
    /// CUDA のデバイス番号。負値は CPU。
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    gpu_id: i32,
    #[arg(long)]
    tensorrt: bool,
    #[arg(long, requires = "tensorrt")]
    tensorrt_cache: Option<PathBuf>,
    /// 読み始める行番号 (0 始まり)。
    #[arg(long, default_value_t = 0)]
    start_row: u64,
    /// 変換する最大行数。省略すると末尾まで。
    #[arg(long)]
    rows: Option<u64>,
}

fn parse_route(value: &str) -> Result<Route, String> {
    let (condition, model) = value
        .split_once('=')
        .filter(|(_, model)| !model.is_empty())
        .ok_or("ルートは CONDITION=MODEL の形式で指定してください")?;
    let condition = match condition {
        "entered:none" => Condition::Entered(EnteredClass::None),
        "entered:one" => Condition::Entered(EnteredClass::One),
        "entered:both" => Condition::Entered(EnteredClass::Both),
        name if name.starts_with("padding:") => {
            let byte = name["padding:".len()..]
                .parse::<u8>()
                .map_err(|_| "padding の値は 0〜255 の整数")?;
            Condition::Padding(byte)
        }
        _ => return Err("条件は padding:N または entered:none|one|both".into()),
    };
    Ok(Route {
        condition,
        model: PathBuf::from(model),
    })
}

fn canonical_model(path: &Path) -> Result<PathBuf> {
    let resolved = path.canonicalize().with_context(|| format!("モデル {}", path.display()))?;
    ensure!(resolved.is_file(), "モデルは通常ファイルで指定してください: {}", path.display());
    Ok(resolved)
}

fn open_psv(path: &Path, start_row: u64) -> Result<(BufReader<File>, u64)> {
    let mut file = File::open(path).with_context(|| format!("PSV {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "PSV は通常ファイルで指定してください: {}", path.display());
    let size = metadata.len();
    ensure!(
        size.is_multiple_of(RECORD_SIZE),
        "{}: PSV 行 {} が 40 バイト未満",
        path.display(),
        size / RECORD_SIZE
    );
    ensure!(
        start_row <= size / RECORD_SIZE,
        "{}: 開始行 {start_row} が PSV の末尾を超えています",
        path.display()
    );
    file.seek(SeekFrom::Start(start_row * RECORD_SIZE))?;
    Ok((BufReader::with_capacity(BUFFER_SIZE, file), size))
}

fn read_row(input: &mut impl Read, row: u64, path: &Path) -> Result<PackedSfenValue> {
    let mut bytes = [0; PackedSfenValue::SIZE];
    input
        .read_exact(&mut bytes)
        .with_context(|| format!("{}: PSV 行 {row}", path.display()))?;
    PackedSfenValue::from_bytes(&bytes)
        .ok_or_else(|| anyhow!("{}: 不正な PSV 行 {row}", path.display()))
}

fn model_config(args: &Args, path: &Path) -> OnnxConfig {
    OnnxConfig {
        model_path: path.to_owned(),
        gpu_id: args.gpu_id,
        batch_size: args.batch_size.get(),
        use_tensorrt: args.tensorrt,
        tensorrt_cache: args.tensorrt_cache.clone(),
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: TensorRtOptions {
            cache_per_configuration: args.tensorrt_cache.is_some(),
            ..Default::default()
        },
        intra_threads: 1,
        gpu_provider: Default::default(),
    }
}

fn run(args: &Args) -> Result<()> {
    ensure!(
        args.output.extension().is_some_and(|ext| ext == "hcpe3"),
        "出力ファイルの拡張子は .hcpe3 を指定してください"
    );
    ensure!(
        args.score_label.is_dual() || args.moves_psv.is_none(),
        "--moves-psv を指定できるのは dual-label の場合だけです"
    );
    ensure!(!args.tensorrt || args.gpu_id >= 0, "TensorRT には --gpu-id 0 以上が必要です");
    let mut metadata_name = args.output.as_os_str().to_os_string();
    metadata_name.push(".json");
    let metadata_path = PathBuf::from(metadata_name);
    for path in [&args.output, &metadata_path] {
        ensure!(!path_entry_exists(path)?, "出力先はすでに存在します: {}", path.display());
    }
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));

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

    let default_model = canonical_model(&args.model)?;
    let routes = args
        .route
        .iter()
        .map(|route| {
            Ok(Route {
                condition: route.condition,
                model: canonical_model(&route.model)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let batch_size = args.batch_size.get();
    let read_rows = args.read_rows.map_or_else(|| batch_size.saturating_mul(4), NonZeroUsize::get);
    let mut models = Vec::new();
    let mut labeler = PolicyLabeler::new(
        &default_model,
        &routes,
        batch_size,
        args.top_k,
        args.temperature,
        |path| {
            let mut hash = Sha256::new();
            io::copy(&mut File::open(path)?, &mut hash)?;
            models.push(json!({"path": path, "sha256": format!("{:x}", hash.finalize())}));
            ModelEvaluator::new(&model_config(args, path))
        },
    )?;
    let start = Instant::now();
    let mut last_report = start;
    let mut archive = NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::with_capacity(BUFFER_SIZE, archive.as_file_mut());
    let width = usize::try_from(row_count.min(read_rows as u64))?;
    let mut positions: Vec<_> = (0..width).map(|_| Position::new()).collect();
    let mut targets = Vec::with_capacity(width);
    let mut processed = 0;
    let (mut psv_moves, mut moves_psv_moves, mut policy_top1_moves) = (0u64, 0u64, 0u64);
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
        for game in labeler.label_batch(&positions[..count], &targets)?.flatten() {
            write_game_header(&mut writer, &game.header)?;
            write_ply(&mut writer, game.move16, game.eval, &game.candidates)?;
            match game.move_source {
                MoveSource::Psv => psv_moves += 1,
                MoveSource::MovesPsv => moves_psv_moves += 1,
                MoveSource::PolicyTop1 => policy_top1_moves += 1,
            }
        }
        processed += count as u64;
        if last_report.elapsed() >= Duration::from_secs(5) {
            report(start, processed, row_count);
            last_report = Instant::now();
        }
    }
    writer.flush()?;
    drop(writer);
    archive.as_file().sync_all().context("HCPE3 の一時ファイルを同期できません")?;

    let written = psv_moves + moves_psv_moves + policy_top1_moves;
    let skipped_no_legal_moves = processed - written;
    let (default_rows, route_counts) = labeler.counts();
    let route_metadata: Vec<_> = routes
        .iter()
        .zip(route_counts)
        .map(|(route, rows)| json!({"condition": route.condition, "model": route.model, "rows": rows}))
        .collect();
    let mut metadata = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(
        &mut metadata,
        &json!({
            "models": models,
            "default_model": default_model,
            "default_rows": default_rows,
            "routes": route_metadata,
            "top_k": args.top_k,
            "temperature": args.temperature,
            "score_label": args.score_label,
            "source_psv": {"path": args.input, "size": size},
            "moves_psv": args.moves_psv,
            "start_row": args.start_row,
            "rows": written,
            "skipped_no_legal_moves": skipped_no_legal_moves,
            "move_sources": {
                "psv": psv_moves,
                "moves_psv": moves_psv_moves,
                "policy_top1": policy_top1_moves,
            },
        }),
    )?;
    writeln!(metadata)?;
    metadata
        .as_file()
        .sync_all()
        .context("メタデータの一時ファイルを同期できません")?;

    // HCPE3 の最終名を公開する時点で、対応するメタデータも読めるようにする。
    metadata
        .persist_noclobber(&metadata_path)
        .with_context(|| format!("公開: {}", metadata_path.display()))?;
    if let Err(error) = archive.persist_noclobber(&args.output) {
        fs::remove_file(&metadata_path).with_context(|| {
            format!("{} の公開失敗後にメタデータを削除: {error}", args.output.display())
        })?;
        return Err(error).with_context(|| format!("公開: {}", args.output.display()));
    }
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
    run(&Args::parse())
}
