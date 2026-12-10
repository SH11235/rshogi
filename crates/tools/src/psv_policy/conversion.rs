//! PSV 方策変換の共通 CLI 設定と HCPE3 の保存。

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use rshogi_dl::onnx::{ModelEvaluator, ModelOptions, OnnxConfig, TensorRtOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};

use super::{Condition, MoveSource, PolicyGame, PolicyLabeler, Route};
use crate::{
    common::io::path_entry_exists,
    hcpe3::{write_game_header, write_ply},
    king_zone::EnteredClass,
    packed_sfen::PackedSfenValue,
    psv_score::ScoreLabel,
};

const RECORD_SIZE: u64 = PackedSfenValue::SIZE as u64;
const BUFFER_SIZE: usize = 1 << 20;

/// PSV 方策ラベラーを使うコマンド間で共通のモデル指定。
#[derive(Args)]
pub struct ModelArgs {
    /// 条件に一致しない行を評価する ONNX モデル。
    #[arg(long)]
    pub model: Option<PathBuf>,
    /// 指定順に判定するルート (padding:0=MODEL または entered:none|one|both=MODEL)。
    #[arg(long, requires = "model", value_parser = parse_route, value_name = "CONDITION=MODEL")]
    route: Vec<Route>,
    /// 合法手の上位何手を保存するか。
    #[arg(long, requires = "model", default_value_t = 16)]
    top_k: usize,
    /// 方策 softmax の温度。
    #[arg(long, requires = "model", default_value_t = 1.0)]
    temperature: f64,
    /// 1 回の推論に渡す最大局面数。
    #[arg(long, requires = "model", default_value = "256")]
    batch_size: NonZeroUsize,
    /// モデル別にまとめて処理する入力行数。省略時は --batch-size の 4 倍。
    #[arg(long, requires = "model")]
    read_rows: Option<NonZeroUsize>,
    /// CUDA のデバイス番号。負値は CPU。
    #[arg(
        long,
        requires = "model",
        default_value_t = 0,
        allow_hyphen_values = true
    )]
    gpu_id: i32,
    #[arg(long, requires = "model")]
    tensorrt: bool,
    #[arg(long, requires = "tensorrt")]
    tensorrt_cache: Option<PathBuf>,
    /// CUDA EP のアリーナ上限 (MiB、モデルごと)。
    #[arg(long, requires = "model", value_parser = positive_mib)]
    cuda_arena_mib: Option<usize>,
    /// TensorRT ビルダーのワークスペース上限 (MiB)。
    #[arg(long, requires = "tensorrt", value_parser = positive_mib)]
    tensorrt_workspace_mib: Option<usize>,
}

fn positive_mib(value: &str) -> Result<usize, String> {
    value
        .parse::<NonZeroUsize>()
        .ok()
        .map(NonZeroUsize::get)
        .filter(|&mib| mib <= usize::MAX >> 20)
        .ok_or_else(|| "上限には正の MiB 数を指定してください".into())
}

/// モデル、ルートとバッチ幅を確定した方策ラベラー。
pub struct Labeling {
    settings: Value,
    routes: Vec<Route>,
    /// モデル別に振り分ける前にまとめて読む行数。
    pub read_rows: usize,
    /// モデル別の推論と候補手の生成。
    pub labeler: PolicyLabeler,
}

impl ModelArgs {
    /// モデルを一度ずつ読み込む。オンライン変換では既定で GPU 作業領域を制限する。
    pub fn load(&self, online: bool, hash_models: bool) -> Result<Labeling> {
        ensure!(!self.tensorrt || self.gpu_id >= 0, "TensorRT には --gpu-id 0 以上が必要です");
        ensure!(
            self.cuda_arena_mib.is_none() || self.gpu_id >= 0,
            "--cuda-arena-mib には --gpu-id 0 以上が必要です"
        );
        let default_model = canonical_model(self.model.as_deref().context("--model が必要です")?)?;
        let routes = self
            .route
            .iter()
            .map(|route| {
                Ok(Route {
                    condition: route.condition,
                    model: canonical_model(&route.model)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let batch_size = self.batch_size.get();
        let read_rows =
            self.read_rows.map_or_else(|| batch_size.saturating_mul(4), NonZeroUsize::get);
        let cuda_arena_mib = self.cuda_arena_mib.or((online && self.gpu_id >= 0).then_some(1024));
        let tensorrt_workspace_mib =
            self.tensorrt_workspace_mib.or((online && self.tensorrt).then_some(512));
        let options = ModelOptions {
            cuda_arena_bytes: cuda_arena_mib.map(|mib| mib << 20),
            tensorrt_workspace_bytes: tensorrt_workspace_mib.map(|mib| mib << 20),
            ..Default::default()
        };
        let mut models = Vec::new();
        let labeler = PolicyLabeler::new(
            &default_model,
            &routes,
            batch_size,
            self.top_k,
            self.temperature,
            |path| {
                if hash_models {
                    let mut hash = Sha256::new();
                    io::copy(&mut File::open(path)?, &mut hash)?;
                    models.push(json!({"path": path, "sha256": format!("{:x}", hash.finalize())}));
                }
                ModelEvaluator::with_options(&model_config(self, path), &options)
            },
        )?;
        let settings = json!({
            "models": models,
            "default_model": default_model,
            "top_k": self.top_k,
            "temperature": self.temperature,
        });
        Ok(Labeling {
            settings,
            routes,
            read_rows,
            labeler,
        })
    }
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

/// PSV ファイルを検査し、指定行へ移動する。
pub fn open_psv(path: &Path, start_row: u64) -> Result<(BufReader<File>, u64)> {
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

/// PSV を 1 行読み、失敗時にファイルと行番号を返す。
pub fn read_row(input: &mut impl Read, row: u64, path: &Path) -> Result<PackedSfenValue> {
    let mut bytes = [0; PackedSfenValue::SIZE];
    input
        .read_exact(&mut bytes)
        .with_context(|| format!("{}: PSV 行 {row}", path.display()))?;
    PackedSfenValue::from_bytes(&bytes)
        .ok_or_else(|| anyhow!("{}: 不正な PSV 行 {row}", path.display()))
}

fn model_config(args: &ModelArgs, path: &Path) -> OnnxConfig {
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

/// 指定した PSV の範囲を一時ファイルへ書き、完了時に公開する。
pub struct Archive {
    output: PathBuf,
    metadata_path: PathBuf,
    writer: BufWriter<NamedTempFile>,
    move_sources: [u64; 3],
}

impl Archive {
    /// 上書きを防ぎ、出力先と同じディレクトリに一時ファイルを作る。
    pub fn new(output: &Path) -> Result<Self> {
        ensure!(
            output.extension().is_some_and(|ext| ext == "hcpe3"),
            "出力ファイルの拡張子は .hcpe3 を指定してください"
        );
        let metadata_path = output.with_extension("hcpe3.json");
        for path in [output, &metadata_path] {
            ensure!(!path_entry_exists(path)?, "出力先はすでに存在します: {}", path.display());
        }
        let archive = partial_file(output)?;
        Ok(Self {
            output: output.into(),
            metadata_path,
            writer: BufWriter::with_capacity(BUFFER_SIZE, archive),
            move_sources: [0; 3],
        })
    }

    /// ラベラーが生成した 1 手の対局を保存する。
    pub fn write(&mut self, game: &PolicyGame) -> Result<()> {
        write_game_header(&mut self.writer, &game.header)?;
        write_ply(&mut self.writer, game.move16, game.eval, &game.candidates)?;
        self.move_sources[match game.move_source {
            MoveSource::Psv => 0,
            MoveSource::MovesPsv => 1,
            MoveSource::PolicyTop1 => 2,
        }] += 1;
        Ok(())
    }

    /// 処理を完了した入力範囲を記録して出力を公開する。
    pub fn finish(
        self,
        labeling: Labeling,
        source: &ArchiveSource<'_>,
        processed: u64,
    ) -> Result<(u64, u64)> {
        let archive = self.writer.into_inner().context("HCPE3 の一時ファイルを書き込めません")?;
        archive.as_file().sync_all().context("HCPE3 の一時ファイルを同期できません")?;
        let written = self.move_sources.iter().sum::<u64>();
        let skipped = processed - written;
        let (default_rows, route_counts) = labeling.labeler.counts();
        let routes: Vec<_> = labeling.routes.iter().zip(route_counts)
            .map(|(route, rows)| json!({"condition": route.condition, "model": route.model, "rows": rows}))
            .collect();
        let mut info = labeling.settings;
        info["default_rows"] = json!(default_rows);
        info["routes"] = json!(routes);
        info["score_label"] = json!(source.score_label);
        info["source_psv"] = json!({"path": source.path, "size": source.size});
        info["moves_psv"] = json!(source.moves_psv);
        info["start_row"] = json!(source.start_row);
        info["rows"] = json!(written);
        info["skipped_no_legal_moves"] = json!(skipped);
        info["move_sources"] = json!({
            "psv": self.move_sources[0],
            "moves_psv": self.move_sources[1],
            "policy_top1": self.move_sources[2],
        });
        let mut metadata = partial_file(&self.metadata_path)?;
        serde_json::to_writer_pretty(&mut metadata, &info)?;
        writeln!(metadata)?;
        metadata
            .as_file()
            .sync_all()
            .context("メタデータの一時ファイルを同期できません")?;

        // HCPE3 の最終名を公開する時点で、対応するメタデータも読めるようにする。
        metadata
            .persist_noclobber(&self.metadata_path)
            .with_context(|| format!("公開: {}", self.metadata_path.display()))?;
        if let Err(error) = archive.persist_noclobber(&self.output) {
            fs::remove_file(&self.metadata_path).with_context(|| {
                format!("{} の公開失敗後にメタデータを削除: {error}", self.output.display())
            })?;
            return Err(error).with_context(|| format!("公開: {}", self.output.display()));
        }
        Ok((written, skipped))
    }
}

/// 出力 HCPE3 のメタデータに記録する入力範囲。
pub struct ArchiveSource<'a> {
    /// 元の PSV ファイル。
    pub path: &'a Path,
    /// 元ファイルのサイズ (バイト)。
    pub size: u64,
    /// 実着手を補う通常 PSV。
    pub moves_psv: Option<&'a Path>,
    /// 範囲の先頭 (0 始まり)。
    pub start_row: u64,
    /// 採用した評価値の列。
    pub score_label: ScoreLabel,
}

fn partial_file(output: &Path) -> Result<NamedTempFile> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut prefix = output.file_name().context("出力ファイル名がありません")?.to_os_string();
    prefix.push(".partial-");
    Ok(Builder::new().prefix(&prefix).tempfile_in(parent)?)
}
