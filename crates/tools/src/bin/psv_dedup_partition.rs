/// PSV ファイルの局面重複削除ツール（ディスクパーティション方式）
///
/// 重複キー: 先頭 32 バイトの PackedSfen（`psv_dedup` と同じ方針）
/// 方式: 完全一致 (exact dedup)。偽陽性・偽陰性なし。
///
/// ## 仕組み
///
/// 1. **Phase 1 (partitioning)**: 入力を順次読み、PackedSfen の 64bit FNV-1a
///    ハッシュで `--partitions` 個の一時ファイルに振り分ける。`--reference`
///    指定時は参照ファイル群も同じハッシュで別サブディレクトリに振り分ける。
/// 2. **Phase 2 (deduplication)**: 各パーティションを 1 つずつ `HashSet<[u8;32]>`
///    にロードし、first-wins で出力ファイルへ追記する。参照パーティションが
///    あれば先に HashSet に入れ（出力はしない）、続けて入力パーティションを
///    照合して新規局面だけ出力する。`--shuffle-seed` 指定時は、各パーティションの
///    unique レコードを決定的に shuffle してから出力する。
///
/// ピークメモリは「全ユニーク局面」ではなく「最大パーティションのユニーク局面」に
/// 抑えられるため、`psv_dedup` では載らない規模でも exact dedup が可能。
/// 代償として、一時ディスクが入力と同等サイズ必要で、I/O は約 2 倍になる。
///
/// Usage:
///   cargo run --release --bin psv_dedup_partition -- \
///     --input-dir /path/to/dir \
///     --pattern "*.bin" \
///     --output /path/to/deduped.bin \
///     --temp-dir /path/to/tmp
///
///   # reference モード: 既存 dedup 済みファイルとの差分だけ抽出
///   cargo run --release --bin psv_dedup_partition -- \
///     --reference existing_deduped.bin \
///     --input new_data.bin \
///     --output unique_new.bin \
///     --temp-dir /path/to/tmp
///
///   # reference にある局面の行も別ファイルに出す (入力を reference の有無で 2 つに分ける)
///   cargo run --release --bin psv_dedup_partition -- \
///     --reference keys.bin \
///     --input data.bin \
///     --output not_in_keys.bin \
///     --matched-output in_keys.bin \
///     --temp-dir /path/to/tmp
///
///   # 既存の一時ファイルから Phase 2 のみ再実行
///   cargo run --release --bin psv_dedup_partition -- \
///     --output /path/to/deduped.bin \
///     --temp-dir /path/to/tmp \
///     --dedup-only
///
///   # Phase 1 (パーティション振り分け) だけを行い、入力ファイルを読み切るたびに
///   # ツール側で削除することで、入力サイズの 2 倍の空きを必要としない。
///   # glob は shell ではなくツール側で展開するため、クォートして渡す。
///   cargo run --release --bin psv_dedup_partition -- \
///     --partition-only --input "/data/*.bin" \
///     --temp-dir /path/to/tmp --partitions 1024 \
///     --delete-input-on-success
///   cargo run --release --bin psv_dedup_partition -- \
///     --dedup-only --output /path/to/deduped.bin --temp-dir /path/to/tmp
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

#[path = "psv_dedup_partition/recovery.rs"]
mod recovery;
use recovery::{Cleanup, Output, Progress};

use clap::Parser;
use tools::common::dedup::{
    PSV_SIZE, SFEN_SIZE, check_output_not_in_inputs, collect_input_paths, format_gib,
    get_disk_available, hash_packed_sfen, same_filesystem, sum_file_sizes,
};
use tools::common::memory::available_memory_bytes;

const INPUT_SUBDIR: &str = "input";
const REF_SUBDIR: &str = "ref";
const PARTITION_BUFFER_BUDGET_KB: usize = 1024 * 1024;
const MIN_PARTITION_BUFFER_KB: usize = 64;
const MAX_PARTITION_BUFFER_KB: usize = 16 * 1024;
const AUTO_BUFFER_AVAILABLE_MEMORY_DIVISOR: u64 = 2;

#[derive(Parser, Debug)]
#[command(
    name = "psv_dedup_partition",
    about = "ディスクパーティションによる exact PSV 重複除去 (低メモリ)"
)]
struct Args {
    /// 参照ファイル（カンマ区切り）。HashSet に登録するが出力しない。
    /// 既存 dedup 済みファイルとの差分だけ出力したいときに使う。
    #[arg(long)]
    reference: Option<String>,

    /// 入力 PSV ファイル、ディレクトリ、glob（カンマ区切りで複数可）。--input-dir と排他。
    /// glob は shell で展開させず、"/data/*.bin" のようにクォートして渡す。
    #[arg(long)]
    input: Option<String>,

    /// 入力ディレクトリ。--pattern と組み合わせ。--input と排他
    #[arg(long)]
    input_dir: Option<PathBuf>,

    /// --input-dir 使用時の glob パターン
    #[arg(long, default_value = "*.bin")]
    pattern: String,

    /// 出力ファイルパス。`--partition-only` 時は不要。それ以外は必須。
    #[arg(long)]
    output: Option<PathBuf>,

    /// 一時ディレクトリ（パーティションファイルの置き場）
    #[arg(long, default_value = "./psv_dedup_partition_tmp")]
    temp_dir: PathBuf,

    /// パーティション数。多いほど Phase 2 の 1 パーティションあたりメモリが減るが、
    /// file descriptor が増える。Phase 1 の自動バッファは合計最大 1 GiB。
    #[arg(long, default_value = "1024")]
    partitions: usize,

    /// Phase 1 でパーティションごとに確保する BufWriter のバッファサイズ (KiB)。
    /// 省略時は合計最大 1 GiB（利用可能メモリの 50% 以下）を partitions で割り、
    /// 64 KiB〜16 MiB に収める。既定の 1024 partitions では合計 64 MiB が下限。
    #[arg(long)]
    partition_buffer_kb: Option<usize>,

    /// 処理する入力レコードの最大件数（0 = 全件、試走向け）。
    /// 参照ファイルは常に全件読み込まれる。
    #[arg(long, default_value = "0")]
    max_positions: u64,

    /// Phase 1 (パーティション振り分け) をスキップして既存の一時ファイルから
    /// Phase 2 (重複削除) のみ実行する。temp_dir/ref/ が存在すれば自動で
    /// reference モードになる。`--partition-only` と排他。
    #[arg(long)]
    dedup_only: bool,

    /// 途中で止まった Phase 2 の確定済み出力を検査し、未確定の末尾を取り除いて続ける。
    #[arg(long, requires = "dedup_only", conflicts_with = "keep_temp")]
    resume: bool,

    /// Phase 2 をスキップし、Phase 1 (パーティション振り分け) のみを実行する。
    /// 既存の partition ファイルがあれば追記モードで書き込むため、入力ファイルを
    /// 1 つずつ振り分け→元ファイル削除を繰り返すことで、入力と同サイズの一時領域を
    /// 一度に確保せずに済む。最後に `--dedup-only` で Phase 2 を実行すること。
    /// `--keep-temp` は暗黙で有効になり、`--output` は不要。`--dedup-only` と排他。
    #[arg(long)]
    partition_only: bool,

    /// `--partition-only` で各入力ファイルを読み切り、partition 書き込みの flush に
    /// 成功した後、その入力ファイルを削除する。数 TB 級のデータで入力と同サイズの
    /// 追加空きを確保できない場合に使う。`--max-positions` とは併用不可。
    #[arg(long)]
    delete_input_on_success: bool,

    /// 完了後も一時ディレクトリを削除しない
    #[arg(long)]
    keep_temp: bool,

    /// Phase 2 で first-wins の unique レコードをパーティション内 shuffle してから
    /// 出力する seed。`--partition-only` とは併用不可。
    #[arg(long)]
    shuffle_seed: Option<u64>,

    /// reference にある局面の入力レコードを捨てずにこのファイルへ出す。
    /// `--output` には reference に無い局面、ここには reference にある局面が入る
    /// (どちらも入力の中の重複は first-wins で 1 行)。reference の行そのものは出さない。
    /// `--reference` (または `--dedup-only` で temp の ref/) が必要。`--shuffle-seed` は両方に効く。
    #[arg(long)]
    matched_output: Option<PathBuf>,

    /// メモリ/ディスクの事前見積りチェックをスキップして強制実行する。
    /// swap 多用・途中失敗のリスクを許容する場合のみ使う。
    #[arg(long)]
    force: bool,
}

/// `HashSet<[u8; SFEN_SIZE]>` 1 エントリあたりの推定メモリ使用量（バイト）。
/// hashbrown の RawTable は key(32B) + 制御バイト(1B) + load factor 7/8 + ヘッダ等を
/// 含めて実測で 40-48B 前後だが、余裕を見て 56B をカウントする。
const HASHSET_ENTRY_BYTES: u64 = 56;

/// ハッシュ分布のばらつきによる最大パーティションの余剰係数。
const HASH_VARIANCE_FACTOR: f64 = 1.2;

/// ディスクチェックの安全マージン (5%)。
const DISK_SAFETY_FACTOR: f64 = 1.05;

/// メモリ不足判定のしきい値（利用可能メモリの 80%）。
const MEM_THRESHOLD_FACTOR: f64 = 0.8;

fn resolve_partition_buffer_kb(
    requested_kb: Option<usize>,
    num_partitions: usize,
    available_memory: Option<u64>,
) -> usize {
    requested_kb.unwrap_or_else(|| {
        let memory_budget_kb = available_memory
            .map(|bytes| {
                usize::try_from(bytes / AUTO_BUFFER_AVAILABLE_MEMORY_DIVISOR / 1024)
                    .unwrap_or(usize::MAX)
            })
            .unwrap_or(PARTITION_BUFFER_BUDGET_KB);
        let budget_kb = PARTITION_BUFFER_BUDGET_KB.min(memory_budget_kb);
        (budget_kb / num_partitions).clamp(MIN_PARTITION_BUFFER_KB, MAX_PARTITION_BUFFER_KB)
    })
}

struct ResourceEstimate {
    total_records: u64,
    /// Phase 1 が一時ディレクトリに書き出すバイト数 (= ref + input)
    phase1_temp_bytes: u64,
    /// 出力の上限バイト数。reference モードでは input 側だけが出力対象。
    output_upper_bound_bytes: u64,
    /// same filesystem 上で Phase 2 に一時的に必要になる追加空き容量の見積り。
    /// `--keep-temp` なしでは「現在処理中の最大 input partition ぶん」、
    /// `--keep-temp` ありでは使わない。
    phase2_peak_partition_input_bytes: u64,
    phase1_memory_bytes: u64,
    phase2_peak_memory_bytes: u64,
    phase2_shuffle_buffer_bytes: u64,
}

fn estimate_resources(
    ref_size_bytes: u64,
    input_size_bytes: u64,
    num_partitions: usize,
    partition_buffer_bytes: usize,
    shuffle: bool,
) -> ResourceEstimate {
    let total_bytes = ref_size_bytes + input_size_bytes;
    let total_records = total_bytes / PSV_SIZE as u64;
    let avg_records_per_partition = total_records as f64 / num_partitions.max(1) as f64;
    let peak_records_per_partition =
        (avg_records_per_partition * HASH_VARIANCE_FACTOR).ceil() as u64;
    let phase2_hashset_mem = peak_records_per_partition.saturating_mul(HASHSET_ENTRY_BYTES);
    let phase1_mem = (num_partitions as u64).saturating_mul(partition_buffer_bytes as u64);
    let input_records = input_size_bytes / PSV_SIZE as u64;
    let avg_input_records_per_partition = input_records as f64 / num_partitions.max(1) as f64;
    let peak_input_records_per_partition =
        (avg_input_records_per_partition * HASH_VARIANCE_FACTOR).ceil() as u64;
    let phase2_peak_partition_input_bytes =
        peak_input_records_per_partition.saturating_mul(PSV_SIZE as u64);
    let phase2_shuffle_buffer_bytes = if shuffle {
        phase2_peak_partition_input_bytes
    } else {
        0
    };
    let phase2_peak_mem = phase2_hashset_mem.saturating_add(phase2_shuffle_buffer_bytes);

    ResourceEstimate {
        total_records,
        phase1_temp_bytes: total_bytes,
        output_upper_bound_bytes: input_size_bytes,
        phase2_peak_partition_input_bytes,
        phase1_memory_bytes: phase1_mem,
        phase2_peak_memory_bytes: phase2_peak_mem,
        phase2_shuffle_buffer_bytes,
    }
}

fn same_fs_output_headroom_bytes(estimate: &ResourceEstimate, keep_temp: bool) -> u64 {
    if keep_temp {
        estimate.output_upper_bound_bytes
    } else {
        estimate.phase2_peak_partition_input_bytes
    }
}

fn output_disk_required_bytes(
    estimate: &ResourceEstimate,
    same_fs: bool,
    phase1_skipped: bool,
    keep_temp: bool,
) -> u64 {
    if same_fs {
        let same_fs_headroom =
            (same_fs_output_headroom_bytes(estimate, keep_temp) as f64 * DISK_SAFETY_FACTOR) as u64;
        if phase1_skipped {
            same_fs_headroom
        } else {
            ((estimate.phase1_temp_bytes as f64 * DISK_SAFETY_FACTOR) as u64)
                .saturating_add(same_fs_headroom)
        }
    } else {
        (estimate.output_upper_bound_bytes as f64 * DISK_SAFETY_FACTOR) as u64
    }
}

/// 不足チェック結果を INFO 出力し、不足時は Err（`force` なら Warning）。
///
/// `output_path` が `None` の場合（`--partition-only` モード）は出力ディスクチェックを
/// 全てスキップする。Phase 2 を実行しないため、出力先の空き容量は問題にならない。
fn preflight_check(
    estimate: &ResourceEstimate,
    temp_dir: &Path,
    output_path: Option<&Path>,
    phase1_skipped: bool,
    keep_temp: bool,
    force: bool,
    available_memory: Option<u64>,
) -> io::Result<()> {
    preflight_check_with_available_memory(
        estimate,
        temp_dir,
        output_path,
        phase1_skipped,
        keep_temp,
        force,
        available_memory,
    )
}

fn preflight_check_with_available_memory(
    estimate: &ResourceEstimate,
    temp_dir: &Path,
    output_path: Option<&Path>,
    phase1_skipped: bool,
    keep_temp: bool,
    force: bool,
    available_memory: Option<u64>,
) -> io::Result<()> {
    eprintln!("=== Resource Estimate ===");
    eprintln!(
        "Total input records:  {} ({} bytes / {})",
        estimate.total_records, estimate.phase1_temp_bytes, PSV_SIZE
    );
    if !phase1_skipped {
        eprintln!(
            "Phase 1 temp disk:    {} (cleaned up on success)",
            format_gib(estimate.phase1_temp_bytes),
        );
        eprintln!(
            "Phase 1 memory:       {} (fixed: partitions × buffer)",
            format_gib(estimate.phase1_memory_bytes),
        );
    }
    if estimate.phase2_shuffle_buffer_bytes == 0 {
        eprintln!(
            "Phase 2 peak memory:  {} (HashSet of largest partition, ~{:.2}x variance)",
            format_gib(estimate.phase2_peak_memory_bytes),
            HASH_VARIANCE_FACTOR,
        );
    } else {
        eprintln!(
            "Phase 2 peak memory:  {} (HashSet + shuffle buffer {}, ~{:.2}x variance)",
            format_gib(estimate.phase2_peak_memory_bytes),
            format_gib(estimate.phase2_shuffle_buffer_bytes),
            HASH_VARIANCE_FACTOR,
        );
    }

    let peak_mem = if phase1_skipped {
        estimate.phase2_peak_memory_bytes
    } else {
        estimate.phase1_memory_bytes.max(estimate.phase2_peak_memory_bytes)
    };

    // --- メモリチェック ---
    if let Some(avail) = available_memory {
        let threshold = (avail as f64 * MEM_THRESHOLD_FACTOR) as u64;
        eprintln!(
            "Memory available:     {} (threshold {:.0}% = {})",
            format_gib(avail),
            MEM_THRESHOLD_FACTOR * 100.0,
            format_gib(threshold),
        );
        if peak_mem > threshold {
            let msg = format!(
                "メモリ不足: 推定ピーク {} が threshold {} を超えます。\n\
                 対処法:\n\
                 - Phase 1 memory が支配的なら --partition-buffer-kb を小さくする\n\
                 - Phase 2 memory が支配的なら --partitions を大きくする\n\
                 - --force で強制続行（swap 使用の可能性）",
                format_gib(peak_mem),
                format_gib(threshold),
            );
            if force {
                eprintln!("Warning (--force): {msg}");
            } else {
                return Err(io::Error::other(msg));
            }
        }
    } else if force {
        eprintln!(
            "Warning (--force): 利用可能メモリを取得できないため、メモリチェックをスキップします"
        );
    } else {
        return Err(io::Error::other(
            "利用可能メモリを取得できません。安全のため処理を停止します。\n\
             続行する場合は --force を指定してください",
        ));
    }

    // --- ディスクチェック ---
    // 置き場がまだ無いときは最も近い既存の祖先で調べる (--matched-output の同居判定と同じ基準)
    let output_parent = output_path.map(nearest_existing_ancestor);

    if !phase1_skipped {
        let temp_required = (estimate.phase1_temp_bytes as f64 * DISK_SAFETY_FACTOR) as u64;
        if let Some(avail) = get_disk_available(temp_dir) {
            eprintln!("Temp disk available:  {} ({})", format_gib(avail), temp_dir.display());
            if temp_required > avail {
                let msg = format!(
                    "一時ディスク不足: 約 {} 必要ですが {} しか空きがありません ({})。\n\
                     対処法:\n\
                     - --temp-dir で容量のあるファイルシステムを指定\n\
                     - --force で強制続行",
                    format_gib(temp_required),
                    format_gib(avail),
                    temp_dir.display(),
                );
                if force {
                    eprintln!("Warning (--force): {msg}");
                } else {
                    return Err(io::Error::other(msg));
                }
            }
        }
    }

    // 出力ディスクチェック（--partition-only 時はスキップ）
    if let Some(output_parent) = output_parent.as_deref() {
        let same_fs = same_filesystem(temp_dir, output_parent);
        // 出力上限は input 側のみ（reference は出力対象外なので除外する）
        let output_required =
            (estimate.output_upper_bound_bytes as f64 * DISK_SAFETY_FACTOR) as u64;
        if let Some(avail) = get_disk_available(output_parent) {
            if same_fs == Some(true) {
                let same_fs_headroom = (same_fs_output_headroom_bytes(estimate, keep_temp) as f64
                    * DISK_SAFETY_FACTOR) as u64;
                eprintln!(
                    "Output disk:          same filesystem as temp ({}). Phase 2 では temp を削除しながら \
                     出力するため、追加で必要な空き容量は最悪 {}{}。",
                    output_parent.display(),
                    format_gib(same_fs_headroom),
                    if keep_temp {
                        "（--keep-temp のため output 全量ぶん）"
                    } else {
                        "（処理中の最大 input partition 想定）"
                    }
                );
                let same_fs_required =
                    output_disk_required_bytes(estimate, true, phase1_skipped, keep_temp);
                if same_fs_required > avail {
                    let msg = if phase1_skipped {
                        format!(
                            "出力ディスク不足: same filesystem 上で Phase 2 に追加 headroom {} 必要ですが \
                             {} しか空きがありません ({})。\n\
                             対処法:\n\
                             - temp/output を別ファイルシステムに分ける\n\
                             - 一時ファイルを整理してから --dedup-only を再実行\n\
                             - --force で強制続行",
                            format_gib(same_fs_headroom),
                            format_gib(avail),
                            output_parent.display(),
                        )
                    } else {
                        format!(
                            "ディスク不足: same filesystem 上で Phase 1 temp {} と Phase 2 headroom {} の合計が \
                             必要ですが {} しか空きがありません ({})。\n\
                             対処法:\n\
                             - temp/output を別ファイルシステムに分ける\n\
                             - --partitions を増やして最大 partition を小さくする\n\
                             - --force で強制続行",
                            format_gib(
                                (estimate.phase1_temp_bytes as f64 * DISK_SAFETY_FACTOR) as u64
                            ),
                            format_gib(same_fs_headroom),
                            format_gib(avail),
                            output_parent.display(),
                        )
                    };
                    if force {
                        eprintln!("Warning (--force): {msg}");
                    } else {
                        return Err(io::Error::other(msg));
                    }
                }
            } else {
                eprintln!(
                    "Output disk available:{} ({}, 出力上限 {})",
                    format_gib(avail),
                    output_parent.display(),
                    format_gib(output_required),
                );
                if output_required > avail {
                    let msg = format!(
                        "出力ディスク不足: 上限 {} 必要ですが {} しか空きがありません ({})。\n\
                         対処法:\n\
                         - 別ファイルシステムの --output を指定\n\
                         - --force で強制続行",
                        format_gib(output_required),
                        format_gib(avail),
                        output_parent.display(),
                    );
                    if force {
                        eprintln!("Warning (--force): {msg}");
                    } else {
                        return Err(io::Error::other(msg));
                    }
                }
            }
        }
    }

    eprintln!();
    Ok(())
}

/// `--dedup-only` 時、既存 temp ディレクトリのパーティションファイルサイズを
/// 合計して total bytes を得る。
fn sum_existing_partition_bytes(dir: &Path) -> io::Result<u64> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// `--dedup-only` 時、既存 temp ディレクトリから partition 数を推定する。
///
/// `partition_NNNNN.bin` 形式のファイルを列挙し、最大 index + 1 を返す。
/// Phase 1 は 0..N-1 のすべての partition ファイルを空でも作成するため、
/// ファイル数ではなく最大 index を使うことで途中削除された場合も正しく
/// Phase 1 時点の N を取得できる。
fn detect_partition_count(dir: &Path) -> io::Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut max_idx: Option<usize> = None;
    let mut count = 0usize;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stripped) = name.strip_prefix("partition_").and_then(|s| s.strip_suffix(".bin"))
        else {
            continue;
        };
        let Ok(idx) = stripped.parse::<usize>() else {
            continue;
        };
        max_idx = Some(max_idx.map_or(idx, |m| m.max(idx)));
        count += 1;
    }
    match max_idx {
        Some(m) => {
            let detected = m + 1;
            if count < detected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "temp {} の partition が欠損しています: {} 個しか見つからず \
                         Phase 1 時の N={} を満たしません。`--dedup-only` は不完全な temp では再開できません。",
                        dir.display(),
                        count,
                        detected,
                    ),
                ));
            }
            Ok(detected)
        }
        None => Ok(0),
    }
}

fn partition_filename(partition: usize) -> String {
    format!("partition_{partition:05}.bin")
}

/// reference 引数をパスのベクタにパースする。
fn parse_reference_paths(reference: &str) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for s in reference.split(',') {
        let p = PathBuf::from(s.trim());
        if !p.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("reference ファイルが見つかりません: {}", p.display()),
            ));
        }
        paths.push(p);
    }
    Ok(paths)
}

fn check_partition_outputs(
    input_subdir: &Path,
    ref_subdir: &Path,
    partitions: usize,
    inputs: &[PathBuf],
    references: &[PathBuf],
    phase2_outputs: &[&Path],
) -> io::Result<()> {
    if references.is_empty() && !phase2_outputs.is_empty() {
        let reference_directory = tools::common::dedup::canonicalize_maybe_new(ref_subdir)?;
        for input in inputs {
            if input.canonicalize()?.starts_with(&reference_directory) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "input is inside the temporary reference directory: {}",
                        input.display()
                    ),
                ));
            }
        }
    }
    let mut outputs: Vec<_> = [input_subdir, ref_subdir]
        .into_iter()
        .flat_map(|dir| (0..partitions).map(move |index| dir.join(partition_filename(index))))
        .collect();
    outputs.extend(phase2_outputs.iter().map(|path| path.to_path_buf()));
    let outputs: Vec<_> = outputs.iter().map(PathBuf::as_path).collect();
    let resources: Vec<_> = inputs.iter().chain(references).map(PathBuf::as_path).collect();
    tools::output_path::ensure_safe_output_paths(&outputs, &resources).map_err(io::Error::other)
}

/// 入力ファイル群を 1 つのサブディレクトリ下のパーティションに振り分ける。
///
/// `max_positions > 0` の場合は `total_records` がその値に達した時点で
/// 途中終了する。`max_positions == 0` なら全件処理する。
///
/// `append = true` の場合、既存の partition ファイルがあれば末尾に追記する。
/// `--partition-only` で複数回起動して同じ temp_dir に積み重ねるユースケース向け。
fn partition_files_into(
    label: &str,
    inputs: &[PathBuf],
    subdir: &Path,
    num_partitions: usize,
    partition_buffer_bytes: usize,
    max_positions: u64,
    append: bool,
    delete_inputs_on_success: bool,
) -> io::Result<u64> {
    std::fs::create_dir_all(subdir)?;

    for index in 0..num_partitions {
        check_output_not_in_inputs(&subdir.join(partition_filename(index)), inputs)?;
    }

    let mut writers: Vec<BufWriter<File>> = (0..num_partitions)
        .map(|i| {
            let path = subdir.join(partition_filename(i));
            let mut opts = OpenOptions::new();
            opts.create(true).write(true);
            if append {
                opts.append(true);
            } else {
                opts.truncate(true);
            }
            let file = opts.open(&path)?;
            Ok::<_, io::Error>(BufWriter::with_capacity(partition_buffer_bytes, file))
        })
        .collect::<io::Result<Vec<_>>>()?;

    let mut total_records = 0u64;
    let mut buf = [0u8; PSV_SIZE];
    let start = std::time::Instant::now();

    'outer: for input in inputs {
        eprintln!("  [{label}] {}", input.display());
        let file = File::open(input)?;
        let meta = file.metadata()?;
        let size = meta.len();
        if !size.is_multiple_of(PSV_SIZE as u64) {
            if delete_inputs_on_success {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} size {size} is not a multiple of {PSV_SIZE}; \
                         削除を伴う処理では入力破損の可能性があるファイルは削除しません",
                        input.display(),
                    ),
                ));
            }
            eprintln!("Warning: {} size {size} is not a multiple of {PSV_SIZE}", input.display());
        }
        let mut input_bytes_read = 0u64;
        let completed_input = {
            let mut reader = BufReader::with_capacity(8 << 20, file);
            loop {
                if max_positions > 0 && total_records >= max_positions {
                    break false;
                }

                if !read_psv_record(&mut reader, &mut buf, input)? {
                    break true;
                }
                input_bytes_read += PSV_SIZE as u64;

                let sfen: &[u8; SFEN_SIZE] = buf[..SFEN_SIZE].try_into().unwrap();
                let h = hash_packed_sfen(sfen);
                // 剰余は u64 上で取る (usize cast 先行だと 32-bit 環境で割当が変わる)
                let partition = (h % num_partitions as u64) as usize;
                writers[partition].write_all(&buf)?;

                total_records += 1;
                if total_records.is_multiple_of(100_000_000) {
                    let elapsed = start.elapsed().as_secs_f64();
                    let speed = total_records as f64 / elapsed / 1e6;
                    eprintln!(
                        "    {:.0}M partitioned, {:.1}s ({:.1}M rec/s)",
                        total_records as f64 / 1e6,
                        elapsed,
                        speed,
                    );
                }
            }
        };

        if delete_inputs_on_success && completed_input {
            if input_bytes_read != size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} was read as {input_bytes_read} bytes but metadata reported {size}; \
                         入力が処理中に変更された可能性があるため削除しません",
                        input.display(),
                    ),
                ));
            }
            flush_partition_writers(&mut writers)?;
            std::fs::remove_file(input)?;
            eprintln!("    deleted input: {}", input.display());
        }
        if !completed_input {
            break 'outer;
        }
    }

    // BufWriter の Drop は flush エラーを握りつぶすので、明示的に into_inner で
    // 内部 File を取り出して flush エラーを伝播させる。append モードで部分書き込みが
    // 残ると、次回起動の `--dedup-only` が壊れた temp として扱えず誤検出になる。
    for w in writers {
        // `IntoInnerError -> io::Error` の From 実装で flush 失敗を伝播させる。
        let mut file = w.into_inner()?;
        file.flush()?;
    }

    let elapsed = start.elapsed().as_secs_f64();
    eprintln!("  [{label}] done: {total_records} records, {elapsed:.1}s");

    Ok(total_records)
}

fn read_psv_record(
    reader: &mut impl Read,
    buf: &mut [u8; PSV_SIZE],
    input: &Path,
) -> io::Result<bool> {
    let mut filled = 0usize;
    while filled < PSV_SIZE {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} ended in the middle of a PSV record ({filled}/{PSV_SIZE} bytes)",
                    input.display(),
                ),
            ));
        }
        filled += n;
    }
    Ok(true)
}

fn flush_partition_writers(writers: &mut [BufWriter<File>]) -> io::Result<()> {
    for writer in writers {
        writer.flush()?;
    }
    Ok(())
}

/// パーティションファイルを読み、各レコードのコールバックを呼ぶ。
fn read_partition_records(
    path: &Path,
    mut on_record: impl FnMut(&[u8; PSV_SIZE], &[u8; SFEN_SIZE]) -> io::Result<()>,
) -> io::Result<u64> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let size = meta.len();
    if size == 0 {
        return Ok(0);
    }
    if !size.is_multiple_of(PSV_SIZE as u64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "partition {} size {size} is not a multiple of {PSV_SIZE} (破損の可能性)",
                path.display(),
            ),
        ));
    }

    let mut reader = BufReader::with_capacity(8 << 20, file);
    let mut buf = [0u8; PSV_SIZE];
    let mut count = 0u64;
    loop {
        match reader.read_exact(&mut buf) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        let sfen: [u8; SFEN_SIZE] = buf[..SFEN_SIZE].try_into().unwrap();
        on_record(&buf, &sfen)?;
        count += 1;
    }
    if count != size / PSV_SIZE as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("読み込み中に partition の長さが変わりました: {}", path.display()),
        ));
    }
    Ok(count)
}

struct Xoshiro256PlusPlus {
    state: [u64; 4],
}

impl Xoshiro256PlusPlus {
    fn from_seed_and_partition(seed: u64, partition: usize) -> Self {
        let mut splitmix_state = seed ^ (partition as u64).wrapping_mul(0xd2b7_4407_b1ce_6e93);
        let mut state = [0u64; 4];
        for value in &mut state {
            splitmix_state = splitmix_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = splitmix_state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            *value = z ^ (z >> 31);
        }
        Self { state }
    }

    fn next_u64(&mut self) -> u64 {
        let result = self.state[0]
            .wrapping_add(self.state[3])
            .rotate_left(23)
            .wrapping_add(self.state[0]);
        let t = self.state[1] << 17;

        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);

        result
    }

    fn index(&mut self, upper_exclusive: u64) -> usize {
        let threshold = upper_exclusive.wrapping_neg() % upper_exclusive;
        loop {
            let value = self.next_u64();
            if value >= threshold {
                return (value % upper_exclusive) as usize;
            }
        }
    }
}

fn shuffle_records(records: &mut [[u8; PSV_SIZE]], seed: u64, partition: usize) {
    let mut rng = Xoshiro256PlusPlus::from_seed_and_partition(seed, partition);
    for i in (1..records.len()).rev() {
        let j = rng.index((i + 1) as u64);
        records.swap(i, j);
    }
}

/// Phase 2 の出力を開く。パスの検査 (入力・出力どうしが同じファイルに解決しないか) を 2 本まとめて行い、
/// 切り詰める前にハンドルでも同じファイル (ハードリンクなど) でないことを確かめる。
fn open_output_files(
    output_path: &Path,
    matched_path: Option<&Path>,
    partition_paths: &[PathBuf],
    cleanup: &Cleanup,
) -> io::Result<Vec<Output>> {
    let resume = matches!(cleanup, Cleanup::Resume(_));
    let outputs: Vec<&Path> = std::iter::once(output_path).chain(matched_path).collect();
    let inputs: Vec<&Path> = partition_paths.iter().map(PathBuf::as_path).collect();
    tools::output_path::ensure_safe_output_paths(&outputs, &inputs).map_err(io::Error::other)?;
    let files = outputs
        .iter()
        .map(|path| {
            OpenOptions::new()
                .read(resume)
                .write(true)
                .create(!resume)
                .truncate(false)
                .open(path)
        })
        .collect::<io::Result<Vec<_>>>()?;
    if let [first, second] = files.as_slice()
        && same_file::Handle::from_file(first.try_clone()?)?
            == same_file::Handle::from_file(second.try_clone()?)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--output と --matched-output が同じファイルです: {} と {}",
                outputs[0].display(),
                outputs[1].display()
            ),
        ));
    }
    let mut files = files
        .into_iter()
        .zip(outputs)
        .enumerate()
        .map(|(i, (file, path))| Output::open(file, path, cleanup, i))
        .collect::<io::Result<Vec<_>>>()?;
    for file in &mut files {
        file.reset()?;
    }
    Ok(files)
}

/// パスが無ければ、存在する最も近い祖先を返す (容量やファイルシステムを調べるため)。
fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let mut current = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    while !current.exists() {
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent.to_path_buf(),
            _ => return PathBuf::from("."),
        }
    }
    current
}

/// `--matched-output` は `--output` と同じファイルシステムに置く。2 本の合計は入力以下なので、
/// 空きの事前検査は `--output` の分 (上限は入力の大きさ) でまとめて済む。
/// `/dev/null` のような通常のファイルでない出力先は対象外。
fn check_matched_output_location(
    output_path: &Path,
    matched_path: &Path,
    force: bool,
) -> io::Result<()> {
    let is_special =
        |path: &Path| std::fs::metadata(path).is_ok_and(|metadata| !metadata.is_file());
    if is_special(matched_path) {
        return Ok(());
    }
    if is_special(output_path) {
        eprintln!(
            "Warning: --output ({}) が通常のファイルでないため、--matched-output ({}) の空きは事前に検査しません",
            output_path.display(),
            matched_path.display(),
        );
        return Ok(());
    }
    // --output の空きの検査と同じく、置き場 (親、無ければ最も近い既存の祖先) で判定する
    let output_dir = nearest_existing_ancestor(output_path);
    let matched_dir = nearest_existing_ancestor(matched_path);
    if same_filesystem(&output_dir, &matched_dir) == Some(true) {
        return Ok(());
    }
    let msg = format!(
        "--matched-output ({}) は --output ({}) と同じファイルシステムに置いてください \
         (空きの事前検査を --output の分でまとめて行うため)。続行する場合は --force を指定してください",
        matched_dir.display(),
        output_dir.display(),
    );
    if force {
        eprintln!("Warning (--force): {msg}");
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, msg))
    }
}

/// Phase 2 で数えた件数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Phase2Counts {
    /// ロードした reference のレコード数
    reference: u64,
    /// 読んだ入力のレコード数
    input_seen: u64,
    /// `--output` に書いたレコード数
    unique: u64,
    /// `--matched-output` に書いたレコード数
    matched: u64,
}

/// Phase 2: 各パーティションを HashSet で exact dedup し、出力に追記する。
///
/// `ref_subdir` が `Some` ならパーティション先頭で reference を HashSet に
/// ロードし（出力はしない）、続けて input パーティションを照合する。
///
/// `matched_path` が `Some` なら、reference にある局面の入力レコードを捨てずにそこへ書く。
/// reference の局面は「出力済みか」の印つきで別に持ち、入力の重複判定の集合には入れない
/// (要素数の合計は `matched_path` なしと同じ)。
fn deduplicate_partitions(
    input_subdir: &Path,
    ref_subdir: Option<&Path>,
    num_partitions: usize,
    output_path: &Path,
    matched_path: Option<&Path>,
    cleanup: Cleanup,
    shuffle_seed: Option<u64>,
) -> io::Result<Phase2Counts> {
    if matched_path.is_some() && ref_subdir.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--matched-output には reference パーティションが必要です",
        ));
    }
    for path in std::iter::once(output_path).chain(matched_path) {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.is_dir()
        {
            std::fs::create_dir_all(parent)?;
        }
    }

    let marker = input_subdir.join(recovery::MARKER);
    let (start_partition, counts) = if let Cleanup::Resume(progress) = &cleanup {
        if progress.seed != shuffle_seed
            || progress.outputs.len() != 1 + usize::from(matched_path.is_some())
            || progress.reference != ref_subdir.is_some()
            || progress.partitions != num_partitions
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "再開時の出力数・参照・分割数・seed が前回と異なります",
            ));
        }
        (progress.next, progress.counts)
    } else {
        (0, Phase2Counts::default())
    };
    let mut partition_paths: Vec<_> = std::iter::once(input_subdir)
        .chain(ref_subdir)
        .flat_map(|dir| {
            (start_partition..num_partitions).map(move |index| dir.join(partition_filename(index)))
        })
        .collect();
    if start_partition > 0 {
        partition_paths.push(marker.clone());
        for dir in std::iter::once(input_subdir).chain(ref_subdir) {
            let previous = dir.join(partition_filename(start_partition - 1));
            if previous.try_exists()? {
                partition_paths.push(previous);
            }
        }
    } else {
        // 出力が再開記録の予約名と衝突することも、切り詰める前に防ぐ。
        for path in std::iter::once(output_path).chain(matched_path) {
            tools::output_path::ensure_safe_output_paths(&[path, &marker], &[])
                .map_err(io::Error::other)?;
        }
    }
    let mut files =
        open_output_files(output_path, matched_path, &partition_paths, &cleanup)?.into_iter();
    let mut writer = BufWriter::with_capacity(16 << 20, files.next().expect("--output は必ず開く"));
    let mut matched_writer = files.next().map(|file| BufWriter::with_capacity(16 << 20, file));
    if start_partition > 0 {
        recovery::discard(input_subdir, ref_subdir, start_partition - 1)?;
    }
    let mut total_ref = counts.reference;
    let mut total_seen = counts.input_seen;
    let mut total_unique = counts.unique;
    let mut total_matched = counts.matched;
    let start = std::time::Instant::now();

    let split_reference = matched_writer.is_some();
    for partition in start_partition..num_partitions {
        let mut seen: HashSet<[u8; SFEN_SIZE]> = HashSet::new();
        // --matched-output のときだけ reference を seen とは別に持つ。値は「入力のレコードを出力済みか」
        let mut reference_keys: HashMap<[u8; SFEN_SIZE], bool> = HashMap::new();

        // --- Phase 2a: reference partition を HashSet にロード（出力しない） ---
        if let Some(ref_dir) = ref_subdir {
            let ref_path = ref_dir.join(partition_filename(partition));
            if !ref_path.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "reference partition が見つかりません: {} (temp ディレクトリ破損の可能性)",
                        ref_path.display()
                    ),
                ));
            }
            let ref_records = read_partition_records(&ref_path, |_rec, sfen| {
                if split_reference {
                    reference_keys.insert(*sfen, false);
                } else {
                    seen.insert(*sfen);
                }
                Ok(())
            })?;
            total_ref += ref_records;
        }

        // --- Phase 2b: input partition を streaming し、未登録なら選別 ---
        let input_path = input_subdir.join(partition_filename(partition));
        if !input_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "input partition が見つかりません: {} (temp ディレクトリ破損の可能性)",
                    input_path.display()
                ),
            ));
        }

        let mut unique_in_partition = 0u64;
        let mut matched_in_partition = 0u64;
        // shuffle するときはパーティションの入力件数ぶんを 1 本だけ確保する。2 本に分けるときは
        // --output 側を前から、--matched-output 側を後ろから詰める (2 本を別々に伸ばすと再確保で見積もりを超えるため)。
        // 分けないときは従来どおり push で詰め、書いた行の分だけメモリを使う。
        let input_capacity = if shuffle_seed.is_some() {
            (input_path.metadata()?.len() / PSV_SIZE as u64) as usize
        } else {
            0
        };
        let mut buffer: Vec<[u8; PSV_SIZE]> = if split_reference {
            vec![[0u8; PSV_SIZE]; input_capacity]
        } else {
            Vec::with_capacity(input_capacity)
        };
        let mut front = 0usize;
        let mut back = buffer.len();
        let input_records = read_partition_records(&input_path, |rec, sfen| {
            let matched = match reference_keys.get_mut(sfen) {
                Some(written) => {
                    if *written {
                        return Ok(());
                    }
                    *written = true;
                    true
                }
                None => {
                    if !seen.insert(*sfen) {
                        return Ok(());
                    }
                    false
                }
            };
            if shuffle_seed.is_some() && !split_reference {
                buffer.push(*rec);
                front += 1;
            } else if shuffle_seed.is_some() {
                if front == back {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "input partition が読み込み中に伸びました: {}",
                            input_path.display()
                        ),
                    ));
                }
                if matched {
                    back -= 1;
                    buffer[back] = *rec;
                } else {
                    buffer[front] = *rec;
                    front += 1;
                }
            } else if matched {
                if let Some(matched_writer) = &mut matched_writer {
                    matched_writer.write_all(rec)?;
                }
            } else {
                writer.write_all(rec)?;
            }
            if matched {
                matched_in_partition += 1;
            } else {
                unique_in_partition += 1;
            }
            Ok(())
        })?;

        if let Some(seed) = shuffle_seed {
            // 分けないときは push で詰めたので、全体が --output 側
            let back = if split_reference { back } else { buffer.len() };
            let (unique_records, matched_records) = buffer.split_at_mut(back);
            let unique_records = &mut unique_records[..front];
            shuffle_records(unique_records, seed, partition);
            for record in unique_records.iter() {
                writer.write_all(record)?;
            }
            if let Some(matched_writer) = &mut matched_writer {
                // 後ろから詰めたので入力順に戻してから混ぜる
                matched_records.reverse();
                shuffle_records(matched_records, seed, partition);
                for record in matched_records.iter() {
                    matched_writer.write_all(record)?;
                }
            }
        }

        total_seen += input_records;
        total_unique += unique_in_partition;
        total_matched += matched_in_partition;

        drop(seen);
        drop(reference_keys);
        if !matches!(cleanup, Cleanup::Keep) {
            // 両出力と再開位置が確定するまで、入力・参照のどちらも削除しない。
            let mut outputs = vec![Output::commit(&mut writer)?];
            if let Some(matched) = &mut matched_writer {
                outputs.push(Output::commit(matched)?);
            }
            Progress {
                partitions: num_partitions,
                reference: ref_subdir.is_some(),
                seed: shuffle_seed,
                next: partition + 1,
                counts: Phase2Counts {
                    reference: total_ref,
                    input_seen: total_seen,
                    unique: total_unique,
                    matched: total_matched,
                },
                outputs,
            }
            .save(input_subdir)?;
            recovery::discard(input_subdir, ref_subdir, partition)?;
        }

        if partition.is_multiple_of(64) || partition + 1 == num_partitions {
            let elapsed = start.elapsed().as_secs_f64();
            eprintln!(
                "  partition {}/{}  ref={:.1}M seen={:.1}M unique={:.1}M matched={:.1}M  {:.1}s",
                partition + 1,
                num_partitions,
                total_ref as f64 / 1e6,
                total_seen as f64 / 1e6,
                total_unique as f64 / 1e6,
                total_matched as f64 / 1e6,
                elapsed,
            );
        }
    }

    writer.flush()?;
    if let Some(matched) = &mut matched_writer {
        matched.flush()?;
    }
    if !matches!(cleanup, Cleanup::Keep) && num_partitions > 0 {
        recovery::finish(input_subdir)?;
    }
    let elapsed = start.elapsed().as_secs_f64();
    eprintln!(
        "Phase 2 done: {total_unique} unique / {total_seen} input records (ref loaded: {total_ref}, matched: {total_matched}), {elapsed:.1}s",
    );

    Ok(Phase2Counts {
        reference: total_ref,
        input_seen: total_seen,
        unique: total_unique,
        matched: total_matched,
    })
}

#[cfg(unix)]
fn warn_fd_limit(num_partitions: usize) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit は POSIX 標準で、rlimit 構造体への書き込みのみ行う。
    // 失敗時は戻り値が -1 になるだけで副作用はない。
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    if rc != 0 {
        return;
    }
    let soft = limit.rlim_cur as usize;
    // Phase 1 で同時に開く fd ≈ num_partitions + 入力 1 + stderr/stdout など余裕 16
    let required = num_partitions + 32;
    if soft < required {
        eprintln!(
            "Warning: RLIMIT_NOFILE soft limit = {soft}, but {required} fd needed for {num_partitions} partitions. \
            `ulimit -n {required}` で引き上げてから再実行してください。",
        );
    }
}

// Windows 等の非 Unix 環境には `RLIMIT_NOFILE` 相当のソフトリミットが存在しないため、
// fd 上限の事前警告は no-op とする（CRT の `_setmaxstdio` はストリーム上限で別概念）。
#[cfg(not(unix))]
fn warn_fd_limit(_: usize) {}

/// temp_dir を掃除する（空ディレクトリなら削除）。
fn cleanup_if_empty(dir: &Path) -> io::Result<()> {
    if dir.is_dir() && std::fs::read_dir(dir)?.next().is_none() {
        std::fs::remove_dir(dir)?;
    }
    Ok(())
}

/// `partition_NNNNN.bin` 形式の **非空** ファイルが 1 つでも存在するか判定する。
///
/// `partition_files_into` は処理開始時に 0..N-1 の空 partition ファイルを一括作成し、
/// その後で入力 (reference) ファイルを open/read する。reference の open/read が
/// 失敗すると ref/ には空の partition ファイルだけが残るため、ファイル名だけで
/// 判定すると「過去失敗の残骸」と「reference 取り込み済み」を区別できない。
///
/// サイズ > 0 のファイルが 1 つでもあれば「データが書き込まれたことがある」=
/// 取り込み済みとみなす。空ファイルだけが残っている場合は失敗からのリトライを
/// 許容する (append モードで空ファイルに書き込むのは新規作成と等価)。
fn has_any_partition_file(dir: &Path) -> io::Result<bool> {
    if !dir.is_dir() {
        return Ok(false);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.strip_prefix("partition_").and_then(|s| s.strip_suffix(".bin")).is_none() {
            continue;
        }
        if entry.metadata()?.len() > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_args(args: &Args) -> io::Result<()> {
    if args.partitions == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--partitions は 1 以上を指定してください",
        ));
    }
    if args.partition_buffer_kb == Some(0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--partition-buffer-kb は 1 以上を指定してください",
        ));
    }
    if args.partition_only && args.dedup_only {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--partition-only と --dedup-only は同時に指定できません",
        ));
    }
    if args.partition_only && args.shuffle_seed.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--shuffle-seed は Phase 2 の機能のため --partition-only とは併用できません",
        ));
    }
    if !args.partition_only && args.output.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--output は必須です（--partition-only モードでのみ省略可能）",
        ));
    }
    if args.partition_only && args.output.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--partition-only モードでは --output は使えません（Phase 2 を実行しないため）",
        ));
    }
    if args.dedup_only && (args.input.is_some() || args.input_dir.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--dedup-only モードでは --input / --input-dir は使えません（既存の一時ファイルから再開するため）",
        ));
    }
    if let Some(matched) = &args.matched_output {
        if args.partition_only {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--matched-output は Phase 2 の出力のため --partition-only とは併用できません",
            ));
        }
        if !args.dedup_only && args.reference.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--matched-output には --reference が必要です",
            ));
        }
        if args.output.as_deref() == Some(matched.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--matched-output と --output に同じパスは指定できません",
            ));
        }
    }
    if args.delete_input_on_success && !args.partition_only {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--delete-input-on-success は --partition-only モードでのみ使えます",
        ));
    }
    if args.delete_input_on_success && args.max_positions > 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--delete-input-on-success と --max-positions は併用できません（入力を途中までしか読まないため）",
        ));
    }

    Ok(())
}

fn main() -> io::Result<()> {
    let args = Args::parse();
    validate_args(&args)?;

    let available_memory = available_memory_bytes();
    let partition_buffer_kb =
        resolve_partition_buffer_kb(args.partition_buffer_kb, args.partitions, available_memory);
    let partition_buffer_bytes = partition_buffer_kb * 1024;
    let input_subdir = args.temp_dir.join(INPUT_SUBDIR);
    let ref_subdir = args.temp_dir.join(REF_SUBDIR);
    let progress = if args.resume {
        Some(Box::new(Progress::load(&input_subdir)?))
    } else {
        if input_subdir.join(recovery::MARKER).try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Phase 2 の再開記録があります。同じ出力と seed で --dedup-only --resume を指定してください",
            ));
        }
        None
    };
    // --partition-only では temp を消したら意味がない（次回起動で再利用するため）。
    let keep_temp = args.keep_temp || args.partition_only;

    if args.partition_only {
        return run_partition_only(
            &args,
            &input_subdir,
            &ref_subdir,
            partition_buffer_bytes,
            keep_temp,
            available_memory,
        );
    }

    // 以降は通常モード or --dedup-only。Phase 2 を実行するので --output は必須。
    let output_path = args.output.as_ref().expect("output 必須は上で検証済み");

    // Phase 2 で使う partition 数。--dedup-only 時は既存 temp dir から自動検出して
    // Phase 1 時の N と一致させる (データ欠損を防ぐ)。
    let partitions: usize;
    let has_reference_partitions: bool;

    let (phase1_ref_records, phase1_input_records) = if args.dedup_only {
        eprintln!("=== Phase 1 skipped (--dedup-only) ===");
        if !args.temp_dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("一時ディレクトリが存在しません: {}", args.temp_dir.display()),
            ));
        }
        if !input_subdir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "入力パーティションが見つかりません: {} (Phase 1 を先に実行してください)",
                    input_subdir.display(),
                ),
            ));
        }

        let detected = match &progress {
            Some(state) => state.partitions,
            None => detect_partition_count(&input_subdir)?,
        };
        if detected == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "partition ファイルが見つかりません: {} (ファイル名形式 partition_NNNNN.bin)",
                    input_subdir.display(),
                ),
            ));
        }
        if detected != args.partitions {
            eprintln!(
                "Info: --dedup-only で {} から {} 個の partition を検出しました \
                 (CLI の --partitions={} は上書きされます)。",
                input_subdir.display(),
                detected,
                args.partitions,
            );
        }
        partitions = detected;
        warn_fd_limit(partitions);

        if let Some(state) = &progress {
            has_reference_partitions = state.reference;
        } else if ref_subdir.is_dir() {
            let ref_detected = detect_partition_count(&ref_subdir)?;
            if ref_detected != 0 && ref_detected != partitions {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "partition 数の不一致: input={partitions}, ref={ref_detected}. \
                         temp ディレクトリが壊れている可能性があります。",
                    ),
                ));
            }
            has_reference_partitions = ref_detected != 0;
            if has_reference_partitions {
                eprintln!("  reference パーティション検出: {}", ref_subdir.display());
            }
        } else {
            has_reference_partitions = false;
        }

        let existing_input_bytes = sum_existing_partition_bytes(&input_subdir)?;
        let existing_ref_bytes = sum_existing_partition_bytes(&ref_subdir)?;
        let estimate = estimate_resources(
            existing_ref_bytes,
            existing_input_bytes,
            partitions.saturating_sub(progress.as_ref().map_or(0, |p| p.next)).max(1),
            partition_buffer_bytes,
            args.shuffle_seed.is_some(),
        );
        preflight_check(
            &estimate,
            &args.temp_dir,
            Some(output_path),
            /* phase1_skipped = */ true,
            args.keep_temp,
            args.force,
            available_memory,
        )?;
        if let Some(matched) = args.matched_output.as_deref() {
            check_matched_output_location(output_path, matched, args.force)?;
        }

        (0u64, 0u64)
    } else {
        partitions = args.partitions;
        warn_fd_limit(partitions);

        let ref_paths = match args.reference.as_deref() {
            Some(r) => parse_reference_paths(r)?,
            None => Vec::new(),
        };

        let inputs =
            collect_input_paths(args.input.as_deref(), args.input_dir.as_ref(), &args.pattern)?;
        if inputs.is_empty() {
            eprintln!("入力ファイルが見つかりません");
            return Ok(());
        }
        check_partition_outputs(
            &input_subdir,
            &ref_subdir,
            partitions,
            &inputs,
            &ref_paths,
            &std::iter::once(output_path.as_path())
                .chain(args.matched_output.as_deref())
                .collect::<Vec<_>>(),
        )?;

        let ref_size = sum_file_sizes(&ref_paths)?;
        let input_size = sum_file_sizes(&inputs)?;
        let capped_input_size = if args.max_positions > 0 {
            input_size.min(args.max_positions.saturating_mul(PSV_SIZE as u64))
        } else {
            input_size
        };
        let estimate = estimate_resources(
            ref_size,
            capped_input_size,
            partitions,
            partition_buffer_bytes,
            args.shuffle_seed.is_some(),
        );
        preflight_check(
            &estimate,
            &args.temp_dir,
            Some(output_path),
            /* phase1_skipped = */ false,
            args.keep_temp,
            args.force,
            available_memory,
        )?;
        if let Some(matched) = args.matched_output.as_deref() {
            check_matched_output_location(output_path, matched, args.force)?;
        }

        eprintln!("=== Phase 1: Partitioning ({partitions} partitions) ===");
        eprintln!(
            "  partition buffer: {} KiB/partition (total ~{:.1} MiB)",
            partition_buffer_kb,
            (partitions * partition_buffer_bytes) as f64 / (1024.0 * 1024.0),
        );

        let ref_records = if ref_paths.is_empty() {
            // 過去の reference 残骸が残っていたら掃除しておく
            if ref_subdir.is_dir() {
                std::fs::remove_dir_all(&ref_subdir)?;
            }
            has_reference_partitions = false;
            0
        } else {
            has_reference_partitions = true;
            partition_files_into(
                "reference",
                &ref_paths,
                &ref_subdir,
                partitions,
                partition_buffer_bytes,
                0, // reference は常に全件
                false,
                false,
            )?
        };

        let input_records = partition_files_into(
            "input",
            &inputs,
            &input_subdir,
            partitions,
            partition_buffer_bytes,
            args.max_positions,
            false,
            false,
        )?;

        (ref_records, input_records)
    };

    let ref_dir_opt = if has_reference_partitions && ref_subdir.is_dir() {
        Some(ref_subdir.as_path())
    } else {
        None
    };
    let matched_path = args.matched_output.as_deref();
    if matched_path.is_some() && ref_dir_opt.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--matched-output には reference パーティションが必要です ({} が無い)",
                ref_subdir.display()
            ),
        ));
    }

    eprintln!(
        "\n=== Phase 2: Deduplication{} ===",
        if ref_dir_opt.is_some() {
            " (with reference)"
        } else {
            ""
        }
    );
    let Phase2Counts {
        reference: ref_seen,
        input_seen,
        unique,
        matched,
    } = deduplicate_partitions(
        &input_subdir,
        ref_dir_opt,
        partitions,
        output_path,
        matched_path,
        match progress {
            Some(state) => Cleanup::Resume(state),
            None if args.keep_temp => Cleanup::Keep,
            None => Cleanup::Remove,
        },
        args.shuffle_seed,
    )?;

    if !args.keep_temp {
        cleanup_if_empty(&input_subdir)?;
        if ref_dir_opt.is_some() {
            cleanup_if_empty(&ref_subdir)?;
        }
        cleanup_if_empty(&args.temp_dir)?;
    }

    let duplicates = input_seen.saturating_sub(unique).saturating_sub(matched);
    let dup_pct = if input_seen > 0 {
        100.0 * duplicates as f64 / input_seen as f64
    } else {
        0.0
    };
    println!("=== Partition Dedup Summary ===");
    if !args.dedup_only {
        if phase1_ref_records > 0 {
            println!("Reference records: {phase1_ref_records}");
        }
        println!("Input records:     {phase1_input_records}");
    }
    if ref_seen > 0 {
        println!("Reference seen:    {ref_seen} (Phase 2 でロード)");
    }
    println!("Input seen:        {input_seen} (Phase 2 入力)");
    println!(
        "Output records:    {unique} ({:.2}%)",
        100.0 * unique as f64 / input_seen.max(1) as f64,
    );
    if let Some(path) = matched_path {
        println!(
            "Matched records:   {matched} ({:.2}%)",
            100.0 * matched as f64 / input_seen.max(1) as f64,
        );
        println!("Matched file:      {}", path.display());
    }
    println!("Duplicates:        {duplicates} ({dup_pct:.2}%)");
    println!("Output file:       {}", output_path.display());

    Ok(())
}

/// `--partition-only` モードの実行ハンドラ。
///
/// Phase 1 のみを実行し、既存の partition があれば追記する。Phase 2 (重複削除) は
/// 行わないため、入力ファイルを 1 つずつ振り分け→元ファイル削除を繰り返すことで、
/// 入力と同サイズの一時領域を一度に確保せずに済む。
fn run_partition_only(
    args: &Args,
    input_subdir: &Path,
    ref_subdir: &Path,
    partition_buffer_bytes: usize,
    keep_temp: bool,
    available_memory: Option<u64>,
) -> io::Result<()> {
    // ---- 早期検証 (重い I/O 前に全て返す) ----
    let ref_paths = match args.reference.as_deref() {
        Some(r) => parse_reference_paths(r)?,
        None => Vec::new(),
    };

    // ref_subdir に reference データが書き込まれている状態で --reference を再指定すると、
    // 同じ参照集合を二重登録するか、別集合と混ざって意味が変わる。どちらもユーザの
    // 意図に反するので即エラー。ただし `has_any_partition_file` はサイズ > 0 のファイルだけ
    // カウントするため、過去の失敗で空 partition ファイルだけが残っているケース（reference の
    // open/read 失敗等）は失敗とみなしてリトライを許容する。
    if !ref_paths.is_empty() && has_any_partition_file(ref_subdir)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} に reference partition データが既に書き込まれています。--partition-only で \
                 --reference を指定できるのは初回のみです。\n\
                 - 続けて入力を追加するだけなら --reference を外してください。\n\
                 - 過去の中途失敗から復旧したい場合は ref/ を手動で削除してから再実行してください \
                   (部分書き込みの append は二重登録になるため自動復旧はしません)。",
                ref_subdir.display(),
            ),
        ));
    }

    let inputs =
        collect_input_paths(args.input.as_deref(), args.input_dir.as_ref(), &args.pattern)?;
    if inputs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "入力ファイルが見つかりません (--partition-only には --input または --input-dir が必須)",
        ));
    }

    check_partition_outputs(input_subdir, ref_subdir, args.partitions, &inputs, &ref_paths, &[])?;

    // 既存 partition があれば数を揃える。不一致なら即エラー (ハッシュ空間が変わると
    // 過去ファイルとの整合が取れなくなりデータが壊れる)。
    let existing_input_count = detect_partition_count(input_subdir)?;
    let existing_ref_count = detect_partition_count(ref_subdir)?;
    if existing_input_count != 0 && existing_input_count != args.partitions {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--partitions={} ですが {} には {} 個の partition が既にあります。\
                 過去の起動と同じ値を指定するか、temp ディレクトリを別にしてください。",
                args.partitions,
                input_subdir.display(),
                existing_input_count,
            ),
        ));
    }
    if existing_ref_count != 0 && existing_ref_count != args.partitions {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--partitions={} ですが {} には {} 個の reference partition があります。",
                args.partitions,
                ref_subdir.display(),
                existing_ref_count,
            ),
        ));
    }
    // input と ref の N 不一致は temp が壊れているか、過去に違う --partitions で
    // 作られたものが混在している。修復は人間にしかできないので即エラー。
    if existing_input_count != 0
        && existing_ref_count != 0
        && existing_input_count != existing_ref_count
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} の input partition 数 ({}) と reference partition 数 ({}) が不一致です。\
                 temp ディレクトリが壊れている可能性があります。",
                args.temp_dir.display(),
                existing_input_count,
                existing_ref_count,
            ),
        ));
    }

    let partitions = args.partitions;
    warn_fd_limit(partitions);

    // 出力ディスクは見ない。今回追加で必要な temp サイズだけ見積もる。
    let ref_size = sum_file_sizes(&ref_paths)?;
    let input_size = sum_file_sizes(&inputs)?;
    let capped_input_size = if args.max_positions > 0 {
        input_size.min(args.max_positions.saturating_mul(PSV_SIZE as u64))
    } else {
        input_size
    };
    let estimate =
        estimate_resources(ref_size, capped_input_size, partitions, partition_buffer_bytes, false);
    preflight_check(
        &estimate,
        &args.temp_dir,
        /* output_path = */ None,
        /* phase1_skipped = */ false,
        keep_temp,
        args.force,
        available_memory,
    )?;

    eprintln!(
        "=== Phase 1 only: Partitioning ({partitions} partitions, {} mode) ===",
        if existing_input_count > 0 {
            "append"
        } else {
            "create"
        }
    );
    eprintln!(
        "  partition buffer: {} KiB/partition (total ~{:.1} MiB)",
        partition_buffer_bytes / 1024,
        (partitions * partition_buffer_bytes) as f64 / (1024.0 * 1024.0),
    );

    let ref_records = if ref_paths.is_empty() {
        0
    } else {
        partition_files_into(
            "reference",
            &ref_paths,
            ref_subdir,
            partitions,
            partition_buffer_bytes,
            0,
            true,
            false,
        )?
    };

    let input_records = partition_files_into(
        "input",
        &inputs,
        input_subdir,
        partitions,
        partition_buffer_bytes,
        args.max_positions,
        true,
        args.delete_input_on_success,
    )?;

    let total_input_bytes = sum_existing_partition_bytes(input_subdir)?;
    let total_ref_bytes = sum_existing_partition_bytes(ref_subdir)?;

    println!("=== Partition Only Summary ===");
    if ref_records > 0 {
        println!("Reference records (this run): {ref_records}");
    }
    println!("Input records (this run):     {input_records}");
    println!(
        "Cumulative temp size:         input={} ref={}",
        format_gib(total_input_bytes),
        format_gib(total_ref_bytes)
    );
    println!("Temp dir:                     {}", args.temp_dir.display());
    println!();
    println!("次のステップ:");
    println!("  - 残りの入力ファイルがあれば同じコマンドを繰り返してください");
    println!(
        "  - 全件の振り分けが終わったら以下で Phase 2 を実行してください:\n\
         \n\
         \t--dedup-only --output <出力ファイル> --temp-dir {} --partitions {}",
        args.temp_dir.display(),
        partitions,
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    fn make_psv(key: u8, payload: u8) -> [u8; PSV_SIZE] {
        let mut record = [0u8; PSV_SIZE];
        record[..SFEN_SIZE].fill(key);
        record[SFEN_SIZE..].fill(payload);
        record
    }

    fn run_dedup_partitions(
        input_partitions: &[Vec<[u8; PSV_SIZE]>],
        reference_partitions: Option<&[Vec<[u8; PSV_SIZE]>]>,
        shuffle_seed: Option<u64>,
    ) -> Vec<[u8; PSV_SIZE]> {
        let dir = TempDir::new().unwrap();
        let input_dir = dir.path().join(INPUT_SUBDIR);
        std::fs::create_dir(&input_dir).unwrap();
        for (partition, records) in input_partitions.iter().enumerate() {
            let mut input = File::create(input_dir.join(partition_filename(partition))).unwrap();
            for record in records {
                input.write_all(record).unwrap();
            }
        }

        let reference_dir = reference_partitions.map(|partitions| {
            assert_eq!(partitions.len(), input_partitions.len());
            let reference_dir = dir.path().join(REF_SUBDIR);
            std::fs::create_dir(&reference_dir).unwrap();
            for (partition, records) in partitions.iter().enumerate() {
                let mut reference =
                    File::create(reference_dir.join(partition_filename(partition))).unwrap();
                for record in records {
                    reference.write_all(record).unwrap();
                }
            }
            reference_dir
        });

        let output_path = dir.path().join("output.bin");
        deduplicate_partitions(
            &input_dir,
            reference_dir.as_deref(),
            input_partitions.len(),
            &output_path,
            None,
            Cleanup::Keep,
            shuffle_seed,
        )
        .unwrap();
        std::fs::read(output_path).unwrap().as_chunks::<{ PSV_SIZE }>().0.to_vec()
    }

    /// reference ありで `--matched-output` を付けて Phase 2 を回し、(output, matched) を返す。
    fn run_dedup_split(
        input_partitions: &[Vec<[u8; PSV_SIZE]>],
        reference_partitions: &[Vec<[u8; PSV_SIZE]>],
        shuffle_seed: Option<u64>,
    ) -> (Vec<[u8; PSV_SIZE]>, Vec<[u8; PSV_SIZE]>, Phase2Counts) {
        let dir = TempDir::new().unwrap();
        for (subdir, partitions) in [
            (INPUT_SUBDIR, input_partitions),
            (REF_SUBDIR, reference_partitions),
        ] {
            let path = dir.path().join(subdir);
            std::fs::create_dir(&path).unwrap();
            for (partition, records) in partitions.iter().enumerate() {
                let mut file = File::create(path.join(partition_filename(partition))).unwrap();
                for record in records {
                    file.write_all(record).unwrap();
                }
            }
        }
        let output_path = dir.path().join("output.bin");
        let matched_path = dir.path().join("matched.bin");
        let counts = deduplicate_partitions(
            &dir.path().join(INPUT_SUBDIR),
            Some(&dir.path().join(REF_SUBDIR)),
            input_partitions.len(),
            &output_path,
            Some(&matched_path),
            Cleanup::Keep,
            shuffle_seed,
        )
        .unwrap();
        let read =
            |path: &Path| std::fs::read(path).unwrap().as_chunks::<{ PSV_SIZE }>().0.to_vec();
        (read(&output_path), read(&matched_path), counts)
    }

    #[test]
    fn resume_validates_both_prefixes_before_truncating_and_preserves_shuffle() {
        use std::fs;
        let dir = TempDir::new().unwrap();
        let input = dir.path().join(INPUT_SUBDIR);
        let reference = dir.path().join(REF_SUBDIR);
        let out = dir.path().join("out.bin");
        let matched = dir.path().join("matched.bin");
        let records = [
            vec![make_psv(1, 1), make_psv(2, 2)],
            (3..24).map(|i| make_psv(i, i)).collect(),
        ];
        let refs = [
            vec![make_psv(2, 99)],
            (3..24).step_by(2).map(|i| make_psv(i, 99)).collect(),
        ];
        let seed = Some(77);
        let expected = run_dedup_split(&records, &refs, seed);
        for (path, data) in [(&input, &records), (&reference, &refs)] {
            fs::create_dir(path).unwrap();
            for (i, part) in data.iter().enumerate() {
                fs::write(path.join(partition_filename(i)), part.as_flattened()).unwrap();
            }
        }
        let run = |cleanup, seed| {
            deduplicate_partitions(&input, Some(&reference), 2, &out, Some(&matched), cleanup, seed)
        };
        let resume = || Cleanup::Resume(Box::new(Progress::load(&input).unwrap()));
        let last = input.join(partition_filename(1));
        fs::write(&last, [0]).unwrap();
        assert!(run(Cleanup::Remove, seed).is_err());
        for path in [&input, &reference] {
            assert!(!path.join(partition_filename(0)).exists());
            assert!(path.join(partition_filename(1)).exists());
        }
        assert_eq!(Progress::load(&input).unwrap().next, 1);
        let marker = input.join(recovery::MARKER);
        let bytes = fs::read_to_string(&marker).unwrap();
        fs::write(&marker, bytes.replace("\"next\":1", "\"next\":2")).unwrap();
        assert!(Progress::load(&input).is_err());
        fs::write(&marker, bytes).unwrap();
        fs::write(last, records[1].as_flattened()).unwrap();
        let mut extra = fs::read(&out).unwrap();
        extra.push(42);
        fs::write(&out, &extra).unwrap();
        let mut tail = fs::read(&matched).unwrap();
        tail.push(43);
        fs::write(&matched, make_psv(2, 88)).unwrap();
        assert!(run(resume(), seed).is_err());
        assert_eq!(fs::read(&out).unwrap(), extra);
        fs::write(&matched, tail).unwrap();
        assert!(run(resume(), None).is_err());
        assert_eq!(fs::read(&out).unwrap(), extra);
        let counts = run(resume(), seed).unwrap();
        assert_eq!(counts, expected.2);
        assert_eq!(fs::read(&out).unwrap(), expected.0.as_flattened());
        assert_eq!(fs::read(&matched).unwrap(), expected.1.as_flattened());
        assert!(!input.join(recovery::MARKER).exists());
    }

    #[test]
    fn resume_after_last_checkpoint_only_finishes_cleanup() {
        use std::fs;
        let dir = TempDir::new().unwrap();
        let input = dir.path().join(INPUT_SUBDIR);
        let out = dir.path().join("out.bin");
        fs::create_dir(&input).unwrap();
        let part = input.join(partition_filename(0));
        let record = make_psv(1, 1);
        fs::write(&part, record).unwrap();
        let file = Output::open(File::create(&out).unwrap(), &out, &Cleanup::Remove, 0).unwrap();
        let mut writer = BufWriter::new(file);
        writer.write_all(&record).unwrap();
        let counts = Phase2Counts {
            input_seen: 1,
            unique: 1,
            ..Phase2Counts::default()
        };
        Progress {
            partitions: 1,
            reference: false,
            seed: None,
            next: 1,
            counts,
            outputs: vec![Output::commit(&mut writer).unwrap()],
        }
        .save(&input)
        .unwrap();
        drop(writer);
        let resume = Cleanup::Resume(Box::new(Progress::load(&input).unwrap()));
        let result = deduplicate_partitions(&input, None, 1, &out, None, resume, None).unwrap();
        assert_eq!(result, counts);
        assert_eq!(fs::read(&out).unwrap(), record);
        assert!(!part.exists());
        assert!(!input.join(recovery::MARKER).exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn matched_flush_failure_retains_both_partition_files() {
        use std::fs;
        let dir = TempDir::new().unwrap();
        let input = dir.path().join(INPUT_SUBDIR);
        let reference = dir.path().join(REF_SUBDIR);
        for path in [&input, &reference] {
            fs::create_dir(path).unwrap();
            fs::write(path.join(partition_filename(0)), make_psv(1, 1)).unwrap();
        }
        let error = deduplicate_partitions(
            &input,
            Some(&reference),
            1,
            &dir.path().join("out.bin"),
            Some(Path::new("/dev/full")),
            Cleanup::Remove,
            None,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        for path in [&input, &reference] {
            assert!(path.join(partition_filename(0)).exists());
        }
        assert!(!input.join(recovery::MARKER).exists());
    }

    #[test]
    fn matched_output_splits_input_by_reference_membership() {
        // 入力: key 1..=6、key 2 は重複 (payload 違い)。reference: key 2・4・9 (payload は入力と別)
        let input = vec![
            make_psv(1, 10),
            make_psv(2, 20),
            make_psv(3, 30),
            make_psv(2, 21),
            make_psv(4, 40),
            make_psv(5, 50),
            make_psv(6, 60),
        ];
        let reference = vec![make_psv(2, 99), make_psv(4, 99), make_psv(9, 99)];
        let (output, matched, counts) = run_dedup_split(&[input], &[reference], None);

        assert_eq!(
            output,
            vec![
                make_psv(1, 10),
                make_psv(3, 30),
                make_psv(5, 50),
                make_psv(6, 60)
            ]
        );
        // reference の行ではなく入力の行が、first-wins で 1 回だけ出る
        assert_eq!(matched, vec![make_psv(2, 20), make_psv(4, 40)]);
        assert_eq!(
            counts,
            Phase2Counts {
                reference: 3,
                input_seen: 7,
                unique: 4,
                matched: 2,
            }
        );
    }

    #[test]
    fn matched_output_shuffle_is_deterministic_and_reorders_matched_side() {
        let partitions: Vec<Vec<_>> =
            vec![(0..64).map(|offset| make_psv(offset, offset)).collect()];
        let reference: Vec<Vec<_>> =
            vec![(0..64).step_by(2).map(|offset| make_psv(offset, 200)).collect()];

        let (out_a, matched_a, _) = run_dedup_split(&partitions, &reference, Some(11));
        let (out_b, matched_b, _) = run_dedup_split(&partitions, &reference, Some(11));
        let (_, matched_plain, _) = run_dedup_split(&partitions, &reference, None);

        assert_eq!((&out_a, &matched_a), (&out_b, &matched_b));
        // seed なしは入力順、seed ありは同じ集合を混ぜた順
        assert_eq!(matched_plain, (0..64).step_by(2).map(|k| make_psv(k, k)).collect::<Vec<_>>());
        assert_ne!(matched_a, matched_plain);
        assert_eq!(sorted(matched_a), matched_plain);
    }

    #[test]
    fn open_output_files_rejects_same_file_under_another_path() {
        let dir = TempDir::new().unwrap();
        let output = dir.path().join("o.bin");
        let dotted = dir.path().join(".").join("o.bin");
        assert!(open_output_files(&output, Some(&dotted), &[], &Cleanup::Keep).is_err());

        std::fs::write(&output, make_psv(1, 1)).unwrap();
        let link = dir.path().join("link.bin");
        std::fs::hard_link(&output, &link).unwrap();
        let err = open_output_files(&output, Some(&link), &[], &Cleanup::Keep).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("same file") || message.contains("同じファイル"), "{message}");
        // 切り詰める前に止まる
        assert_eq!(std::fs::read(&output).unwrap(), make_psv(1, 1));

        let other = dir.path().join("m.bin");
        assert_eq!(open_output_files(&output, Some(&other), &[], &Cleanup::Keep).unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn open_output_files_accepts_dev_null_as_matched_output() {
        let dir = TempDir::new().unwrap();
        let output = dir.path().join("o.bin");
        std::fs::write(&output, make_psv(1, 1)).unwrap();
        let files =
            open_output_files(&output, Some(Path::new("/dev/null")), &[], &Cleanup::Keep).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(std::fs::metadata(&output).unwrap().len(), 0);
        assert!(check_matched_output_location(&output, Path::new("/dev/null"), false).is_ok());
        assert!(check_matched_output_location(Path::new("/dev/null"), &output, false).is_ok());
    }

    #[test]
    fn matched_output_location_accepts_same_filesystem() {
        let dir = TempDir::new().unwrap();
        let output = dir.path().join("o.bin");
        let matched = dir.path().join("new").join("deeper").join("m.bin");
        assert!(check_matched_output_location(&output, &matched, false).is_ok());
    }

    #[test]
    fn nearest_existing_ancestor_skips_missing_directories() {
        let dir = TempDir::new().unwrap();
        let deep = dir.path().join("a").join("b").join("out.bin");
        assert_eq!(nearest_existing_ancestor(&deep), dir.path());
        assert_eq!(nearest_existing_ancestor(&dir.path().join("out.bin")), dir.path());
    }

    #[test]
    fn matched_output_keeps_unmatched_output_identical_to_reference_mode() {
        let partitions: Vec<Vec<_>> = [0u8, 64]
            .into_iter()
            .map(|base| (0..32).map(|offset| make_psv(base + offset, offset)).collect())
            .collect();
        let reference: Vec<Vec<_>> = [0u8, 64]
            .into_iter()
            .map(|base| (0..32).step_by(3).map(|offset| make_psv(base + offset, 200)).collect())
            .collect();

        let plain = run_dedup_partitions(&partitions, Some(&reference), Some(7));
        let (output, matched, _) = run_dedup_split(&partitions, &reference, Some(7));
        assert_eq!(output, plain);

        let all: Vec<_> = partitions.iter().flatten().copied().collect();
        let mut union = output.clone();
        union.extend(matched.iter().copied());
        assert_eq!(sorted(union), sorted(all));
        assert!(matched.iter().all(|record| (record[0] % 64) % 3 == 0));
    }

    fn run_dedup(records: &[[u8; PSV_SIZE]], shuffle_seed: Option<u64>) -> Vec<[u8; PSV_SIZE]> {
        run_dedup_partitions(&[records.to_vec()], None, shuffle_seed)
    }

    fn sorted(mut records: Vec<[u8; PSV_SIZE]>) -> Vec<[u8; PSV_SIZE]> {
        records.sort_unstable();
        records
    }

    #[test]
    fn shuffle_same_seed_is_byte_deterministic_across_partitions() {
        let partitions: Vec<Vec<_>> = [0u8, 64]
            .into_iter()
            .map(|base| (0..32).map(|offset| make_psv(base + offset, offset)).collect())
            .collect();

        let first = run_dedup_partitions(&partitions, None, Some(42));
        let second = run_dedup_partitions(&partitions, None, Some(42));

        assert_eq!(first, second);
        let first_order: Vec<_> = first[..32].iter().map(|record| record[SFEN_SIZE]).collect();
        let second_order: Vec<_> = first[32..].iter().map(|record| record[SFEN_SIZE]).collect();
        assert_ne!(first_order, second_order);
    }

    #[test]
    fn rng_golden_vectors_include_partition_index() {
        let mut partition_0 = Xoshiro256PlusPlus::from_seed_and_partition(42, 0);
        assert_eq!(
            std::array::from_fn::<_, 4, _>(|_| partition_0.next_u64()),
            [
                15_021_278_609_987_233_951,
                5_881_210_131_331_364_753,
                18_149_643_915_985_481_100,
                12_933_668_939_759_105_464,
            ]
        );

        let mut partition_1 = Xoshiro256PlusPlus::from_seed_and_partition(42, 1);
        assert_eq!(
            std::array::from_fn::<_, 4, _>(|_| partition_1.next_u64()),
            [
                10_223_986_022_227_093_464,
                15_122_917_447_189_544_937,
                17_379_014_863_014_967_558,
                1_955_285_833_234_038_687,
            ]
        );
    }

    #[test]
    fn rng_index_one_is_zero() {
        let mut rng = Xoshiro256PlusPlus::from_seed_and_partition(42, 0);
        assert_eq!(rng.index(1), 0);
    }

    #[test]
    fn shuffle_different_seeds_change_order_but_not_multiset() {
        let input: Vec<_> = (0..32).map(|key| make_psv(key, key.wrapping_add(1))).collect();

        let first = run_dedup(&input, Some(1));
        let second = run_dedup(&input, Some(2));

        assert_ne!(first, second);
        assert_eq!(sorted(first), sorted(second));
    }

    #[test]
    fn shuffle_preserves_first_wins_with_reference_and_input_duplicates() {
        let reference = vec![vec![make_psv(1, 1)]];
        let input = vec![
            make_psv(1, 10),
            make_psv(2, 20),
            make_psv(1, 99),
            make_psv(3, 30),
            make_psv(2, 98),
        ];

        let unshuffled = run_dedup_partitions(std::slice::from_ref(&input), Some(&reference), None);
        let shuffled = run_dedup_partitions(&[input], Some(&reference), Some(7));
        let expected = sorted(vec![make_psv(2, 20), make_psv(3, 30)]);

        assert!(!shuffled.iter().any(|record| record[..SFEN_SIZE] == [1; SFEN_SIZE]));
        assert_eq!(sorted(unshuffled), expected);
        assert_eq!(sorted(shuffled), expected);
    }

    #[test]
    fn resource_estimate_adds_shuffle_buffer() {
        let unshuffled = estimate_resources(400, 4_000, 4, 64 * 1024, false);
        let shuffled = estimate_resources(400, 4_000, 4, 64 * 1024, true);

        assert_eq!(shuffled.phase2_shuffle_buffer_bytes, 1_200);
        assert_eq!(
            shuffled.phase2_peak_memory_bytes,
            unshuffled.phase2_peak_memory_bytes + shuffled.phase2_shuffle_buffer_bytes
        );
    }

    #[test]
    fn partition_only_rejects_shuffle_seed() {
        let args = Args::try_parse_from([
            "psv_dedup_partition",
            "--partition-only",
            "--shuffle-seed",
            "42",
        ])
        .unwrap();

        let err = validate_args(&args).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("--partition-only"));
    }

    #[test]
    fn matched_output_requires_reference_and_phase2() {
        let cases: [(&[&str], &str); 3] = [
            (
                &[
                    "--input",
                    "in.bin",
                    "--output",
                    "out.bin",
                    "--matched-output",
                    "m.bin",
                ],
                "--reference",
            ),
            (
                &[
                    "--partition-only",
                    "--input",
                    "in.bin",
                    "--matched-output",
                    "m.bin",
                ],
                "--partition-only",
            ),
            (
                &[
                    "--reference",
                    "r.bin",
                    "--input",
                    "in.bin",
                    "--output",
                    "o.bin",
                    "--matched-output",
                    "o.bin",
                ],
                "同じパス",
            ),
        ];
        for (extra, expected) in cases {
            let args = Args::try_parse_from(
                std::iter::once("psv_dedup_partition").chain(extra.iter().copied()),
            )
            .unwrap();
            let err = validate_args(&args).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[test]
    fn same_fs_headroom_without_keep_temp_is_peak_partition_only() {
        let estimate = estimate_resources(400, 4_000, 4, 64 * 1024, false);

        assert_eq!(same_fs_output_headroom_bytes(&estimate, false), 1_200);
    }

    #[test]
    fn same_fs_headroom_with_keep_temp_is_full_output() {
        let estimate = estimate_resources(400, 4_000, 4, 64 * 1024, false);

        assert_eq!(same_fs_output_headroom_bytes(&estimate, true), 4_000);
    }

    #[test]
    fn dedup_only_same_fs_uses_headroom_not_full_output() {
        let estimate = estimate_resources(400, 4_000, 4, 64 * 1024, false);

        assert_eq!(output_disk_required_bytes(&estimate, true, true, false), 1_260);
        assert_eq!(output_disk_required_bytes(&estimate, false, true, false), 4_200);
    }

    #[test]
    fn dedup_only_preflight_ignores_phase1_buffer_memory() {
        let dir = TempDir::new().unwrap();
        let output = dir.path().join("output.bin");
        let estimate = estimate_resources(0, 0, 1, 1 << 30, false);

        preflight_check_with_available_memory(
            &estimate,
            dir.path(),
            Some(&output),
            true,
            false,
            false,
            Some(1 << 30),
        )
        .unwrap();
    }

    #[test]
    fn partition_buffer_auto_size_uses_memory_aware_budget_and_clamps() {
        assert_eq!(resolve_partition_buffer_kb(None, 1, None), 16 * 1024);
        assert_eq!(resolve_partition_buffer_kb(None, 1024, None), 1024);
        assert_eq!(resolve_partition_buffer_kb(None, 32 * 1024, None), 64);
        assert_eq!(resolve_partition_buffer_kb(None, 1024, Some(1 << 30)), 512);
        assert_eq!(resolve_partition_buffer_kb(None, 1024, Some(128 << 20)), 64);
        assert_eq!(resolve_partition_buffer_kb(Some(8192), 1024, Some(1)), 8192);
    }

    #[test]
    fn low_memory_auto_buffer_preserves_small_job_preflight() {
        let dir = TempDir::new().unwrap();
        let available_memory = 1 << 30;
        let partitions = 1024;
        let buffer_kb = resolve_partition_buffer_kb(None, partitions, Some(available_memory));
        let estimate = estimate_resources(0, PSV_SIZE as u64, partitions, buffer_kb * 1024, false);

        preflight_check_with_available_memory(
            &estimate,
            dir.path(),
            None,
            false,
            true,
            false,
            Some(available_memory),
        )
        .unwrap();
        assert_eq!(estimate.phase1_memory_bytes, 512 << 20);
    }

    #[test]
    fn partition_and_dedup_output_is_independent_of_buffer_size() {
        let make_psv = |sfen_seed: u32, payload: u8| -> [u8; PSV_SIZE] {
            let mut buf = [payload; PSV_SIZE];
            buf[..4].copy_from_slice(&sfen_seed.to_le_bytes());
            for (i, b) in buf[4..SFEN_SIZE].iter_mut().enumerate() {
                *b = i as u8;
            }
            buf
        };
        let mut records: Vec<_> = (0..2_000).map(|i| make_psv(i, (i % 251) as u8)).collect();
        let small_buffer_bytes = 64 * 1024;
        let first_record_after_flush = small_buffer_bytes / PSV_SIZE;
        records[first_record_after_flush - 1] = make_psv(9_000, 0xa1);
        records[first_record_after_flush] = make_psv(9_001, 0xb2);
        records[first_record_after_flush + 1] = make_psv(9_000, 0xc3);
        assert!(records.len() * PSV_SIZE > small_buffer_bytes);
        let workdir = TempDir::new().unwrap();
        let input = workdir.path().join("input.bin");
        {
            let mut file = File::create(&input).unwrap();
            for record in &records {
                file.write_all(record).unwrap();
            }
        }

        let small_dir = workdir.path().join("small");
        let large_dir = workdir.path().join("large");
        let small_partitions = small_dir.join(INPUT_SUBDIR);
        let large_partitions = large_dir.join(INPUT_SUBDIR);
        let num_partitions = 1;

        partition_files_into(
            "input",
            std::slice::from_ref(&input),
            &small_partitions,
            num_partitions,
            small_buffer_bytes,
            0,
            false,
            false,
        )
        .unwrap();
        partition_files_into(
            "input",
            std::slice::from_ref(&input),
            &large_partitions,
            num_partitions,
            8 * 1024 * 1024,
            0,
            false,
            false,
        )
        .unwrap();

        for partition in 0..num_partitions {
            let small =
                std::fs::read(small_partitions.join(partition_filename(partition))).unwrap();
            let large =
                std::fs::read(large_partitions.join(partition_filename(partition))).unwrap();
            assert_eq!(small, large, "partition {partition} differs");
        }

        let small_output = small_dir.join("output.bin");
        let large_output = large_dir.join("output.bin");
        deduplicate_partitions(
            &small_partitions,
            None,
            num_partitions,
            &small_output,
            None,
            Cleanup::Keep,
            None,
        )
        .unwrap();
        deduplicate_partitions(
            &large_partitions,
            None,
            num_partitions,
            &large_output,
            None,
            Cleanup::Keep,
            None,
        )
        .unwrap();

        assert_eq!(std::fs::read(small_output).unwrap(), std::fs::read(large_output).unwrap());
    }

    #[test]
    fn detect_partition_count_rejects_missing_partition() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join(partition_filename(0)), []).unwrap();
        std::fs::write(dir.path().join(partition_filename(2)), []).unwrap();

        let err = detect_partition_count(dir.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("欠損"));
    }

    #[test]
    fn has_any_partition_file_distinguishes_empty_and_populated() {
        let dir = TempDir::new().unwrap();
        assert!(!has_any_partition_file(dir.path()).unwrap());

        // partition と無関係な名前のファイルは無視
        std::fs::write(dir.path().join("not_a_partition.bin"), []).unwrap();
        assert!(!has_any_partition_file(dir.path()).unwrap());

        // 空の partition ファイルは「過去失敗の残骸」とみなして false (再試行を許容)
        std::fs::write(dir.path().join(partition_filename(0)), []).unwrap();
        std::fs::write(dir.path().join(partition_filename(1)), []).unwrap();
        assert!(!has_any_partition_file(dir.path()).unwrap());

        // 1 バイトでもデータがあれば「取り込み済み」とみなして true
        std::fs::write(dir.path().join(partition_filename(0)), b"x").unwrap();
        assert!(has_any_partition_file(dir.path()).unwrap());
    }

    #[test]
    fn read_psv_record_distinguishes_clean_eof_from_short_record() {
        let mut buf = [0u8; PSV_SIZE];
        let input = Path::new("input.bin");

        let mut empty = Cursor::new(Vec::<u8>::new());
        assert!(!read_psv_record(&mut empty, &mut buf, input).unwrap());

        let mut full = Cursor::new(vec![7u8; PSV_SIZE]);
        assert!(read_psv_record(&mut full, &mut buf, input).unwrap());
        assert_eq!(buf, [7u8; PSV_SIZE]);

        let mut short = Cursor::new(vec![1u8; PSV_SIZE - 1]);
        let err = read_psv_record(&mut short, &mut buf, input).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// `--partition-only` を 2 回繰り返した結果が、1 回の通常 Phase1 と同等になる。
    /// (append モードが正しく動き、ハッシュ振り分けが安定していることを確認)
    #[test]
    fn partition_only_append_matches_single_pass() {
        // 4 種類の PSV レコード (sfen 部分だけ違えば良い)
        let make_psv = |seed: u8| -> [u8; PSV_SIZE] {
            let mut buf = [0u8; PSV_SIZE];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = seed.wrapping_add(i as u8);
            }
            buf
        };
        let recs: Vec<[u8; PSV_SIZE]> = (0..16u8).map(make_psv).collect();

        // ファイル A, B に 8 件ずつ書く
        let workdir = TempDir::new().unwrap();
        let file_a = workdir.path().join("a.bin");
        let file_b = workdir.path().join("b.bin");
        {
            let mut f = File::create(&file_a).unwrap();
            for r in &recs[..8] {
                f.write_all(r).unwrap();
            }
            let mut f = File::create(&file_b).unwrap();
            for r in &recs[8..] {
                f.write_all(r).unwrap();
            }
        }

        // 経路 1: 1 回 Phase1 で a, b を一度に振り分け (truncate モード)
        let single_dir = TempDir::new().unwrap();
        let single_subdir = single_dir.path().join(INPUT_SUBDIR);
        partition_files_into(
            "input",
            &[file_a.clone(), file_b.clone()],
            &single_subdir,
            4,
            64 * 1024,
            0,
            false,
            false,
        )
        .unwrap();

        // 経路 2: --partition-only 風に a, b を別々に append
        let multi_dir = TempDir::new().unwrap();
        let multi_subdir = multi_dir.path().join(INPUT_SUBDIR);
        partition_files_into(
            "input",
            std::slice::from_ref(&file_a),
            &multi_subdir,
            4,
            64 * 1024,
            0,
            true,
            false,
        )
        .unwrap();
        partition_files_into(
            "input",
            std::slice::from_ref(&file_b),
            &multi_subdir,
            4,
            64 * 1024,
            0,
            true,
            false,
        )
        .unwrap();

        // 各 partition のバイト列が完全一致すること
        for i in 0..4 {
            let single = std::fs::read(single_subdir.join(partition_filename(i))).unwrap();
            let multi = std::fs::read(multi_subdir.join(partition_filename(i))).unwrap();
            assert_eq!(single, multi, "partition {i} mismatch between single-pass and append");
        }
    }

    #[test]
    fn partition_files_deletes_inputs_only_after_successful_flush() {
        let make_psv = |seed: u8| -> [u8; PSV_SIZE] {
            let mut buf = [0u8; PSV_SIZE];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = seed.wrapping_add(i as u8);
            }
            buf
        };

        let workdir = TempDir::new().unwrap();
        let file_a = workdir.path().join("a.bin");
        let file_b = workdir.path().join("b.bin");
        {
            let mut f = File::create(&file_a).unwrap();
            f.write_all(&make_psv(1)).unwrap();
            let mut f = File::create(&file_b).unwrap();
            f.write_all(&make_psv(2)).unwrap();
        }

        let temp_dir = TempDir::new().unwrap();
        let input_subdir = temp_dir.path().join(INPUT_SUBDIR);
        let records = partition_files_into(
            "input",
            &[file_a.clone(), file_b.clone()],
            &input_subdir,
            4,
            64 * 1024,
            0,
            true,
            true,
        )
        .unwrap();

        assert_eq!(records, 2);
        assert!(!file_a.exists());
        assert!(!file_b.exists());
        assert_eq!(sum_existing_partition_bytes(&input_subdir).unwrap(), 2 * PSV_SIZE as u64);
    }

    #[test]
    fn partition_files_keeps_invalid_input_when_delete_requested() {
        let workdir = TempDir::new().unwrap();
        let input = workdir.path().join("broken.bin");
        std::fs::write(&input, [1u8; PSV_SIZE - 1]).unwrap();

        let temp_dir = TempDir::new().unwrap();
        let err = partition_files_into(
            "input",
            std::slice::from_ref(&input),
            &temp_dir.path().join(INPUT_SUBDIR),
            4,
            64 * 1024,
            0,
            true,
            true,
        )
        .unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(input.exists());
    }
}
