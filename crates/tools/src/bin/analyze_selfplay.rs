/// 自己対局ログの集計ツール
///
/// 使い方:
///   # 明示的なファイルパス指定
///   analyze_selfplay file1.jsonl file2.jsonl
///
///   # glob展開はシェル側で行う
///   analyze_selfplay runs/selfplay/20260206-14*.jsonl
///
///   # JSON出力モード
///   analyze_selfplay --json file1.jsonl file2.jsonl
use rshogi_csa_client::jsonl::{is_csa_jsonl, is_incomplete_result};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde::{Deserialize, Serialize};

use tools::job_cli::{
    self, ArgSpec, ErrorCode, Invocation, Job, Outcome, ProgressUnit, ResumeMode, Role, Section,
    ToolSpec, Unit, Validation,
};
use tools::selfplay::{CONTROL_HISTORY_FILE_NAME, ENGINE_INIT_FILE_NAME};
use tools::sprt::{Penta, SprtMetaLog, SprtParameters, SprtStopLog, collect_sprt_penta, judge};

#[path = "analyze_selfplay/adjudication_sweep.rs"]
mod adjudication_sweep;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(about = "自己対局ログの集計")]
struct Cli {
    /// 集計対象の JSONL ファイルまたは run ディレクトリ（複数指定可）
    #[arg(required = true)]
    files: Vec<String>,

    /// JSON出力モード
    #[arg(long)]
    json: bool,

    /// 開始局面ごとの先後別成績・所要時間・手順数を表示する。
    #[arg(long)]
    by_startpos: bool,

    /// 不完全入力の部分集計でも終了コードを成功にする。SPRT 採否は常に invalid。
    #[arg(long)]
    allow_partial: bool,

    /// SPRT post-hoc 判定表示を有効化。
    /// ラベルは CLI → meta の SPRT 情報 → meta のラベル情報（base_label 記録 /
    /// "base" を含むラベル名等）の順で自動推定し、推定時は根拠を表示する。
    /// 数値パラメータは CLI → meta → ハードコード fallback
    /// (nelo0=0, nelo1=5, alpha=0.05, beta=0.05) の順で解決する。
    #[arg(long, default_value_t = false)]
    sprt: bool,

    /// H1 側（challenger / test）のラベル。未指定時は meta から推定。
    #[arg(long)]
    sprt_test_label: Option<String>,

    /// H0 側（base）のラベル。未指定時は meta から推定。
    #[arg(long)]
    sprt_base_label: Option<String>,

    /// H0 仮説の正規化 Elo。未指定時は meta → ハードコード fallback (0.0) の順で解決。
    /// 負値も `--sprt-nelo0 -10` の形で受け付ける。
    #[arg(long, allow_negative_numbers = true)]
    sprt_nelo0: Option<f64>,

    /// H1 仮説の正規化 Elo。未指定時は meta → ハードコード fallback (5.0) の順で解決。
    /// 負値もスペース区切りで受け付ける（例: `--sprt-nelo0 -20 --sprt-nelo1 -5`。nelo0 < nelo1 必須）。
    #[arg(long, allow_negative_numbers = true)]
    sprt_nelo1: Option<f64>,

    /// 第一種過誤率 α。未指定時は meta → ハードコード fallback (0.05) の順で解決。
    #[arg(long)]
    sprt_alpha: Option<f64>,

    /// 第二種過誤率 β。未指定時は meta → ハードコード fallback (0.05) の順で解決。
    #[arg(long)]
    sprt_beta: Option<f64>,

    /// 両側の評価の一致による裁定 (tournament / spsa の `--adjudicate-agreement`) を記録済みの対局に
    /// 当てはめ、閾値と手数の組ごとに食い違いの率と縮む手数の割合を出す。通常の集計は行わない。
    #[arg(long)]
    adjudication_sweep: bool,

    /// `--adjudication-sweep` の閾値 X (cp、カンマ区切り)。
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "500,600,700,800,900,1000"
    )]
    sweep_scores: Vec<i32>,

    /// `--adjudication-sweep` の各側の連続手数 N (カンマ区切り)。
    #[arg(long, value_delimiter = ',', default_value = "2,3,4,6,8")]
    sweep_movecounts: Vec<u32>,
}

const JOB_SPEC: ToolSpec = ToolSpec {
    name: "analyze_selfplay",
    resume_mode: ResumeMode::None,
    resume_args: &[],
    args: &[
        ArgSpec::new("files")
            .role(Role::InputPath)
            .file_kinds(&["jsonl"])
            .section(Section::Io),
        ArgSpec::new("json").section(Section::Basic),
        ArgSpec::new("by_startpos").section(Section::Basic),
        ArgSpec::new("allow_partial"),
        ArgSpec::new("sprt").section(Section::Basic),
        ArgSpec::new("sprt_test_label"),
        ArgSpec::new("sprt_base_label"),
        ArgSpec::new("sprt_nelo0"),
        ArgSpec::new("sprt_nelo1"),
        ArgSpec::new("sprt_alpha").range(Some(0.0), Some(1.0)),
        ArgSpec::new("sprt_beta").range(Some(0.0), Some(1.0)),
        ArgSpec::new("adjudication_sweep"),
        ArgSpec::new("sweep_scores").unit(Unit::Cp).format_hint("500,600,700"),
        ArgSpec::new("sweep_movecounts").format_hint("2,3,4"),
    ],
};

// ---------------------------------------------------------------------------
// JSONL読み取り用の構造体（デシリアライズのみ）
// ---------------------------------------------------------------------------

/// 通常JSONLのmeta行
#[derive(Deserialize)]
struct MetaLog {
    #[serde(default)]
    source: Option<String>,
    settings: MetaSettings,
    engine_cmd: EngineCommandMeta,
    /// tournament.rs が base-vs-N モード（--base-label）時のみ出力。
    /// SPRT post-hoc のラベル役割（base / test）推定に使う。
    #[serde(default)]
    base_label: Option<String>,
    /// tournament.rs が --sprt 実行時のみ出力。未指定時のラベル自動推定に使う。
    #[serde(default)]
    sprt: Option<SprtMetaLog>,
}

#[derive(Deserialize)]
struct MetaSettings {
    games: u32,
    #[serde(default)]
    single_game: bool,
}

#[derive(Deserialize)]
struct EngineCommandMeta {
    #[serde(default)]
    note: Option<String>,
    path_black: String,
    path_white: String,
    #[serde(default)]
    label_black: Option<String>,
    #[serde(default)]
    label_white: Option<String>,
}

/// 通常JSONLのresult行
#[derive(Clone, Deserialize)]
struct ResultLog {
    #[serde(default)]
    game_id: Option<u32>,
    #[serde(default)]
    startpos_idx: Option<usize>,
    #[serde(default)]
    startpos: Option<String>,
    #[serde(default)]
    startpos_name: Option<String>,
    #[serde(skip)]
    moves: StartposMoves,
    #[serde(default)]
    reason: Option<String>,
    outcome: String,
    /// 勝者のエンジンラベル（tournament.rs が出力、旧形式では None）
    #[serde(default)]
    winner: Option<String>,
    #[serde(default)]
    plies: u32,
    /// SPRT post-hoc 解析用の追加メタ（tournament.rs が出力、旧形式では None）
    #[serde(default)]
    pair_index: Option<u32>,
    #[serde(default)]
    pair_slot: Option<u32>,
    #[serde(default)]
    attempt: u32,
    #[serde(default)]
    error: Option<bool>,
}

/// 通常JSONLのmove行
#[derive(Deserialize)]
struct MoveLog {
    #[serde(default)]
    move_usi: Option<String>,
    game_id: u32,
    ply: u32,
    side_to_move: String,
    engine: String,
    elapsed_ms: u64,
    think_limit_ms: u64,
    timed_out: bool,
    #[serde(default)]
    eval: Option<MoveEval>,
}

#[derive(Deserialize)]
struct MoveEval {
    #[serde(default)]
    nps: Option<u64>,
    #[serde(default)]
    depth: Option<u32>,
    #[serde(default)]
    seldepth: Option<u32>,
    #[serde(default)]
    nodes: Option<u64>,
}

/// summary JSONLの行
#[derive(Deserialize)]
struct SummaryLog {
    total_games: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    engine_black: EngineSummary,
    engine_white: EngineSummary,
}

#[derive(Deserialize)]
struct EngineSummary {
    path: String,
}

// ---------------------------------------------------------------------------
// 集計用の構造体
// ---------------------------------------------------------------------------

/// 1ファイルのパース結果
struct FileResult {
    black: String,
    white: String,
    games: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    done: u32,
    /// meta.black エンジンが先手として対局した数・勝数
    a_sente_games: u32,
    a_sente_wins: u32,
    /// meta.white エンジンが先手として対局した数・勝数
    b_sente_games: u32,
    b_sente_wins: u32,
    retry: RetryAnalysisStats,
    extra: FileExtraStats,
}

#[derive(Clone, Copy, Default)]
struct RetryAnalysisStats {
    error_games: u32,
    error_pairs: u32,
    retried_pairs: u32,
    exhausted_pairs: u32,
}

/// 各対局の move 行を捨てながら保持する、集計に必要な情報。
#[derive(Clone)]
struct StartposMoves {
    elapsed_ms: u64,
    // USI から生成した Move は上位16bitの駒情報を持たない。
    prefix: [u16; 40],
    prefix_len: usize,
}

impl Default for StartposMoves {
    fn default() -> Self {
        Self {
            elapsed_ms: 0,
            prefix: [0; 40],
            prefix_len: 0,
        }
    }
}

impl StartposMoves {
    fn record_prefix<const N: usize>(&self, plies: u32, prefixes: &mut BTreeSet<[u16; N]>) -> u64 {
        if plies as usize >= N && self.prefix_len >= N {
            prefixes.insert(std::array::from_fn(|i| self.prefix[i]));
            1
        } else {
            0
        }
    }
}

#[derive(Default)]
struct StartposRow {
    names: BTreeSet<String>,
    games: u64,
    black_wins: u64,
    white_wins: u64,
    draws: u64,
    reasons: BTreeMap<String, u64>,
    plies: u64,
    elapsed_ms: u64,
    prefixes10: BTreeSet<[u16; 10]>,
    prefixes20: BTreeSet<[u16; 20]>,
    prefixes40: BTreeSet<[u16; 40]>,
    prefix_games: [u64; 3],
}

impl StartposRow {
    fn prefix_counts(&self) -> [usize; 3] {
        [
            self.prefixes10.len(),
            self.prefixes20.len(),
            self.prefixes40.len(),
        ]
    }
}

#[derive(Default)]
struct StartposStats {
    rows: BTreeMap<String, StartposRow>,
    excluded_games: u64,
}

impl StartposStats {
    fn record(&mut self, result: &ResultLog) {
        let Some(startpos) = &result.startpos else {
            self.excluded_games += 1;
            return;
        };
        let row = self.rows.entry(startpos.clone()).or_default();
        if let Some(name) = &result.startpos_name {
            row.names.insert(name.clone());
        }
        row.games += 1;
        row.black_wins += u64::from(result.outcome == "black_win");
        row.white_wins += u64::from(result.outcome == "white_win");
        row.draws += u64::from(result.outcome == "draw");
        *row.reasons
            .entry(result.reason.clone().unwrap_or_else(|| "unknown".into()))
            .or_default() += 1;
        row.plies += u64::from(result.plies);
        row.elapsed_ms += result.moves.elapsed_ms;
        row.prefix_games[0] += result.moves.record_prefix(result.plies, &mut row.prefixes10);
        row.prefix_games[1] += result.moves.record_prefix(result.plies, &mut row.prefixes20);
        row.prefix_games[2] += result.moves.record_prefix(result.plies, &mut row.prefixes40);
    }

    fn merge(&mut self, other: Self) {
        self.excluded_games += other.excluded_games;
        for (position, src) in other.rows {
            let dst = self.rows.entry(position).or_default();
            dst.names.extend(src.names);
            dst.games += src.games;
            dst.black_wins += src.black_wins;
            dst.white_wins += src.white_wins;
            dst.draws += src.draws;
            dst.plies += src.plies;
            dst.elapsed_ms += src.elapsed_ms;
            for (reason, count) in src.reasons {
                *dst.reasons.entry(reason).or_default() += count;
            }
            dst.prefixes10.extend(src.prefixes10);
            dst.prefixes20.extend(src.prefixes20);
            dst.prefixes40.extend(src.prefixes40);
            for (dst_games, src_games) in dst.prefix_games.iter_mut().zip(src.prefix_games) {
                *dst_games += src_games;
            }
        }
    }

    fn json(&self) -> serde_json::Value {
        let rows: Vec<_> = self.rows.iter().map(|(position, row)| {
            let prefixes: Vec<_> = [10, 20, 40].into_iter().enumerate().map(|(i, plies)| {
                serde_json::json!({"plies": plies, "unique": row.prefix_counts()[i], "games": row.prefix_games[i]})
            }).collect();
            let mut value = serde_json::json!({"startpos": position, "games": row.games,
                "black_wins": row.black_wins, "white_wins": row.white_wins, "draws": row.draws,
                "black_score_rate": (row.black_wins as f64 + 0.5 * row.draws as f64) / row.games as f64,
                "reasons": row.reasons, "average_plies": average(row.plies, row.games),
                "average_seconds": average(row.elapsed_ms, row.games) / 1000.0, "prefixes": prefixes});
            if !row.names.is_empty() {
                value["startpos_name"] = row.names.iter().cloned().collect::<Vec<_>>().join(", ").into();
            }
            value
        }).collect();
        serde_json::json!({"excluded_games": self.excluded_games, "rows": rows})
    }

    fn print_text(&self) {
        println!("\n開始局面別集計（除外 {} 局）", self.excluded_games);
        for (i, position) in self.rows.keys().enumerate() {
            let names = &self.rows[position].names;
            let suffix = if names.is_empty() {
                String::new()
            } else {
                format!(" [{}]", names.iter().cloned().collect::<Vec<_>>().join(", "))
            };
            println!("{}: {}{}", i + 1, position, suffix);
        }
        println!(
            "番号 対局数 先手勝 後手勝 引分 先手得点率 平均手数 平均秒 10/20/40手の相異手順数/対象局数 終局理由"
        );
        for (i, row) in self.rows.values().enumerate() {
            println!(
                "{} {} {} {} {} {:.4} {:.2} {:.3} {}/{} {}/{} {}/{} {}",
                i + 1,
                row.games,
                row.black_wins,
                row.white_wins,
                row.draws,
                (row.black_wins as f64 + 0.5 * row.draws as f64) / row.games as f64,
                average(row.plies, row.games),
                average(row.elapsed_ms, row.games) / 1000.0,
                row.prefixes10.len(),
                row.prefix_games[0],
                row.prefixes20.len(),
                row.prefix_games[1],
                row.prefixes40.len(),
                row.prefix_games[2],
                row.reasons
                    .iter()
                    .map(|(reason, count)| format!("{reason}={count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
}

/// 対戦カード（先手, 後手）ごとの集計
#[derive(Default)]
struct MatchupStats {
    side_totals_unknown: bool,
    a_sente_total: u32,
    b_sente_total: u32,
    total: u32,
    done: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    files: u32,
    /// meta.black エンジンの先手対局数・先手勝ち数
    a_sente_games: u32,
    a_sente_wins: u32,
    /// meta.white エンジンの先手対局数・先手勝ち数
    b_sente_games: u32,
    b_sente_wins: u32,
}

/// エンジン別の集計
#[derive(Default)]
struct EngineStats {
    games: u32,
    wins: u32,
    losses: u32,
    draws: u32,
    /// 先手時の対局数・勝数
    sente_games: u32,
    sente_wins: u32,
    /// 後手時の対局数・勝数
    gote_games: u32,
    gote_wins: u32,
}

/// 直接対決の集計（先後合算、正規化済み）
#[derive(Default)]
struct HeadToHeadStats {
    side_totals_unknown: bool,
    left_sente_total: u32,
    left_gote_total: u32,
    done: u32,
    left_wins: u32,
    right_wins: u32,
    draws: u32,
    /// left エンジンの先手決着局数・先手勝数
    left_sente_games: u32,
    left_sente_wins: u32,
    /// left エンジンの後手決着局数・後手勝数
    left_gote_games: u32,
    left_gote_wins: u32,
}

#[derive(Default)]
struct FileExtraStats {
    side_totals_unknown: bool,
    a_sente_total: u32,
    b_sente_total: u32,
    single_game_kind: Option<&'static str>,
    by_startpos: Option<StartposStats>,
    incomplete_pairs: usize,
    reasons: BTreeMap<String, u32>,
    total_plies: u64,
    completed_games: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    engine_moves: BTreeMap<String, EngineMoveStats>,
}

#[derive(Default)]
struct ParsedGameStats {
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    a_sente_games: u32,
    a_sente_wins: u32,
    b_sente_games: u32,
    b_sente_wins: u32,
    extra: FileExtraStats,
}

fn record_valid_result(
    result: &ResultLog,
    black: &str,
    white: &str,
    meta_parsed: bool,
    slot: usize,
    stats: &mut ParsedGameStats,
) {
    if let Some(by_startpos) = &mut stats.extra.by_startpos {
        by_startpos.record(result);
    }
    if slot == 0 {
        stats.extra.a_sente_total += 1;
    } else {
        stats.extra.b_sente_total += 1;
    }
    stats.extra.completed_games += 1;
    stats.extra.total_plies += result.plies as u64;
    if result.outcome == "draw" {
        stats.draws += 1;
        stats.extra.draws += 1;
        return;
    }
    if let Some(winner) = tools::sprt::posthoc::result_winner_label(
        &result.outcome,
        result.winner.as_deref(),
        slot,
        black,
        white,
    ) {
        let winner_id = if meta_parsed && (black == winner || white == winner) {
            winner.to_owned()
        } else {
            extract_engine_id(winner)
        };
        if winner_id == black {
            stats.black_wins += 1;
        } else if winner_id == white {
            stats.white_wins += 1;
        }
        match result.outcome.as_str() {
            "black_win" => {
                stats.extra.black_wins += 1;
                if winner_id == black {
                    stats.a_sente_games += 1;
                    stats.a_sente_wins += 1;
                } else if winner_id == white {
                    stats.b_sente_games += 1;
                    stats.b_sente_wins += 1;
                }
            }
            "white_win" => {
                stats.extra.white_wins += 1;
                if winner_id == black {
                    stats.b_sente_games += 1;
                } else if winner_id == white {
                    stats.a_sente_games += 1;
                }
            }
            "draw" => stats.extra.draws += 1,
            _ => {}
        }
    }
}

#[derive(Default)]
struct EngineMoveStats {
    moves: u64,
    elapsed_ms_sum: u64,
    think_limit_ms_sum: u64,
    timed_out: u32,
    eval_nps_sum: u128,
    eval_nps_count: u64,
    eval_depth_sum: u64,
    eval_depth_count: u64,
    eval_seldepth_sum: u64,
    eval_seldepth_count: u64,
    eval_nodes_sum: u128,
    eval_nodes_count: u64,
    by_side: BTreeMap<String, MoveBucketStats>,
    by_ply_band: BTreeMap<String, MoveBucketStats>,
}

#[derive(Default, Clone)]
struct MoveBucketStats {
    moves: u64,
    elapsed_ms_sum: u64,
}

#[derive(Default)]
struct AggregatedExtraStats {
    input_issues: Vec<String>,
    reasons: BTreeMap<String, u32>,
    total_plies: u64,
    completed_games: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    retry: RetryAnalysisStats,
    engine_moves: BTreeMap<String, EngineMoveStats>,
}

/// JSON出力用
#[derive(Serialize)]
struct JsonOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    by_startpos: Option<serde_json::Value>,
    files: u32,
    progress: Progress,
    matchups: Vec<JsonMatchup>,
    engines: Vec<JsonEngine>,
    head_to_head: Vec<JsonHeadToHead>,
    extra: JsonExtra,
    #[serde(skip_serializing_if = "Option::is_none")]
    sprt: Option<SprtJsonOutput>,
}

#[derive(Serialize)]
struct Progress {
    done: u32,
    total: u32,
    percent: f64,
}

#[derive(Serialize)]
struct JsonMatchup {
    black: String,
    white: String,
    done: u32,
    total: u32,
    black_wins: u32,
    white_wins: u32,
    draws: u32,
    files: u32,
}

#[derive(Serialize)]
struct JsonEngine {
    id: String,
    games: u32,
    wins: u32,
    losses: u32,
    draws: u32,
    win_rate: f64,
}

#[derive(Serialize)]
struct JsonHeadToHead {
    engine_a: String,
    engine_b: String,
    done: u32,
    a_wins: u32,
    b_wins: u32,
    draws: u32,
    a_win_rate: f64,
    elo_diff: Option<f64>,
    elo_ci95: Option<f64>,
}

#[derive(Serialize)]
struct JsonExtra {
    reasons: BTreeMap<String, u32>,
    average_plies: f64,
    black_win_rate_decisive: f64,
    white_win_rate_decisive: f64,
    completed_games: u32,
    draws: u32,
    error_games: u32,
    error_pairs: u32,
    retried_pairs: u32,
    exhausted_pairs: u32,
    invalid: bool,
    input_issues: Vec<String>,
    engine_timing: Vec<JsonEngineTiming>,
}

#[derive(Serialize)]
struct JsonEngineTiming {
    id: String,
    moves: u64,
    average_elapsed_ms: f64,
    average_think_limit_ms: f64,
    timed_out: u32,
    average_nps: Option<f64>,
    average_depth: Option<f64>,
    average_seldepth: Option<f64>,
    average_nodes: Option<f64>,
    by_side: Vec<JsonTimingBucket>,
    by_ply_band: Vec<JsonTimingBucket>,
}

#[derive(Serialize)]
struct JsonTimingBucket {
    label: String,
    moves: u64,
    average_elapsed_ms: f64,
}

// ---------------------------------------------------------------------------
// エンジンID抽出
// ---------------------------------------------------------------------------

/// パスから `rshogi-usi-HASH` パターンのハッシュ部分（先頭8文字）を抽出する。
/// 該当しない場合はファイル名全体を返す。
fn extract_engine_id(path: &str) -> String {
    let filename = Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or(path);

    if let Some(rest) = filename.strip_prefix("rshogi-usi-") {
        // ハッシュ部分の先頭8文字を取る
        let hash: String = rest.chars().take(8).collect();
        if !hash.is_empty() {
            return hash;
        }
    }
    filename.to_string()
}

fn normalize_engine_name(name: &str, black: &str, white: &str, meta_parsed: bool) -> String {
    if meta_parsed && (name == black || name == white) {
        name.to_string()
    } else {
        extract_engine_id(name)
    }
}

fn ply_band_label(ply: u32) -> &'static str {
    match ply {
        1..=40 => "1-40",
        41..=80 => "41-80",
        81..=120 => "81-120",
        _ => "121+",
    }
}

fn update_move_bucket(stats: &mut MoveBucketStats, elapsed_ms: u64) {
    stats.moves += 1;
    stats.elapsed_ms_sum += elapsed_ms;
}

fn merge_engine_move_stats(dst: &mut EngineMoveStats, src: &EngineMoveStats) {
    dst.moves += src.moves;
    dst.elapsed_ms_sum += src.elapsed_ms_sum;
    dst.think_limit_ms_sum += src.think_limit_ms_sum;
    dst.timed_out += src.timed_out;
    dst.eval_nps_sum += src.eval_nps_sum;
    dst.eval_nps_count += src.eval_nps_count;
    dst.eval_depth_sum += src.eval_depth_sum;
    dst.eval_depth_count += src.eval_depth_count;
    dst.eval_seldepth_sum += src.eval_seldepth_sum;
    dst.eval_seldepth_count += src.eval_seldepth_count;
    dst.eval_nodes_sum += src.eval_nodes_sum;
    dst.eval_nodes_count += src.eval_nodes_count;
    for (label, bucket) in &src.by_side {
        let dst_bucket = dst.by_side.entry(label.clone()).or_default();
        dst_bucket.moves += bucket.moves;
        dst_bucket.elapsed_ms_sum += bucket.elapsed_ms_sum;
    }
    for (label, bucket) in &src.by_ply_band {
        let dst_bucket = dst.by_ply_band.entry(label.clone()).or_default();
        dst_bucket.moves += bucket.moves;
        dst_bucket.elapsed_ms_sum += bucket.elapsed_ms_sum;
    }
}

fn average(sum: u64, count: u64) -> f64 {
    if count == 0 {
        0.0
    } else {
        sum as f64 / count as f64
    }
}

// ---------------------------------------------------------------------------
// ファイルパース
// ---------------------------------------------------------------------------

fn parse_summary_file(path: &str) -> Result<FileResult> {
    let file =
        std::fs::File::open(path).with_context(|| format!("ファイルを開けません: {path}"))?;
    let reader = BufReader::new(file);

    // summary ファイルは通常1行
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let summary: SummaryLog =
            serde_json::from_str(&line).with_context(|| format!("JSONパースエラー: {path}"))?;
        let done = summary.black_wins + summary.white_wins + summary.draws;
        return Ok(FileResult {
            black: extract_engine_id(&summary.engine_black.path),
            white: extract_engine_id(&summary.engine_white.path),
            games: summary.total_games,
            black_wins: summary.black_wins,
            white_wins: summary.white_wins,
            draws: summary.draws,
            done,
            // summary形式では先後別情報なし
            a_sente_games: 0,
            a_sente_wins: 0,
            b_sente_games: 0,
            b_sente_wins: 0,
            retry: RetryAnalysisStats::default(),
            extra: FileExtraStats {
                side_totals_unknown: true,
                ..FileExtraStats::default()
            },
        });
    }
    bail!("空のsummaryファイル: {path}");
}

#[derive(Debug)]
struct InvalidSingleGameLog(&'static str);

impl std::fmt::Display for InvalidSingleGameLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}が不正です", self.0)
    }
}

impl std::error::Error for InvalidSingleGameLog {}

fn parse_normal_file(path: &str, by_startpos: bool) -> Result<FileResult> {
    let mut single_game_kind = None;
    let result = parse_normal_file_inner(path, by_startpos, &mut single_game_kind);
    if let Some(kind) = single_game_kind {
        result.context(InvalidSingleGameLog(kind))
    } else {
        result
    }
}

fn parse_normal_file_inner(
    path: &str,
    by_startpos: bool,
    single_game_kind: &mut Option<&'static str>,
) -> Result<FileResult> {
    let file =
        std::fs::File::open(path).with_context(|| format!("ファイルを開けません: {path}"))?;
    let reader = BufReader::new(file);

    let mut games: u32 = 0;
    let mut black = String::new();
    let mut white = String::new();
    let mut meta_parsed = false;
    let mut legacy_csa = false;
    let mut stats = ParsedGameStats::default();
    stats.extra.by_startpos = by_startpos.then(StartposStats::default);
    let start_positions: Vec<String> = if by_startpos {
        let meta = Path::new(path).parent().unwrap_or(Path::new(".")).join("meta.json");
        std::fs::read(meta)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|meta| serde_json::from_value(meta["start_positions"].clone()).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut game_moves: BTreeMap<u32, StartposMoves> = BTreeMap::new();
    let mut pair_buffer = tools::tournament_pairs::ResultPairs::default();
    let mut seq = 0u32;
    let mut error_pairs = HashSet::new();
    let mut retried_pairs = HashSet::new();
    let mut exhausted_pairs = HashSet::new();
    let mut error_games = 0u32;

    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let value: serde_json::Value =
            serde_json::from_str(trimmed).with_context(|| format!("JSONパースエラー: {path}"))?;
        if !meta_parsed && value["type"] == "meta" {
            let meta: MetaLog = serde_json::from_value(value)
                .with_context(|| format!("metaパースエラー: {path}"))?;
            games = meta.settings.games;
            legacy_csa = meta.source.is_none() && !meta.settings.single_game;
            *single_game_kind = if meta.settings.single_game {
                Some("tournament 単局ログ")
            } else if is_csa_jsonl(meta.source.as_deref(), meta.engine_cmd.note.as_deref()) {
                Some("CSA単局ログ")
            } else {
                None
            };
            stats.extra.single_game_kind = *single_game_kind;
            if let Some(kind) = *single_game_kind
                && games != 1
            {
                bail!("{kind}のsettings.gamesは1である必要があります: {path}");
            }
            black = meta
                .engine_cmd
                .label_black
                .unwrap_or_else(|| extract_engine_id(&meta.engine_cmd.path_black));
            white = meta
                .engine_cmd
                .label_white
                .unwrap_or_else(|| extract_engine_id(&meta.engine_cmd.path_white));
            meta_parsed = true;
        } else if value["type"] == "move" {
            let mv: MoveLog = serde_json::from_value(value)
                .with_context(|| format!("moveパースエラー: {path}"))?;
            if by_startpos {
                let moves = game_moves.entry(mv.game_id).or_default();
                moves.elapsed_ms += mv.elapsed_ms;
                // 対局内 ply が連続した先頭40手だけを保持する。resign 等は手順に含めない。
                if !mv.timed_out
                    && moves.prefix_len < 40
                    && mv.ply as usize == moves.prefix_len + 1
                    && let Some(usi) = &mv.move_usi
                    && let Some(mv) = rshogi_core::types::Move::from_usi(usi)
                    && (mv.is_normal() || mv.is_pass())
                {
                    moves.prefix[moves.prefix_len] = mv.raw();
                    moves.prefix_len += 1;
                }
            }
            let engine_name = normalize_engine_name(&mv.engine, &black, &white, meta_parsed);
            let engine_stats = stats.extra.engine_moves.entry(engine_name).or_default();
            engine_stats.moves += 1;
            engine_stats.elapsed_ms_sum += mv.elapsed_ms;
            engine_stats.think_limit_ms_sum += mv.think_limit_ms;
            if mv.timed_out {
                engine_stats.timed_out += 1;
            }
            if let Some(eval) = mv.eval {
                if let Some(nps) = eval.nps {
                    engine_stats.eval_nps_sum += nps as u128;
                    engine_stats.eval_nps_count += 1;
                }
                if let Some(depth) = eval.depth {
                    engine_stats.eval_depth_sum += depth as u64;
                    engine_stats.eval_depth_count += 1;
                }
                if let Some(seldepth) = eval.seldepth {
                    engine_stats.eval_seldepth_sum += seldepth as u64;
                    engine_stats.eval_seldepth_count += 1;
                }
                if let Some(nodes) = eval.nodes {
                    engine_stats.eval_nodes_sum += nodes as u128;
                    engine_stats.eval_nodes_count += 1;
                }
            }
            update_move_bucket(
                engine_stats.by_side.entry(mv.side_to_move).or_default(),
                mv.elapsed_ms,
            );
            update_move_bucket(
                engine_stats.by_ply_band.entry(ply_band_label(mv.ply).to_string()).or_default(),
                mv.elapsed_ms,
            );
        } else if value["type"] == "result" {
            let mut result: ResultLog = serde_json::from_value(value)
                .with_context(|| format!("resultパースエラー: {path}"))?;
            if by_startpos {
                if result.startpos.is_none() {
                    result.startpos =
                        result.startpos_idx.and_then(|idx| start_positions.get(idx).cloned());
                }
                result.moves =
                    result.game_id.and_then(|id| game_moves.remove(&id)).unwrap_or_default();
            }
            let reason = match result.reason.as_deref() {
                Some(reason) if reason.starts_with("error") => "error",
                Some(reason) => reason,
                None => "unknown",
            };
            *stats.extra.reasons.entry(reason.to_string()).or_default() += 1;
            if let Some(kind) = *single_game_kind {
                if is_incomplete_result(true, &result.outcome, result.reason.as_deref()) {
                    bail!("{kind}は未決です: {path}");
                }
                if seq != 0
                    || result.pair_index.is_some()
                    || result.pair_slot.is_some()
                    || result.attempt != 0
                    || result.error.unwrap_or(false)
                    || !matches!(result.outcome.as_str(), "black_win" | "white_win" | "draw")
                {
                    bail!("{kind}のresultが重複または不正です: {path}");
                }
                if black == white {
                    bail!("{kind}の先後ラベルが衝突しています: {path}");
                }
                if result.outcome != "draw" {
                    let expected = if result.outcome == "black_win" {
                        &black
                    } else {
                        &white
                    };
                    if let Some(winner) = &result.winner
                        && winner != expected
                        && !(legacy_csa
                            && rshogi_csa_client::jsonl::sanitize_for_filename(winner) == *expected)
                    {
                        bail!("{kind}のwinnerとoutcomeが一致しません: {path}");
                    }
                    result.winner = Some(expected.clone());
                }
                seq += 1;
                record_valid_result(&result, &black, &white, meta_parsed, 0, &mut stats);
                continue;
            }
            let pair_index = result.pair_index.unwrap_or(seq / 2);
            let slot = result.pair_slot.unwrap_or(seq % 2).min(1) as usize;
            seq += 1;
            if result.error.unwrap_or(false) {
                error_games += 1;
                error_pairs.insert(pair_index);
            }
            if result.attempt > 0 {
                retried_pairs.insert(pair_index);
            }
            let key = (pair_index, result.attempt);
            if let Some(completed) = pair_buffer.push(Path::new(path), key, slot, result) {
                let has_error = completed.iter().any(|game| game.error.unwrap_or(false));
                if has_error {
                    if key.1 >= 2 {
                        exhausted_pairs.insert(pair_index);
                    }
                } else {
                    for (slot, game) in completed.iter().enumerate() {
                        record_valid_result(game, &black, &white, meta_parsed, slot, &mut stats);
                    }
                }
            }
        }
        // move行・metrics行等はスキップ
    }

    if let Some(kind) = *single_game_kind
        && stats.extra.completed_games != 1
    {
        bail!("{kind}に終局resultがありません: {path}");
    }
    stats.extra.incomplete_pairs = pair_buffer.incomplete();
    if pair_buffer.incomplete() != 0 {
        eprintln!(
            "情報: {path} — {} ペアが未完了（片スロット欠け）のため直接対決集計から除外されました",
            pair_buffer.incomplete()
        );
    }

    let done = stats.black_wins + stats.white_wins + stats.draws;
    Ok(FileResult {
        black,
        white,
        games,
        black_wins: stats.black_wins,
        white_wins: stats.white_wins,
        draws: stats.draws,
        done,
        a_sente_games: stats.a_sente_games,
        a_sente_wins: stats.a_sente_wins,
        b_sente_games: stats.b_sente_games,
        b_sente_wins: stats.b_sente_wins,
        retry: RetryAnalysisStats {
            error_games,
            error_pairs: error_pairs.len() as u32,
            retried_pairs: retried_pairs.len() as u32,
            exhausted_pairs: exhausted_pairs.len() as u32,
        },
        extra: stats.extra,
    })
}

fn format_decisive_rate(label: &str, wins: u32, decisive: u32, total_games: u32) -> String {
    if decisive > 0 {
        format!(
            "{label}決着局勝率:{:.1}%({wins}/{decisive}決着局、全{total_games}局)",
            wins as f64 / decisive as f64 * 100.0
        )
    } else {
        format!("{label}決着局勝率:-（0決着局、全{total_games}局）")
    }
}

fn run_meta_issue(path: &std::path::Path) -> Result<Option<String>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    #[derive(Deserialize)]
    struct RunValidity {
        run_status: Option<String>,
        invalid: Option<bool>,
        incomplete_pairs: Option<u64>,
        unreturned_games: Option<u64>,
    }
    let meta: RunValidity = serde_json::from_reader(std::fs::File::open(path)?)?;
    let invalid = meta.invalid.unwrap_or(false)
        || meta.run_status.as_deref().is_some_and(|status| status != "completed")
        || meta.incomplete_pairs.unwrap_or(0) > 0
        || meta.unreturned_games.unwrap_or(0) > 0;
    Ok(invalid.then(|| {
        format!(
            "{}: 非完了または invalid の tournament run ({})",
            path.display(),
            meta.run_status.as_deref().unwrap_or("legacy")
        )
    }))
}

fn parse_file(path: &str, by_startpos: bool) -> Result<FileResult> {
    if path.contains(".summary.") {
        parse_summary_file(path)
    } else {
        parse_normal_file(path, by_startpos)
    }
}

// ---------------------------------------------------------------------------
// SPRT post-hoc 集計
// ---------------------------------------------------------------------------

/// 入力ファイル群の meta 行から SPRT メタを収集し、単一のラベル組/パラメータに合致するなら返す。
///
/// # 動作
/// - meta 行に SPRT 情報が書かれているのは `tournament.rs --sprt` 実行で生成された
///   base/test ペアの jsonl のみ
/// - `cli_base` / `cli_test` が与えられた場合、一致しない meta は無視する（片方のみの指定でも
///   適用。別 run のログが混在しても CLI 明示ラベルが優先して絞り込めるようにする）
/// - 残った meta が複数あり、`(base_label, test_label, nelo0, nelo1, alpha, beta)` が
///   揃って一致するなら採用。ラベル不一致は `bail!`、Wald パラメータ不一致も `bail!`
///   （LLR 境界が変わるため誤集計防止）
/// - どのファイルにも SPRT 情報が無ければ `None`
///   呼び出し側ではラベルは CLI 明示が必須、Wald パラメータはハードコード fallback あり
/// - 先頭非空行が JSON として壊れている場合は警告を出してそのファイルのみスキップ
///   （破損ファイルと旧形式 jsonl を区別するため）
///
/// # 整形済み JSON との互換性
/// この関数は `serde_json::from_str` で行全体をパースするため、整形済み（スペース入り）
/// jsonl でも動作する。一方 `collect_sprt_penta` は `contains` 高速パス前提のため
/// コンパクト JSON のみを想定している点で非対称。tournament.rs はコンパクト出力なので
/// 現状は問題にならない。
fn collect_sprt_meta(
    files: &[&str],
    cli_base: Option<&str>,
    cli_test: Option<&str>,
) -> Result<Option<SprtMetaLog>> {
    let mut found: Option<(SprtMetaLog, String)> = None;
    for &path in files {
        if path.contains(".summary.") {
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 先頭非空行を JSON として parse。失敗 = 破損 or jsonl 非互換なので警告して次ファイルへ。
            let value: serde_json::Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("警告: {path} 先頭行の JSON パースに失敗しました: {e}");
                    break;
                }
            };
            if value.get("type").and_then(|v| v.as_str()) != Some("meta") {
                // meta 行は各ファイルの先頭 1 行のみ。非 meta 行が出た時点で打ち切り。
                break;
            }
            let meta: MetaLog = serde_json::from_value(value)
                .with_context(|| format!("metaパースエラー: {path}"))?;
            let Some(sprt) = meta.sprt else { break };

            // CLI で明示されたラベルと一致しない meta を無視する（片方のみの指定でも適用）。
            // これにより、異なる run の jsonl が混在していても CLI 明示で解析対象を絞れる。
            // infer_labels_from_meta のフィルタ規則と揃えてあり、片側指定で別 run が
            // 混在しても不一致 bail せずに補完まで到達できる。
            if let Some(cb) = cli_base
                && sprt.base_label != cb
            {
                break;
            }
            if let Some(ct) = cli_test
                && sprt.test_label != ct
            {
                break;
            }

            match found.as_ref() {
                None => found = Some((sprt, path.to_string())),
                Some((existing, existing_path)) => {
                    if existing.base_label != sprt.base_label
                        || existing.test_label != sprt.test_label
                    {
                        bail!(
                            "入力ファイル間で SPRT ラベルが一致しません: {existing_path} は ({} vs {})、{path} は ({} vs {})。\
                             --sprt-base-label / --sprt-test-label を明示してください。",
                            existing.base_label,
                            existing.test_label,
                            sprt.base_label,
                            sprt.test_label
                        );
                    }
                    if existing != &sprt {
                        bail!(
                            "入力ファイル間で SPRT Wald パラメータが一致しません: \
                             {existing_path} は (nelo0={}, nelo1={}, alpha={}, beta={})、\
                             {path} は (nelo0={}, nelo1={}, alpha={}, beta={})。\
                             --sprt-nelo0 / --sprt-nelo1 / --sprt-alpha / --sprt-beta を明示してください。",
                            existing.nelo0,
                            existing.nelo1,
                            existing.alpha,
                            existing.beta,
                            sprt.nelo0,
                            sprt.nelo1,
                            sprt.alpha,
                            sprt.beta
                        );
                    }
                }
            }
            break;
        }
    }
    Ok(found.map(|(m, _)| m))
}

/// meta 行のラベル情報から推定した SPRT のラベル役割。
#[derive(Debug)]
struct InferredLabels {
    base: String,
    test: String,
    /// 推定根拠（notice 表示用）
    note: String,
    /// 根拠なしの既定（label_black=test）に落ちた場合 true。呼び出し側で警告に格上げする
    assumed: bool,
}

/// SPRT meta を持たないログ向けに、meta 行の `label_black` / `label_white` /
/// `base_label` から base / test の役割を推定する。
///
/// 役割の決定優先順:
/// 1. CLI で片方のみ指定 → もう片方をペアの残りラベルで補完
/// 2. meta の `base_label`（tournament.rs が base-vs-N モードで記録）
/// 3. ラベル名に "base" を含む側が一意なら、それを base
/// 4. label_black を test とみなす既定（`assumed=true`）
///
/// CLI ラベルが与えられた場合、それを含まない meta は別 run とみなして無視する。
/// 残った meta 間でラベル組（順不同）が一致しない場合、または同一ラベル組でも
/// `base_label` 記録が矛盾する場合は bail。
/// meta が読めない / 同一ラベル同士で役割を割り当てられない場合は `None`。
fn infer_labels_from_meta(
    files: &[&str],
    cli_base: Option<&str>,
    cli_test: Option<&str>,
) -> Result<Option<InferredLabels>> {
    // (label_black, label_white, meta の base_label, パス)
    let mut found: Option<(String, String, Option<String>, String)> = None;
    for &path in files {
        if path.contains(".summary.") {
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 破損行は collect_sprt_meta が同じ走査で警告済みのため、ここでは黙ってスキップ
            let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                break;
            };
            if value.get("type").and_then(|v| v.as_str()) != Some("meta") {
                break;
            }
            let meta: MetaLog = serde_json::from_value(value)
                .with_context(|| format!("metaパースエラー: {path}"))?;
            let black = meta
                .engine_cmd
                .label_black
                .clone()
                .unwrap_or_else(|| extract_engine_id(&meta.engine_cmd.path_black));
            let white = meta
                .engine_cmd
                .label_white
                .clone()
                .unwrap_or_else(|| extract_engine_id(&meta.engine_cmd.path_white));
            // 同一ラベル同士は役割を割り当てられない
            if black == white {
                break;
            }
            // CLI 指定ラベルを含まない meta は別 run とみなして無視
            if let Some(cb) = cli_base
                && cb != black
                && cb != white
            {
                break;
            }
            if let Some(ct) = cli_test
                && ct != black
                && ct != white
            {
                break;
            }
            match found.as_mut() {
                None => found = Some((black, white, meta.base_label.clone(), path.to_string())),
                Some((eb, ew, ebase, epath)) => {
                    let same_pair =
                        (*eb == black && *ew == white) || (*eb == white && *ew == black);
                    if !same_pair {
                        bail!(
                            "入力ファイル間でラベル組が一致しません: {epath} は ({eb}, {ew})、\
                             {path} は ({black}, {white})。\
                             --sprt-base-label / --sprt-test-label を明示してください"
                        );
                    }
                    // base_label 記録の矛盾は base/test の符号反転に直結するため黙認しない
                    match (ebase.as_ref(), meta.base_label.as_ref()) {
                        (Some(a), Some(b)) if a != b => bail!(
                            "入力ファイル間で meta の base_label が一致しません: \
                             {epath} は {a}、{path} は {b}。\
                             --sprt-base-label を明示してください"
                        ),
                        (None, Some(_)) => *ebase = meta.base_label.clone(),
                        _ => {}
                    }
                }
            }
            // meta 行を処理済み。残り行は不要なので内側ループを抜ける
            break;
        }
    }
    let Some((black, white, meta_base, _)) = found else {
        return Ok(None);
    };
    let other = |one: &str| {
        if one == black {
            white.clone()
        } else {
            black.clone()
        }
    };
    let inferred = if let Some(cb) = cli_base {
        InferredLabels {
            test: other(cb),
            base: cb.to_string(),
            note: "--sprt-base-label 指定からもう片方を test と判断".to_string(),
            assumed: false,
        }
    } else if let Some(ct) = cli_test {
        InferredLabels {
            base: other(ct),
            test: ct.to_string(),
            note: "--sprt-test-label 指定からもう片方を base と判断".to_string(),
            assumed: false,
        }
    } else if let Some(mb) = meta_base.as_ref().filter(|m| **m == black || **m == white) {
        InferredLabels {
            test: other(mb),
            base: mb.clone(),
            note: "meta の base_label 記録（tournament --base-label）から判断".to_string(),
            assumed: false,
        }
    } else {
        // base_label 記録がラベル組に含まれない（別 run の混入や stale な記録）場合、
        // 黙ってヒューリスティックに落とすと推定根拠を誤解させるため通知する
        if let Some(mb) = &meta_base {
            eprintln!(
                "警告: meta の base_label ({mb}) がラベル組 ({black}, {white}) に含まれないため無視します"
            );
        }
        let black_has_base = black.to_ascii_lowercase().contains("base");
        let white_has_base = white.to_ascii_lowercase().contains("base");
        match (black_has_base, white_has_base) {
            (true, false) => InferredLabels {
                test: white.clone(),
                base: black.clone(),
                note: "ラベル名に \"base\" を含む側を base と判断".to_string(),
                assumed: false,
            },
            (false, true) => InferredLabels {
                test: black.clone(),
                base: white.clone(),
                note: "ラベル名に \"base\" を含む側を base と判断".to_string(),
                assumed: false,
            },
            _ => InferredLabels {
                test: black.clone(),
                base: white.clone(),
                note: "役割を示す情報が無いため label_black を test とみなした".to_string(),
                assumed: true,
            },
        }
    };
    Ok(Some(inferred))
}

fn build_sprt_json(
    penta: Penta,
    base_label: &str,
    test_label: &str,
    params: SprtParameters,
) -> SprtJsonOutput {
    let llr = params.llr(penta);
    let (lo, hi) = params.llr_bounds();
    let decision = judge(&params, penta);
    SprtJsonOutput {
        base: base_label.to_string(),
        test: test_label.to_string(),
        nelo0: params.nelo_bounds().0,
        nelo1: params.nelo_bounds().1,
        alpha: params.alpha,
        beta: params.beta,
        pairs: penta.pair_count(),
        llr,
        lower: lo,
        upper: hi,
        decision: decision.as_str().to_string(),
        nelo: penta.normalized_elo().map(|(e, ci)| SprtNelo { value: e, ci95: ci }),
        logistic_elo: penta.logistic_elo().map(|(e, ci)| SprtNelo { value: e, ci95: ci }),
        penta: SprtPentaJson {
            ll: penta.ll,
            dl: penta.dl,
            dd: penta.dd,
            wl: penta.wl,
            wd: penta.wd,
            ww: penta.ww,
        },
        stopped_at: None,
    }
}

/// 入力が 1 つの tournament run だけから成るとき、その meta.json から SPRT の停止時の集計を読む。
///
/// 複数 run の合算や、解析の仮説 (ラベル・nelo・alpha・beta) が停止時と異なる場合は使わない。
/// 読めない meta.json は `run_meta_issue` が不完全入力として報告済みなので読み飛ばし、
/// `sprt_stopped_at` だけが読めない場合は `issues` に積む。
fn load_sprt_stop(
    files: &[&str],
    expected: &SprtMetaLog,
    issues: &mut Vec<String>,
) -> Option<SprtStopLog> {
    let meta_paths: BTreeSet<_> = files
        .iter()
        .filter(|path| !path.contains(".summary."))
        .map(|path| Path::new(path).parent().unwrap_or(Path::new(".")).join("meta.json"))
        .collect();
    let mut stops = Vec::new();
    for path in &meta_paths {
        let Some(meta) = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        else {
            continue;
        };
        let Some(stop) = meta.get("sprt_stopped_at").filter(|v| !v.is_null()) else {
            continue;
        };
        match serde_json::from_value::<SprtStopLog>(stop.clone()) {
            Ok(stop) => stops.push(stop),
            Err(error) => {
                issues.push(format!("{}: sprt_stopped_at を読めません: {error}", path.display()))
            }
        }
    }
    if stops.is_empty() {
        return None;
    }
    if meta_paths.len() > 1 {
        eprintln!("情報: 複数の tournament run を合算したため、SPRT の停止時の判定は表示しません");
        return None;
    }
    let stop = stops.remove(0);
    if stop.hypothesis != *expected {
        eprintln!(
            "情報: 解析の SPRT 仮説が tournament の停止時と異なるため、停止時の判定は表示しません"
        );
        return None;
    }
    Some(stop)
}

fn print_sprt_text_report(penta: Penta, output: &SprtJsonOutput) {
    println!();
    println!("=== SPRT (post-hoc): {} (test) vs {} (base) ===", output.test, output.base);
    println!(
        "hypotheses: H0 = nelo0={:+.1}  H1 = nelo1={:+.1}  (alpha={}, beta={})",
        output.nelo0, output.nelo1, output.alpha, output.beta
    );
    println!("bounds:     LLR ∈ [{:+.3}, {:+.3}]", output.lower, output.upper);
    println!("pairs:      {}", output.pairs);
    println!("LLR:        {:+.3}", output.llr);
    // 採択した仮説と到達した境界を、ラベルの視点とともに示す。
    let decision_note = match output.decision.as_str() {
        "accept_h1" => format!(
            "H1 採択: {} (test) 対 {} (base) の LLR が上界へ到達 (H1: nelo {:+.1})",
            output.test, output.base, output.nelo1
        ),
        "accept_h0" => format!(
            "H0 採択: {} (test) 対 {} (base) の LLR が下界へ到達 (H0: nelo {:+.1})",
            output.test, output.base, output.nelo0
        ),
        "running" => "境界未到達 (判定保留)".to_string(),
        "invalid" => "不完全入力の部分集計（採否なし）".to_string(),
        other => format!("不明な decision: {other}"),
    };
    println!("decision:   {} — {}", output.decision, decision_note);
    match &output.nelo {
        Some(n) => println!("nelo:       {:+.2} ± {:.2} ({} 視点)", n.value, n.ci95, output.test),
        None => println!("nelo:       n/a (variance 0)"),
    }
    match &output.logistic_elo {
        Some(n) => println!("elo:        {:+.2} ± {:.2} ({} 視点)", n.value, n.ci95, output.test),
        None => println!("elo:        n/a"),
    }
    println!("penta:      {} ({} 視点)", penta, output.test);
    if let Some(stop) = &output.stopped_at {
        println!(
            "stopped_at: pairs={}, LLR={:+.3}, decision={}  penta={} — tournament の採否はこの判定",
            stop.pairs,
            stop.llr,
            stop.decision.as_str(),
            stop.penta
        );
    }
    println!("=================================");
}

#[derive(Serialize, Clone)]
struct SprtJsonOutput {
    base: String,
    test: String,
    nelo0: f64,
    nelo1: f64,
    alpha: f64,
    beta: f64,
    pairs: u64,
    llr: f64,
    lower: f64,
    upper: f64,
    decision: String,
    nelo: Option<SprtNelo>,
    logistic_elo: Option<SprtNelo>,
    penta: SprtPentaJson,
    /// tournament が最初に境界へ達した時点の集計 (meta.json の `sprt_stopped_at`)。
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped_at: Option<SprtStopLog>,
}

#[derive(Serialize, Clone)]
struct SprtNelo {
    value: f64,
    ci95: f64,
}

#[derive(Serialize, Clone)]
struct SprtPentaJson {
    ll: u64,
    dl: u64,
    dd: u64,
    wl: u64,
    wd: u64,
    ww: u64,
}

// ---------------------------------------------------------------------------
// Elo計算
// ---------------------------------------------------------------------------

/// スコア（勝率）からEloレーティング差を計算する。
/// `score = (wins + draws * 0.5) / total`
/// `Elo = -400 * log10(1/score - 1)`
fn elo_diff(wins: u32, losses: u32, draws: u32) -> Option<f64> {
    let total = wins + losses + draws;
    if total == 0 {
        return None;
    }
    let score = (wins as f64 + draws as f64 * 0.5) / total as f64;
    if score <= 0.0 || score >= 1.0 {
        return None;
    }
    Some(-400.0 * (1.0 / score - 1.0).log10())
}

/// Elo差の95%信頼区間を計算する（正規近似）。
/// 標準誤差: SE = sqrt(score * (1 - score) / n)
/// Elo の SE ≈ dElo/dscore * SE_score
///   dElo/dscore = 400 / (ln(10) * score * (1 - score))
fn elo_ci95(wins: u32, losses: u32, draws: u32) -> Option<f64> {
    let total = wins + losses + draws;
    if total == 0 {
        return None;
    }
    let n = total as f64;
    let score = (wins as f64 + draws as f64 * 0.5) / n;
    if score <= 0.0 || score >= 1.0 {
        return None;
    }
    let se_score = (score * (1.0 - score) / n).sqrt();
    let delo_dscore = 400.0 / (std::f64::consts::LN_10 * score * (1.0 - score));
    let se_elo = (delo_dscore * se_score).abs();
    Some(1.96 * se_elo)
}

/// Pentanomial 集計を相手視点に反転する。
fn reverse_penta(penta: Penta) -> Penta {
    Penta {
        ll: penta.ww,
        dl: penta.wd,
        dd: penta.dd,
        wl: penta.wl,
        wd: penta.dl,
        ww: penta.ll,
    }
}

/// SPRT の test/base と一致する直接対決を test 視点で表示するか判定する。
fn should_show_right_first(
    left: &str,
    right: &str,
    sprt_test: Option<&str>,
    sprt_base: Option<&str>,
) -> bool {
    sprt_test == Some(right) && sprt_base == Some(left)
}

// ---------------------------------------------------------------------------
// メイン処理
// ---------------------------------------------------------------------------

enum PageBacking {
    LargePages,
    RegularFallback,
    HugePageHint,
    Unknown,
}

impl PageBacking {
    fn from_message(message: &str) -> Option<Self> {
        match message {
            "Large Pages are used." => Some(Self::LargePages),
            "Huge-page hint requested; actual page backing is managed by the OS." => {
                Some(Self::HugePageHint)
            }
            "The TT now uses regular pages." | "Regular pages are used." => Some(Self::Unknown),
            _ if message
                .starts_with("Large Pages were attempted; fell back to regular pages (") =>
            {
                Some(Self::RegularFallback)
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct PageBackingCounts {
    large_pages: usize,
    regular_fallback: usize,
    huge_page_hint: usize,
    unknown: usize,
}

impl PageBackingCounts {
    fn record(&mut self, backing: PageBacking) {
        match backing {
            PageBacking::LargePages => self.large_pages += 1,
            PageBacking::RegularFallback => self.regular_fallback += 1,
            PageBacking::HugePageHint => self.huge_page_hint += 1,
            PageBacking::Unknown => self.unknown += 1,
        }
    }
}

impl std::fmt::Display for PageBackingCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "large pages={}, regular fallback={}, huge-page hint={}, unknown={}",
            self.large_pages, self.regular_fallback, self.huge_page_hint, self.unknown
        )
    }
}

#[derive(Deserialize)]
struct EngineInitEntry {
    label: String,
    info_strings: Vec<String>,
    #[serde(default, rename = "pid", deserialize_with = "is_null_pid")]
    spawn_failed: bool,
}

fn is_null_pid<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Option::<serde::de::IgnoredAny>::deserialize(deserializer).map(|pid| pid.is_none())
}

#[derive(Deserialize)]
struct EngineInfoMessage<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    message: String,
}

fn collect_page_backing(
    files: &[String],
) -> BTreeMap<String, (PageBackingCounts, PageBackingCounts)> {
    let mut seen = HashSet::new();
    let mut counts = BTreeMap::<String, (PageBackingCounts, PageBackingCounts)>::new();
    for file in files {
        let path = Path::new(file);
        let dir = if path.is_dir() {
            path
        } else if let Some(parent) = path.parent() {
            parent
        } else {
            continue;
        };
        let path = dir.join(ENGINE_INIT_FILE_NAME);
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                continue;
            }
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                continue;
            }
        };
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    eprintln!("{}: {error}", path.display());
                    break;
                }
            };
            let entry: EngineInitEntry = match serde_json::from_str(&line) {
                Ok(entry) => entry,
                Err(error) => {
                    eprintln!("{}:{}: {error}", path.display(), index + 1);
                    continue;
                }
            };
            if entry.spawn_failed {
                continue;
            }
            let mut tt = PageBacking::Unknown;
            let mut eval_hash = PageBacking::Unknown;
            for line in &entry.info_strings {
                let Some(json) = line.strip_prefix("info string ") else {
                    continue;
                };
                let Ok(info) = serde_json::from_str::<EngineInfoMessage<'_>>(json) else {
                    continue;
                };
                if info.kind != "info" {
                    continue;
                }
                let (backing, message) = match info.message.strip_prefix("EvalHash: ") {
                    Some(message) => (&mut eval_hash, message),
                    None => (&mut tt, info.message.as_str()),
                };
                if let Some(current) = PageBacking::from_message(message) {
                    *backing = current;
                }
            }
            let counts = counts.entry(entry.label).or_default();
            counts.0.record(tt);
            counts.1.record(eval_hash);
        }
    }
    counts
}

fn print_page_backing(files: &[String], json: bool) {
    for (label, (tt, eval_hash)) in collect_page_backing(files) {
        let line = format!("Page backing [{label}] TT: {tt} | EvalHash: {eval_hash}");
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
}

/// 検証で確定した実行内容。
struct Prepared {
    /// ディレクトリを展開し、集計しないファイルを除いた入力。
    files: Vec<String>,
}

/// 引数を検査し、入力のファイルとディレクトリを展開する。
fn validate(cli: &Cli, validation: &mut Validation) -> Result<Prepared> {
    let mut expanded_files = Vec::new();
    for file in &cli.files {
        if Path::new(file).is_dir() {
            let mut paths = validation.tagged(
                ErrorCode::InputNotFound,
                &["files"],
                std::fs::read_dir(file).and_then(|entries| {
                    entries
                        .map(|entry| entry.map(|e| e.path()))
                        .collect::<std::io::Result<Vec<_>>>()
                }),
            )?;
            paths.sort();
            expanded_files.extend(
                paths
                    .into_iter()
                    .filter(|p| {
                        p.extension().is_some_and(|e| e == "jsonl")
                            && p.file_name().is_none_or(|name| name != CONTROL_HISTORY_FILE_NAME)
                    })
                    .map(|p| p.to_string_lossy().into_owned()),
            );
        } else {
            expanded_files.push(file.clone());
        }
    }
    expanded_files.retain(|file| {
        Path::new(file).file_name().is_none_or(|name| name != ENGINE_INIT_FILE_NAME)
    });

    // 通常の .jsonl が1つでもあれば .summary.jsonl を自動除外（二重カウント防止）
    let has_normal = expanded_files.iter().any(|f| !f.contains(".summary."));
    let files: Vec<String> = expanded_files
        .into_iter()
        .filter(|f| {
            if has_normal && f.contains(".summary.") {
                eprintln!("スキップ（summaryは通常ファイルと重複）: {f}");
                false
            } else {
                true
            }
        })
        .collect();

    if validation.is_planning() {
        plan_inputs(cli, &files, validation);
    }

    if cli.adjudication_sweep
        && (cli.sweep_scores.iter().any(|&x| x <= 0) || cli.sweep_movecounts.contains(&0))
    {
        validation.blame(ErrorCode::InvalidValue, &["sweep_scores", "sweep_movecounts"]);
        bail!("--sweep-scores と --sweep-movecounts は 1 以上の値で指定してください");
    }
    Ok(Prepared { files })
}

/// 引数に書かれたログと、その隣にあって実行が一緒に読む run の記録に、状態ファイル・
/// 停止要求ファイルを置かせない。ディレクトリは配下の全部を守る。
fn protect_job_paths(cli: &Cli, validation: &mut Validation) {
    for file in &cli.files {
        let path = Path::new(file);
        validation.protect(path);
        let dir = path.parent().unwrap_or(Path::new("."));
        for name in ["meta.json", ENGINE_INIT_FILE_NAME] {
            validation.protect(&dir.join(name));
        }
    }
}

/// 検証のときだけ出す、入力の一覧と、ログを読まなくても分かる指定の誤り。
fn plan_inputs(cli: &Cli, files: &[String], validation: &mut Validation) {
    if files.is_empty() {
        validation.strict_error(
            ErrorCode::InputNotFound,
            &["files"],
            "集計する JSONL ファイルが 0 件です",
        );
    }
    for file in files {
        let size = std::fs::metadata(file).ok().filter(|m| m.is_file()).map(|m| m.len());
        validation.add_input(Path::new(file), size, None);
        if size.is_none() {
            validation.strict_error(
                ErrorCode::InputNotFound,
                &["files"],
                format!("入力ファイルがありません: {file}"),
            );
        }
    }

    // 実行が一緒に読む run の記録も入力に載せる。
    let mut run_dirs = BTreeSet::new();
    for file in cli.files.iter().chain(files) {
        let path = Path::new(file);
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(Path::new("."))
        };
        if run_dirs.insert(dir.to_path_buf()) {
            for name in ["meta.json", ENGINE_INIT_FILE_NAME] {
                let side_file = dir.join(name);
                if let Ok(metadata) = std::fs::metadata(&side_file)
                    && metadata.is_file()
                {
                    validation.add_input(&side_file, Some(metadata.len()), None);
                }
            }
        }
    }

    if cli.sprt {
        for (ids, message) in explicit_sprt_arg_errors(cli) {
            validation.strict_error(ErrorCode::InvalidValue, ids, message);
        }
    }
    if !cli.sprt
        && (cli.sprt_test_label.is_some()
            || cli.sprt_base_label.is_some()
            || cli.sprt_nelo0.is_some()
            || cli.sprt_nelo1.is_some()
            || cli.sprt_alpha.is_some()
            || cli.sprt_beta.is_some())
    {
        validation.warn(
            "ignored_arg",
            &["sprt"],
            "--sprt-* の指定は --sprt を付けたときだけ働きます",
        );
    }
    validation.defer(
        "log_content",
        "ログの中身 (壊れた行・未完了のペア・SPRT のラベルとパラメータ) は、読みながら確かめます",
    );
}

const SAME_SPRT_LABELS_MESSAGE: &str =
    "--sprt-base-label と --sprt-test-label は異なる必要があります";

/// コマンドラインで明示した SPRT の指定のうち、ログを読まなくても誤りと分かるもの。
///
/// 実行は、ログの meta で補った後の値を同じ規則 (ラベルの比較と `SprtParameters::new`) で確かめる。
fn explicit_sprt_arg_errors(cli: &Cli) -> Vec<(&'static [&'static str], String)> {
    let mut errors: Vec<(&'static [&'static str], String)> = Vec::new();
    if let (Some(base), Some(test)) = (&cli.sprt_base_label, &cli.sprt_test_label)
        && base == test
    {
        errors.push((&["sprt_base_label", "sprt_test_label"], SAME_SPRT_LABELS_MESSAGE.into()));
    }
    // 明示していない値は meta か既定値で決まるので、明示した値だけを既定値と組にして確かめる。
    let checks: [(&'static [&'static str], Option<[f64; 4]>); 3] = [
        (
            &["sprt_nelo0", "sprt_nelo1"],
            cli.sprt_nelo0
                .zip(cli.sprt_nelo1)
                .map(|(nelo0, nelo1)| [nelo0, nelo1, 0.05, 0.05]),
        ),
        (&["sprt_alpha"], cli.sprt_alpha.map(|alpha| [0.0, 5.0, alpha, 0.05])),
        (&["sprt_beta"], cli.sprt_beta.map(|beta| [0.0, 5.0, 0.05, beta])),
    ];
    for (ids, values) in checks {
        if let Some([nelo0, nelo1, alpha, beta]) = values
            && let Err(error) = SprtParameters::new(nelo0, nelo1, alpha, beta)
        {
            errors.push((ids, error.to_string()));
        }
    }
    errors
}

fn main() -> Result<()> {
    let Invocation { cli, job, mode } = job_cli::parse::<Cli>(&JOB_SPEC);
    let mut validation = Validation::for_invocation(&job, mode);
    protect_job_paths(&cli, &mut validation);
    let prepared = validate(&cli, &mut validation);
    let job = job_cli::start_job(&JOB_SPEC, &job, mode, validation, &prepared)?;
    let result = prepared.and_then(|prepared| run(&cli, &prepared, &job));
    job.finish_with(&result);
    result.map(|_| ())
}

/// 停止要求でファイルの区切りに止まったことを知らせ、何も出力せずに終える。
fn stopped_before_output() -> Result<Outcome> {
    eprintln!("停止要求により集計を中断しました（結果は出力していません）");
    Ok(Outcome::Stopped)
}

fn run(cli: &Cli, prepared: &Prepared, job: &Job) -> Result<Outcome> {
    let mut by_startpos = cli.by_startpos.then(StartposStats::default);
    let files: Vec<&str> = prepared.files.iter().map(String::as_str).collect();
    let phases = if cli.sprt && !cli.adjudication_sweep {
        2
    } else {
        1
    };
    job.set_phase("parse", "ログの読み込み", 1, Some(phases));
    job.set_progress(0, Some(files.len() as u64), ProgressUnit::Files);

    if cli.adjudication_sweep {
        let Some(rows) =
            adjudication_sweep::sweep(&files, &cli.sweep_scores, &cli.sweep_movecounts, job)?
        else {
            return stopped_before_output();
        };
        job.set_progress(files.len() as u64, Some(files.len() as u64), ProgressUnit::Files);
        if rows.iter().all(|row| row.games == 0) {
            print_page_backing(&cli.files, cli.json);
            if cli.json {
                println!("[]");
            }
            bail!(
                "集計できる局がありません。--adjudication-sweep は tournament 形式の JSONL (move 行に eval を持つもの) を読みます"
            );
        }
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            adjudication_sweep::print_text(&rows);
        }
        print_page_backing(&cli.files, cli.json);
        return Ok(Outcome::Completed);
    }

    // 全ファイルをパースして集計
    let mut matchups: BTreeMap<(String, String), MatchupStats> = BTreeMap::new();
    let mut engine_ids: BTreeSet<String> = BTreeSet::new();
    let mut valid_files = 0u32;
    let mut extra = AggregatedExtraStats::default();

    let mut accepted_files = Vec::new();
    let mut single_game_kind = None;
    let mut checked_run_meta = BTreeSet::new();
    for (index, path) in files.iter().enumerate() {
        if job.stop_requested() {
            return stopped_before_output();
        }
        job.set_progress(index as u64, Some(files.len() as u64), ProgressUnit::Files);
        if job.is_enabled() {
            job.set_current(Some(path.to_string()));
        }
        let meta_path = std::path::Path::new(path)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("meta.json");
        if checked_run_meta.insert(meta_path.clone()) {
            match run_meta_issue(&meta_path) {
                Ok(Some(issue)) => extra.input_issues.push(issue),
                Ok(None) => {}
                Err(error) => extra.input_issues.push(format!("{}: {error}", meta_path.display())),
            }
        }
        match parse_file(path, cli.by_startpos) {
            Ok(result) => {
                single_game_kind = single_game_kind.or(result.extra.single_game_kind);
                if result.extra.incomplete_pairs > 0 {
                    extra
                        .input_issues
                        .push(format!("{path}: {} 未完了ペア", result.extra.incomplete_pairs));
                }
                if result.black.is_empty() || result.white.is_empty() || result.games == 0 {
                    eprintln!("警告: 有効なデータなし: {path}");
                    extra.input_issues.push(format!("有効なデータなし: {path}"));
                    continue;
                }
                if let Some(dst) = &mut by_startpos {
                    if let Some(src) = result.extra.by_startpos {
                        dst.merge(src);
                    } else {
                        dst.excluded_games += u64::from(result.done);
                    }
                }
                let key = (result.black.clone(), result.white.clone());
                let stats = matchups.entry(key).or_default();
                stats.side_totals_unknown |= result.extra.side_totals_unknown;
                stats.a_sente_total += result.extra.a_sente_total;
                stats.b_sente_total += result.extra.b_sente_total;
                stats.total += result.games;
                stats.done += result.done;
                stats.black_wins += result.black_wins;
                stats.white_wins += result.white_wins;
                stats.draws += result.draws;
                stats.files += 1;
                stats.a_sente_games += result.a_sente_games;
                stats.a_sente_wins += result.a_sente_wins;
                stats.b_sente_games += result.b_sente_games;
                stats.b_sente_wins += result.b_sente_wins;
                engine_ids.insert(result.black);
                engine_ids.insert(result.white);
                for (reason, count) in result.extra.reasons {
                    *extra.reasons.entry(reason).or_default() += count;
                }
                extra.total_plies += result.extra.total_plies;
                extra.completed_games += result.extra.completed_games;
                extra.black_wins += result.extra.black_wins;
                extra.white_wins += result.extra.white_wins;
                extra.draws += result.extra.draws;
                extra.retry.error_games += result.retry.error_games;
                extra.retry.error_pairs += result.retry.error_pairs;
                extra.retry.retried_pairs += result.retry.retried_pairs;
                extra.retry.exhausted_pairs += result.retry.exhausted_pairs;
                for (engine, move_stats) in result.extra.engine_moves {
                    merge_engine_move_stats(
                        extra.engine_moves.entry(engine).or_default(),
                        &move_stats,
                    );
                }
                valid_files += 1;
                if result.extra.single_game_kind.is_none() {
                    accepted_files.push(*path);
                }
            }
            Err(e) => {
                if let Some(error) = e.downcast_ref::<InvalidSingleGameLog>() {
                    single_game_kind = single_game_kind.or(Some(error.0));
                }
                eprintln!("警告: {path}: {e:#}");
                extra.input_issues.push(format!("{path}: {e:#}"));
            }
        }
    }
    job.set_progress(files.len() as u64, Some(files.len() as u64), ProgressUnit::Files);

    let invalid_sprt_kind = single_game_kind.filter(|_| cli.sprt);
    if matchups.is_empty() || invalid_sprt_kind.is_some() {
        print_page_backing(&cli.files, cli.json);
        if cli.json {
            println!("null");
        }
        if let Some(kind) = invalid_sprt_kind {
            bail!("{kind}は独立した対局ペアではないためSPRTに使用できません");
        }
        bail!("有効な対局データがありません");
    }

    // エンジン名ラベル（A, B, C, ...）を短いハッシュ順に自動割当
    let labels: BTreeMap<String, String> = engine_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let label = format!("{}({})", (b'A' + i as u8) as char, id);
            (id.clone(), label)
        })
        .collect();

    let total_done: u32 = matchups.values().map(|v| v.done).sum();
    let total_all: u32 = matchups.values().map(|v| v.total).sum();

    // エンジン別集計
    let mut engines: BTreeMap<String, EngineStats> = BTreeMap::new();
    for ((b, w), v) in &matchups {
        // b = meta.black engine (= "a"), w = meta.white engine (= "b")
        let be = engines.entry(b.clone()).or_default();
        be.wins += v.black_wins;
        be.losses += v.white_wins;
        be.draws += v.draws;
        be.games += v.done;
        be.sente_games += v.a_sente_games;
        be.sente_wins += v.a_sente_wins;
        // 相手(w)が先手の局数 = 自分(b)が後手の局数
        be.gote_games += v.b_sente_games;
        be.gote_wins += v.black_wins - v.a_sente_wins;

        let we = engines.entry(w.clone()).or_default();
        we.wins += v.white_wins;
        we.losses += v.black_wins;
        we.draws += v.draws;
        we.games += v.done;
        we.sente_games += v.b_sente_games;
        we.sente_wins += v.b_sente_wins;
        // 相手(b)が先手の局数 = 自分(w)が後手の局数
        we.gote_games += v.a_sente_games;
        we.gote_wins += v.white_wins - v.b_sente_wins;
    }

    // 直接対決集計（先後合算、正規化キー: 辞書順で小さい方がleft）
    let mut head_to_head: BTreeMap<(String, String), HeadToHeadStats> = BTreeMap::new();
    for ((b, w), v) in &matchups {
        let (left, right) = if b <= w {
            (b.clone(), w.clone())
        } else {
            (w.clone(), b.clone())
        };
        let h = head_to_head.entry((left, right)).or_default();
        h.side_totals_unknown |= v.side_totals_unknown;
        h.done += v.done;
        h.draws += v.draws;
        if b <= w {
            // b=left, w=right
            h.left_wins += v.black_wins;
            h.right_wins += v.white_wins;
            // a(=b=left)の先手データ
            h.left_sente_total += v.a_sente_total;
            h.left_gote_total += v.b_sente_total;
            h.left_sente_games += v.a_sente_games;
            h.left_sente_wins += v.a_sente_wins;
            // a(=b=left)の後手データ: 相手(w)が先手の局
            h.left_gote_games += v.b_sente_games;
            h.left_gote_wins += v.black_wins - v.a_sente_wins;
        } else {
            // b=right, w=left
            h.right_wins += v.black_wins;
            h.left_wins += v.white_wins;
            // w(=left)の先手データ: b_sente は meta.white が先手の局
            h.left_sente_total += v.b_sente_total;
            h.left_gote_total += v.a_sente_total;
            h.left_sente_games += v.b_sente_games;
            h.left_sente_wins += v.b_sente_wins;
            // w(=left)の後手データ: a(=b=right)が先手の局
            h.left_gote_games += v.a_sente_games;
            h.left_gote_wins += v.white_wins - v.b_sente_wins;
        }
    }

    // SPRT post-hoc 集計（JSON モードでは最終 JSON にフィールドとして埋め込むため事前に計算する）
    let mut sprt_payload: Option<(Penta, SprtJsonOutput)> = if cli.sprt {
        // CLI が全項目（ラベル+パラメータ）を明示している場合は meta 参照を完全スキップ。
        // 部分明示の場合は未解決項目の補完のため meta を収集するが、CLI でラベルが明示されて
        // いる場合はそれを `collect_sprt_meta` に渡して別 run の meta を無視させる。
        let needs_meta = cli.sprt_base_label.is_none()
            || cli.sprt_test_label.is_none()
            || cli.sprt_nelo0.is_none()
            || cli.sprt_nelo1.is_none()
            || cli.sprt_alpha.is_none()
            || cli.sprt_beta.is_none();
        let meta_sprt = if needs_meta {
            collect_sprt_meta(
                &accepted_files,
                cli.sprt_base_label.as_deref(),
                cli.sprt_test_label.as_deref(),
            )?
        } else {
            None
        };

        // SPRT meta が無いログ（通常 run）では meta のラベル情報から base/test を推定する。
        // CLI で両ラベルが明示済みなら推定不要。
        let inferred = if meta_sprt.is_none()
            && (cli.sprt_base_label.is_none() || cli.sprt_test_label.is_none())
        {
            infer_labels_from_meta(
                &accepted_files,
                cli.sprt_base_label.as_deref(),
                cli.sprt_test_label.as_deref(),
            )?
        } else {
            None
        };
        if let Some(inf) = &inferred {
            let prefix = if inf.assumed { "警告" } else { "情報" };
            eprintln!(
                "{prefix}: SPRT ラベルを meta から推定: test={} / base={}（{}）。\
                 役割が逆の場合は --sprt-base-label / --sprt-test-label を明示してください",
                inf.test, inf.base, inf.note
            );
        }

        let base_label = cli
            .sprt_base_label
            .clone()
            .or_else(|| meta_sprt.as_ref().map(|m| m.base_label.clone()))
            .or_else(|| inferred.as_ref().map(|i| i.base.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--sprt 有効時は base ラベルが必要です（meta からの推定もできませんでした）。--sprt-base-label を明示してください"
                )
            })?;
        let test_label = cli
            .sprt_test_label
            .clone()
            .or_else(|| meta_sprt.as_ref().map(|m| m.test_label.clone()))
            .or_else(|| inferred.as_ref().map(|i| i.test.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--sprt 有効時は test ラベルが必要です（meta からの推定もできませんでした）。--sprt-test-label を明示してください"
                )
            })?;
        if base_label == test_label {
            bail!("{SAME_SPRT_LABELS_MESSAGE}");
        }

        // nelo / alpha / beta は CLI → meta → ハードコード fallback の順で解決する。
        let nelo0 = cli.sprt_nelo0.or_else(|| meta_sprt.as_ref().map(|m| m.nelo0)).unwrap_or(0.0);
        let nelo1 = cli.sprt_nelo1.or_else(|| meta_sprt.as_ref().map(|m| m.nelo1)).unwrap_or(5.0);
        let alpha = cli.sprt_alpha.or_else(|| meta_sprt.as_ref().map(|m| m.alpha)).unwrap_or(0.05);
        let beta = cli.sprt_beta.or_else(|| meta_sprt.as_ref().map(|m| m.beta)).unwrap_or(0.05);

        let mut total = Penta::ZERO;
        job.set_phase("sprt", "SPRT の集計", 2, Some(2));
        for (index, path) in accepted_files.iter().enumerate() {
            if job.stop_requested() {
                return stopped_before_output();
            }
            job.set_progress(index as u64, Some(accepted_files.len() as u64), ProgressUnit::Files);
            if job.is_enabled() {
                job.set_current(Some(path.to_string()));
            }
            if path.contains(".summary.") {
                continue;
            }
            match collect_sprt_penta(path, &base_label, &test_label) {
                Ok(p) => total += p,
                Err(e) => extra.input_issues.push(format!("SPRT 集計失敗 {path}: {e}")),
            }
        }
        job.set_progress(
            accepted_files.len() as u64,
            Some(accepted_files.len() as u64),
            ProgressUnit::Files,
        );
        let params =
            SprtParameters::new(nelo0, nelo1, alpha, beta).map_err(|e| anyhow::anyhow!(e))?;
        let mut json = build_sprt_json(total, &base_label, &test_label, params);
        json.stopped_at = load_sprt_stop(
            &accepted_files,
            &SprtMetaLog {
                base_label: base_label.clone(),
                test_label: test_label.clone(),
                nelo0,
                nelo1,
                alpha,
                beta,
            },
            &mut extra.input_issues,
        );
        Some((total, json))
    } else {
        None
    };

    // 直接対決ペアごとの pentanomial 集計（nElo 表示用、テキスト出力時のみ）。
    // SPRT 対象ペアは集計済みの値を視点変換して再利用し、未完了ペアの通知と
    // JSONL の走査が重複するのを避ける。
    let h2h_penta: BTreeMap<(String, String), Penta> = if !cli.json {
        let mut map = BTreeMap::new();
        for (left, right) in head_to_head.keys() {
            let reused = sprt_payload.as_ref().and_then(|(penta, output)| {
                if output.base == *left && output.test == *right {
                    Some(*penta)
                } else if output.base == *right && output.test == *left {
                    Some(reverse_penta(*penta))
                } else {
                    None
                }
            });
            let penta = if let Some(penta) = reused {
                penta
            } else {
                let mut penta = Penta::ZERO;
                for path in &accepted_files {
                    if path.contains(".summary.") {
                        continue;
                    }
                    // left=base, right=test で集計 → normalized_elo() は right 視点
                    match collect_sprt_penta(path, left, right) {
                        Ok(p) => penta += p,
                        Err(e) => {
                            extra.input_issues.push(format!("h2h penta 集計失敗 {path}: {e}"))
                        }
                    }
                }
                penta
            };
            map.insert((left.clone(), right.clone()), penta);
        }
        map
    } else {
        BTreeMap::new()
    };

    let invalid = extra.retry.exhausted_pairs > 0 || !extra.input_issues.is_empty();
    // invalid な run は tournament も採否を出さないので、停止時の判定も採否として示さない。
    if let Some((_, output)) = sprt_payload.as_mut() {
        if invalid {
            output.stopped_at = None;
        } else if let Some(stop) = &output.stopped_at
            && stop.decision.as_str() != output.decision
        {
            eprintln!(
                "警告: 停止後に回収したペアを含む最終集計の判定 ({}) が、tournament の停止時の判定 ({}) と異なります。採否は停止時の判定に従います",
                output.decision,
                stop.decision.as_str()
            );
        }
    }
    if invalid {
        if let Some((_, output)) = sprt_payload.as_mut() {
            output.decision = "invalid".into();
        }
        if !cli.json {
            println!("解析状態: invalid（部分集計・採否は確定しません）");
            for issue in &extra.input_issues {
                println!("  {issue}");
            }
        }
    }
    if let Some(stats) = &by_startpos
        && stats.excluded_games > 0
    {
        eprintln!(
            "警告: 開始局面別集計から {} 局を除外しました（meta.json の開始局面または startpos_idx がありません・読めません）",
            stats.excluded_games
        );
    }
    if cli.json {
        print_json(
            valid_files,
            total_done,
            total_all,
            &matchups,
            &engines,
            &head_to_head,
            &labels,
            &extra,
            sprt_payload.as_ref().map(|(_, j)| j.clone()),
            by_startpos.as_ref(),
        )?;
    } else {
        print_text(
            valid_files,
            total_done,
            total_all,
            &engines,
            &head_to_head,
            &h2h_penta,
            &labels,
            &extra,
            sprt_payload.as_ref().map(|(_, output)| output),
        );
        if let Some((penta, json)) = sprt_payload.as_ref() {
            print_sprt_text_report(*penta, json);
        }
    }

    if !cli.json
        && let Some(stats) = &by_startpos
    {
        stats.print_text();
    }
    print_page_backing(&cli.files, cli.json);

    if invalid && !cli.allow_partial {
        bail!("不完全な入力です。部分集計だけを利用する場合は --allow-partial を指定してください");
    }

    Ok(Outcome::Completed)
}

// ---------------------------------------------------------------------------
// テキスト出力
// ---------------------------------------------------------------------------

fn print_text(
    file_count: u32,
    total_done: u32,
    total_all: u32,
    engines: &BTreeMap<String, EngineStats>,
    head_to_head: &BTreeMap<(String, String), HeadToHeadStats>,
    h2h_penta: &BTreeMap<(String, String), Penta>,
    labels: &BTreeMap<String, String>,
    extra: &AggregatedExtraStats,
    sprt: Option<&SprtJsonOutput>,
) {
    let pct = if total_all > 0 {
        total_done as f64 / total_all as f64 * 100.0
    } else {
        0.0
    };
    println!(
        "ファイル数: {}  進捗: {}/{}局完了 ({:.1}%)",
        file_count, total_done, total_all, pct
    );
    println!();

    // エンジン別（勝率降順でソート）
    println!();
    println!("エンジン別 勝敗（先後合算）");
    println!("{}", "=".repeat(75));
    let mut engine_list: Vec<_> = engines.iter().collect();
    engine_list.sort_by(|(_, a), (_, b)| {
        let rate_a = win_rate(a.wins, a.losses, a.draws);
        let rate_b = win_rate(b.wins, b.losses, b.draws);
        rate_b.partial_cmp(&rate_a).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (id, s) in &engine_list {
        let name = labels.get(*id).map_or(id.as_str(), |s| s.as_str());
        let wr = win_rate(s.wins, s.losses, s.draws);
        let sente_wr = if s.sente_games > 0 {
            s.sente_wins as f64 / s.sente_games as f64 * 100.0
        } else {
            0.0
        };
        let gote_wr = if s.gote_games > 0 {
            s.gote_wins as f64 / s.gote_games as f64 * 100.0
        } else {
            0.0
        };
        let sente_str = if s.sente_games > 0 {
            format!("先手:{:.1}%({}/{})", sente_wr, s.sente_wins, s.sente_games)
        } else {
            "先手:-".to_string()
        };
        let gote_str = if s.gote_games > 0 {
            format!("後手:{:.1}%({}/{})", gote_wr, s.gote_wins, s.gote_games)
        } else {
            "後手:-".to_string()
        };
        println!(
            "  {:16} | {:3}局完了 | 勝:{:3} 負:{:3} 引分:{:2} | 勝率:{:.1}% ({} {})",
            name, s.games, s.wins, s.losses, s.draws, wr, sente_str, gote_str
        );
    }

    // 直接対決
    println!();
    println!("直接対決");
    println!("{}", "=".repeat(75));
    for ((a, b), v) in head_to_head {
        // SPRT 対象ペアは test を左に表示し、直後の SPRT レポートと視点を揃える。
        // それ以外は従来どおり辞書順の left 視点を保つ。
        let show_right_first = should_show_right_first(
            a,
            b,
            sprt.map(|output| output.test.as_str()),
            sprt.map(|output| output.base.as_str()),
        );
        let total = v.left_wins + v.right_wins + v.draws;
        let (
            primary,
            secondary,
            primary_wins,
            secondary_wins,
            primary_sente_games,
            primary_sente_wins,
            primary_gote_games,
            primary_gote_wins,
            primary_sente_total,
            primary_gote_total,
            nelo_sign,
        ) = if show_right_first {
            (
                b,
                a,
                v.right_wins,
                v.left_wins,
                v.left_gote_games,
                v.left_gote_games - v.left_gote_wins,
                v.left_sente_games,
                v.left_sente_games - v.left_sente_wins,
                v.left_gote_total,
                v.left_sente_total,
                1.0,
            )
        } else {
            (
                a,
                b,
                v.left_wins,
                v.right_wins,
                v.left_sente_games,
                v.left_sente_wins,
                v.left_gote_games,
                v.left_gote_wins,
                v.left_sente_total,
                v.left_gote_total,
                -1.0,
            )
        };
        let primary_name = labels.get(primary).map_or(primary.as_str(), |s| s.as_str());
        let secondary_name = labels.get(secondary).map_or(secondary.as_str(), |s| s.as_str());
        let primary_wr = if total > 0 {
            primary_wins as f64 / total as f64 * 100.0
        } else {
            0.0
        };

        let elo = elo_diff(primary_wins, secondary_wins, v.draws);
        let ci = elo_ci95(primary_wins, secondary_wins, v.draws);

        // pentanomial nElo は正規化キーの right 視点で集計されている。
        let nelo_str = h2h_penta
            .get(&(a.clone(), b.clone()))
            .and_then(|p| p.normalized_elo())
            .map(|(e, c)| format!(" | nElo:{:+.0} ±{:.0}", nelo_sign * e, c))
            .unwrap_or_default();

        // 符号の視点を明示する。
        let elo_str = match (elo, ci) {
            (Some(e), Some(c)) => {
                format!(" | Elo差:{:+.0} ±{:.0}{} ({primary_name}視点)", e, c, nelo_str)
            }
            _ if !nelo_str.is_empty() => format!("{nelo_str} ({primary_name}視点)"),
            _ => nelo_str,
        };

        println!(
            "  {:16} vs {:16} | {:3}局 | {}:{:3}勝 {}:{:3}勝 引分:{} | {}勝率:{:.1}%{}",
            primary_name,
            secondary_name,
            v.done,
            primary_name,
            primary_wins,
            secondary_name,
            secondary_wins,
            v.draws,
            primary_name,
            primary_wr,
            elo_str
        );

        // 先手/後手別勝率
        if v.side_totals_unknown {
            println!("    先後別集計:不明（先後情報のないsummaryを含む）");
        } else if primary_sente_total > 0 || primary_gote_total > 0 {
            let primary_sente = format_decisive_rate(
                "先手",
                primary_sente_wins,
                primary_sente_games,
                primary_sente_total,
            );
            let primary_gote = format_decisive_rate(
                "後手",
                primary_gote_wins,
                primary_gote_games,
                primary_gote_total,
            );
            // secondary の先手 = primary の後手局、secondary の後手 = primary の先手局
            let secondary_sente_wins = primary_gote_games - primary_gote_wins;
            let secondary_gote_wins = primary_sente_games - primary_sente_wins;
            let secondary_sente = format_decisive_rate(
                "先手",
                secondary_sente_wins,
                primary_gote_games,
                primary_gote_total,
            );
            let secondary_gote = format_decisive_rate(
                "後手",
                secondary_gote_wins,
                primary_sente_games,
                primary_sente_total,
            );
            println!("    {primary_name} {primary_sente} {primary_gote}");
            println!("    {secondary_name} {secondary_sente} {secondary_gote}");
        }
    }

    print_reasons(&extra.reasons);

    if extra.completed_games > 0 || extra.retry.error_games > 0 {
        println!();
        println!("追加統計");
        println!("{}", "=".repeat(75));
        let decisive = extra.black_wins + extra.white_wins;
        let black_wr = if decisive > 0 {
            extra.black_wins as f64 / decisive as f64 * 100.0
        } else {
            0.0
        };
        let white_wr = if decisive > 0 {
            extra.white_wins as f64 / decisive as f64 * 100.0
        } else {
            0.0
        };
        println!(
            "  平均手数: {:.1} plies ({}局)",
            if extra.completed_games > 0 {
                extra.total_plies as f64 / extra.completed_games as f64
            } else {
                0.0
            },
            extra.completed_games
        );
        println!(
            "  先手勝率: {:.1}% ({}/{} 決着局), 後手勝率: {:.1}% ({}/{} 決着局), 引分: {}",
            black_wr, extra.black_wins, decisive, white_wr, extra.white_wins, decisive, extra.draws
        );
        println!(
            "  error局: {}, errorペア: {}, 再試行ペア: {}, 枯渇ペア: {}{}",
            extra.retry.error_games,
            extra.retry.error_pairs,
            extra.retry.retried_pairs,
            extra.retry.exhausted_pairs,
            if extra.retry.exhausted_pairs > 0 {
                " (invalid)"
            } else {
                ""
            },
        );
        let mut move_stats: Vec<_> = extra.engine_moves.iter().collect();
        move_stats.sort_by(|(id_a, _), (id_b, _)| {
            let name_a = labels.get(*id_a).map_or(id_a.as_str(), |s| s.as_str());
            let name_b = labels.get(*id_b).map_or(id_b.as_str(), |s| s.as_str());
            name_a.cmp(name_b)
        });
        for (id, stats) in move_stats {
            let name = labels.get(id).map_or(id.as_str(), |s| s.as_str());
            let avg_elapsed = average(stats.elapsed_ms_sum, stats.moves);
            let avg_limit = average(stats.think_limit_ms_sum, stats.moves);
            let avg_nps = if stats.eval_nps_count > 0 {
                Some(stats.eval_nps_sum as f64 / stats.eval_nps_count as f64)
            } else {
                None
            };
            let avg_depth = if stats.eval_depth_count > 0 {
                Some(stats.eval_depth_sum as f64 / stats.eval_depth_count as f64)
            } else {
                None
            };
            let avg_seldepth = if stats.eval_seldepth_count > 0 {
                Some(stats.eval_seldepth_sum as f64 / stats.eval_seldepth_count as f64)
            } else {
                None
            };
            let avg_nodes = if stats.eval_nodes_count > 0 {
                Some(stats.eval_nodes_sum as f64 / stats.eval_nodes_count as f64)
            } else {
                None
            };
            print!(
                "  {}: moves={} avg_elapsed={:.1}ms avg_limit={:.1}ms timed_out={}",
                name, stats.moves, avg_elapsed, avg_limit, stats.timed_out
            );
            if let Some(avg_nps) = avg_nps {
                print!(" avg_nps={:.0}", avg_nps);
            }
            if let Some(avg_depth) = avg_depth {
                print!(" avg_depth={:.2}", avg_depth);
            }
            if let Some(avg_seldepth) = avg_seldepth {
                print!(" avg_seldepth={:.2}", avg_seldepth);
            }
            if let Some(avg_nodes) = avg_nodes {
                print!(" avg_nodes={:.0}", avg_nodes);
            }
            println!();
            let mut sides: Vec<_> = stats.by_side.iter().collect();
            sides.sort_by_key(|(a, _)| *a);
            for (side, bucket) in sides {
                println!(
                    "    side {}: moves={} avg_elapsed={:.1}ms",
                    side,
                    bucket.moves,
                    average(bucket.elapsed_ms_sum, bucket.moves)
                );
            }
            for band in ["1-40", "41-80", "81-120", "121+"] {
                if let Some(bucket) = stats.by_ply_band.get(band) {
                    println!(
                        "    ply {}: moves={} avg_elapsed={:.1}ms",
                        band,
                        bucket.moves,
                        average(bucket.elapsed_ms_sum, bucket.moves)
                    );
                }
            }
        }
    }
}

const REASON_ORDER: [&str; 12] = [
    "resign",
    "win",
    "sennichite",
    "sennichite_perpetual_check",
    "adjudication_resign",
    "adjudication_win",
    "adjudication_draw",
    "max_moves",
    "timeout",
    "illegal_move",
    "no_bestmove",
    "error",
];

fn print_reasons(reasons: &BTreeMap<String, u32>) {
    let total: u64 = reasons.values().map(|&count| u64::from(count)).sum();
    if total == 0 {
        return;
    }
    println!("\n終局理由（全 result 行: {total}、error 局・重複行を含む）");
    let ordered = REASON_ORDER.into_iter().chain(
        reasons
            .keys()
            .map(String::as_str)
            .filter(|reason| !REASON_ORDER.contains(reason)),
    );
    for reason in ordered {
        if let Some(&count) = reasons.get(reason).filter(|&&count| count > 0) {
            println!("  {reason}: {count} ({:.2}%)", f64::from(count) / total as f64 * 100.0);
        }
    }
    let max_moves = reasons.get("max_moves").copied().unwrap_or(0);
    println!(
        "  max_moves 到達率: {:.2}% ({max_moves}/{total})",
        f64::from(max_moves) / total as f64 * 100.0
    );
}

fn win_rate(wins: u32, losses: u32, draws: u32) -> f64 {
    let total = wins + losses + draws;
    if total == 0 {
        return 0.0;
    }
    wins as f64 / total as f64 * 100.0
}

// ---------------------------------------------------------------------------
// JSON出力
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn print_json(
    file_count: u32,
    total_done: u32,
    total_all: u32,
    matchups: &BTreeMap<(String, String), MatchupStats>,
    engines: &BTreeMap<String, EngineStats>,
    head_to_head: &BTreeMap<(String, String), HeadToHeadStats>,
    labels: &BTreeMap<String, String>,
    extra: &AggregatedExtraStats,
    sprt: Option<SprtJsonOutput>,
    by_startpos: Option<&StartposStats>,
) -> Result<()> {
    let pct = if total_all > 0 {
        total_done as f64 / total_all as f64 * 100.0
    } else {
        0.0
    };

    let json_matchups: Vec<JsonMatchup> = matchups
        .iter()
        .map(|((b, w), v)| JsonMatchup {
            black: labels.get(b).cloned().unwrap_or_else(|| b.clone()),
            white: labels.get(w).cloned().unwrap_or_else(|| w.clone()),
            done: v.done,
            total: v.total,
            black_wins: v.black_wins,
            white_wins: v.white_wins,
            draws: v.draws,
            files: v.files,
        })
        .collect();

    let mut engine_list: Vec<_> = engines.iter().collect();
    engine_list.sort_by(|(_, a), (_, b)| {
        let rate_a = win_rate(a.wins, a.losses, a.draws);
        let rate_b = win_rate(b.wins, b.losses, b.draws);
        rate_b.partial_cmp(&rate_a).unwrap_or(std::cmp::Ordering::Equal)
    });
    let json_engines: Vec<JsonEngine> = engine_list
        .iter()
        .map(|(id, s)| JsonEngine {
            id: labels.get(*id).cloned().unwrap_or_else(|| (*id).clone()),
            games: s.games,
            wins: s.wins,
            losses: s.losses,
            draws: s.draws,
            win_rate: win_rate(s.wins, s.losses, s.draws),
        })
        .collect();

    let json_h2h: Vec<JsonHeadToHead> = head_to_head
        .iter()
        .map(|((a, b), v)| JsonHeadToHead {
            engine_a: labels.get(a).cloned().unwrap_or_else(|| a.clone()),
            engine_b: labels.get(b).cloned().unwrap_or_else(|| b.clone()),
            done: v.done,
            a_wins: v.left_wins,
            b_wins: v.right_wins,
            draws: v.draws,
            a_win_rate: {
                let total = v.left_wins + v.right_wins + v.draws;
                if total > 0 {
                    v.left_wins as f64 / total as f64 * 100.0
                } else {
                    0.0
                }
            },
            elo_diff: elo_diff(v.left_wins, v.right_wins, v.draws),
            elo_ci95: elo_ci95(v.left_wins, v.right_wins, v.draws),
        })
        .collect();

    let mut engine_timing: Vec<_> = extra.engine_moves.iter().collect();
    engine_timing.sort_by(|(id_a, _), (id_b, _)| {
        let name_a = labels.get(*id_a).map_or(id_a.as_str(), |s| s.as_str());
        let name_b = labels.get(*id_b).map_or(id_b.as_str(), |s| s.as_str());
        name_a.cmp(name_b)
    });
    let json_engine_timing: Vec<JsonEngineTiming> = engine_timing
        .into_iter()
        .map(|(id, stats)| JsonEngineTiming {
            id: labels.get(id).cloned().unwrap_or_else(|| id.clone()),
            moves: stats.moves,
            average_elapsed_ms: average(stats.elapsed_ms_sum, stats.moves),
            average_think_limit_ms: average(stats.think_limit_ms_sum, stats.moves),
            timed_out: stats.timed_out,
            average_nps: if stats.eval_nps_count > 0 {
                Some(stats.eval_nps_sum as f64 / stats.eval_nps_count as f64)
            } else {
                None
            },
            average_depth: if stats.eval_depth_count > 0 {
                Some(stats.eval_depth_sum as f64 / stats.eval_depth_count as f64)
            } else {
                None
            },
            average_seldepth: if stats.eval_seldepth_count > 0 {
                Some(stats.eval_seldepth_sum as f64 / stats.eval_seldepth_count as f64)
            } else {
                None
            },
            average_nodes: if stats.eval_nodes_count > 0 {
                Some(stats.eval_nodes_sum as f64 / stats.eval_nodes_count as f64)
            } else {
                None
            },
            by_side: stats
                .by_side
                .iter()
                .map(|(label, bucket)| JsonTimingBucket {
                    label: label.clone(),
                    moves: bucket.moves,
                    average_elapsed_ms: average(bucket.elapsed_ms_sum, bucket.moves),
                })
                .collect(),
            by_ply_band: ["1-40", "41-80", "81-120", "121+"]
                .into_iter()
                .filter_map(|label| {
                    stats.by_ply_band.get(label).map(|bucket| JsonTimingBucket {
                        label: label.to_string(),
                        moves: bucket.moves,
                        average_elapsed_ms: average(bucket.elapsed_ms_sum, bucket.moves),
                    })
                })
                .collect(),
        })
        .collect();
    let decisive = extra.black_wins + extra.white_wins;

    let output = JsonOutput {
        by_startpos: by_startpos.map(StartposStats::json),
        files: file_count,
        progress: Progress {
            done: total_done,
            total: total_all,
            percent: pct,
        },
        matchups: json_matchups,
        engines: json_engines,
        head_to_head: json_h2h,
        extra: JsonExtra {
            reasons: extra.reasons.clone(),
            average_plies: if extra.completed_games > 0 {
                extra.total_plies as f64 / extra.completed_games as f64
            } else {
                0.0
            },
            black_win_rate_decisive: if decisive > 0 {
                extra.black_wins as f64 / decisive as f64 * 100.0
            } else {
                0.0
            },
            white_win_rate_decisive: if decisive > 0 {
                extra.white_wins as f64 / decisive as f64 * 100.0
            } else {
                0.0
            },
            completed_games: extra.completed_games,
            draws: extra.draws,
            error_games: extra.retry.error_games,
            error_pairs: extra.retry.error_pairs,
            retried_pairs: extra.retry.retried_pairs,
            exhausted_pairs: extra.retry.exhausted_pairs,
            invalid: extra.retry.exhausted_pairs > 0 || !extra.input_issues.is_empty(),
            input_issues: extra.input_issues.clone(),
            engine_timing: json_engine_timing,
        },
        sprt,
    };

    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sprt_nelo_bounds_accept_space_separated_negative_values() {
        use clap::Parser;

        for (nelo0, nelo1, expected0, expected1) in [
            ("-10", "0", -10.0, 0.0),
            ("-20", "-5", -20.0, -5.0),
            ("-10.5", "-0.5", -10.5, -0.5),
        ] {
            let cli = super::Cli::try_parse_from([
                "analyze_selfplay",
                "log.jsonl",
                "--sprt-nelo0",
                nelo0,
                "--sprt-nelo1",
                nelo1,
            ])
            .unwrap();
            assert_eq!(cli.sprt_nelo0, Some(expected0));
            assert_eq!(cli.sprt_nelo1, Some(expected1));
        }
    }

    #[test]
    fn decisive_rate_labels_use_the_same_denominator() {
        assert_eq!(
            super::format_decisive_rate("先手", 1, 1, 2),
            "先手決着局勝率:100.0%(1/1決着局、全2局)"
        );
        assert_eq!(
            super::format_decisive_rate("後手", 0, 0, 2),
            "後手決着局勝率:-（0決着局、全2局）"
        );
        assert_eq!(
            super::format_decisive_rate("先手", 0, 0, 0),
            "先手決着局勝率:-（0決着局、全0局）"
        );
    }

    use super::*;
    use clap::CommandFactory as _;
    use std::io::Write as _;

    #[test]
    fn meta_accepts_settings_with_and_without_seed() {
        let meta_json = |settings| {
            format!(
                r#"{{"settings":{settings},"engine_cmd":{{"path_black":"/b","path_white":"/w"}}}}"#
            )
        };

        for settings in [r#"{"games":2}"#, r#"{"games":2,"seed":42}"#] {
            let meta: MetaLog = serde_json::from_str(&meta_json(settings)).unwrap();
            assert_eq!(meta.settings.games, 2);
        }
    }

    #[test]
    fn h2h_places_sprt_test_on_the_left() {
        assert!(should_show_right_first("base", "test", Some("test"), Some("base")));
        assert!(!should_show_right_first("test", "base", Some("test"), Some("base")));
        assert!(!should_show_right_first("a", "b", Some("test"), Some("base")));
        assert!(!should_show_right_first("base", "test", None, None));
    }

    #[test]
    fn reverse_penta_swaps_win_and_loss_categories() {
        let penta = Penta {
            ll: 1,
            dl: 2,
            dd: 3,
            wl: 4,
            wd: 5,
            ww: 6,
        };
        let reversed = reverse_penta(penta);
        assert_eq!(
            reversed,
            Penta {
                ll: 6,
                dl: 5,
                dd: 3,
                wl: 4,
                wd: 2,
                ww: 1
            }
        );
        assert_eq!(reverse_penta(reversed), penta);
    }

    fn write_meta_jsonl(dir: &std::path::Path, name: &str, sprt_json: Option<&str>) -> String {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        let sprt_field = match sprt_json {
            Some(s) => format!(",\"sprt\":{s}"),
            None => String::new(),
        };
        writeln!(
            f,
            "{{\"type\":\"meta\",\"timestamp\":\"t\",\"settings\":{{\"games\":2}},\
             \"engine_cmd\":{{\"path_black\":\"/b\",\"path_white\":\"/w\",\
             \"label_black\":\"x\",\"label_white\":\"y\",\
             \"usi_options_black\":[],\"usi_options_white\":[]}}{sprt_field}}}"
        )
        .unwrap();
        path.display().to_string()
    }

    /// CLI でラベルが両方明示されていれば、CLI と合わない meta は無視される。
    /// 別 run 由来の異ラベル jsonl が混在しても bail! せず、CLI と合う meta を採用する。
    #[test]
    fn cli_labels_filter_unrelated_meta() {
        let dir = tempfile::tempdir().unwrap();
        let matching_sprt = "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":4.0,\"alpha\":0.05,\"beta\":0.05}";
        let unrelated_sprt = "{\"base_label\":\"v200\",\"test_label\":\"v201\",\"nelo0\":0.0,\"nelo1\":5.0,\"alpha\":0.01,\"beta\":0.01}";
        let a = write_meta_jsonl(dir.path(), "a.jsonl", Some(matching_sprt));
        let b = write_meta_jsonl(dir.path(), "b.jsonl", Some(unrelated_sprt));
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];

        let res = collect_sprt_meta(&files, Some("v100"), Some("v101")).unwrap();
        let got = res.expect("matching meta should be picked up");
        assert_eq!(got.base_label, "v100");
        assert_eq!(got.test_label, "v101");
        assert_eq!(got.nelo1, 4.0);
    }

    /// CLI で片方のみ指定された場合も、一致しない SPRT meta は無視される
    /// （infer_labels_from_meta のフィルタ規則と対称）。
    #[test]
    fn one_sided_cli_label_filters_unrelated_sprt_meta() {
        let dir = tempfile::tempdir().unwrap();
        let matching_sprt = "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":4.0,\"alpha\":0.05,\"beta\":0.05}";
        let unrelated_sprt = "{\"base_label\":\"v200\",\"test_label\":\"v201\",\"nelo0\":0.0,\"nelo1\":5.0,\"alpha\":0.01,\"beta\":0.01}";
        let a = write_meta_jsonl(dir.path(), "a.jsonl", Some(matching_sprt));
        let b = write_meta_jsonl(dir.path(), "b.jsonl", Some(unrelated_sprt));
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];

        let res = collect_sprt_meta(&files, Some("v100"), None).unwrap();
        let got = res.expect("matching meta should be picked up");
        assert_eq!(got.base_label, "v100");
        assert_eq!(got.test_label, "v101");

        let res = collect_sprt_meta(&files, None, Some("v201")).unwrap();
        let got = res.expect("matching meta should be picked up");
        assert_eq!(got.base_label, "v200");
        assert_eq!(got.test_label, "v201");
    }

    /// CLI ラベル未指定で異ラベルの meta が混在する場合は従来通り bail! する。
    #[test]
    fn without_cli_labels_conflicting_meta_bails() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl(
            dir.path(),
            "a.jsonl",
            Some(
                "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":4.0,\"alpha\":0.05,\"beta\":0.05}",
            ),
        );
        let b = write_meta_jsonl(
            dir.path(),
            "b.jsonl",
            Some(
                "{\"base_label\":\"v200\",\"test_label\":\"v201\",\"nelo0\":0.0,\"nelo1\":5.0,\"alpha\":0.01,\"beta\":0.01}",
            ),
        );
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let err = collect_sprt_meta(&files, None, None).unwrap_err();
        assert!(err.to_string().contains("SPRT ラベル"));
    }

    /// ラベル一致でもパラメータが違う場合は bail!。
    #[test]
    fn same_labels_different_params_bails() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl(
            dir.path(),
            "a.jsonl",
            Some(
                "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":4.0,\"alpha\":0.05,\"beta\":0.05}",
            ),
        );
        let b = write_meta_jsonl(
            dir.path(),
            "b.jsonl",
            Some(
                "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":5.0,\"alpha\":0.01,\"beta\":0.01}",
            ),
        );
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let err = collect_sprt_meta(&files, None, None).unwrap_err();
        assert!(err.to_string().contains("Wald パラメータ"));
    }

    /// sprt meta を含まない旧形式 jsonl は None を返す（呼び出し側で CLI 必須を要求）。
    #[test]
    fn legacy_jsonl_without_sprt_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl(dir.path(), "legacy.jsonl", None);
        let files: Vec<&str> = vec![a.as_str()];
        let res = collect_sprt_meta(&files, None, None).unwrap();
        assert!(res.is_none());
    }

    /// collect_sprt_penta は破損 result 行で bail する（サイレントにスキップしない）。
    /// JSONL が途中で壊れたケースで Penta/LLR が過小集計されるのを防止。
    #[test]
    fn collect_sprt_penta_bails_on_broken_result_line() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken_result.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // 先頭に有効な meta（base=a, test=b）、その後に壊れた result 行を入れる
        writeln!(
            f,
            "{{\"type\":\"meta\",\"timestamp\":\"t\",\"settings\":{{\"games\":2}},\
             \"engine_cmd\":{{\"path_black\":\"/a\",\"path_white\":\"/b\",\
             \"label_black\":\"a\",\"label_white\":\"b\",\
             \"usi_options_black\":[],\"usi_options_white\":[]}}}}"
        )
        .unwrap();
        // 壊れた result 行（outcome フィールドが数値で ResultLog パース失敗）
        writeln!(f, "{{\"type\":\"result\",\"outcome\":123}}").unwrap();
        drop(f);

        let err = collect_sprt_penta(&path.display().to_string(), "a", "b").unwrap_err();
        assert!(err.to_string().contains("resultパースエラー"));
    }

    fn write_retry_log(lines: &[&str]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{{\"type\":\"meta\",\"settings\":{{\"games\":2}},\
             \"engine_cmd\":{{\"path_black\":\"/base\",\"path_white\":\"/test\",\
             \"label_black\":\"base\",\"label_white\":\"test\"}}}}"
        )
        .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        (dir, path.display().to_string())
    }

    #[test]
    fn retry_generation_replaces_error_generation_for_direct_and_penta() {
        let (_dir, path) = write_retry_log(&[
            r#"{"type":"result","outcome":"white_win","winner":"test","plies":20,"pair_index":0,"pair_slot":0}"#,
            r#"{"type":"result","outcome":"draw","plies":0,"pair_index":0,"pair_slot":1,"error":true}"#,
            r#"{"type":"result","outcome":"white_win","winner":"test","plies":30,"pair_index":0,"pair_slot":0,"attempt":1}"#,
            r#"{"type":"result","outcome":"black_win","winner":"test","plies":40,"pair_index":0,"pair_slot":1,"attempt":1}"#,
        ]);

        let parsed = parse_normal_file(&path, false).unwrap();
        assert_eq!(parsed.done, 2);
        assert_eq!(parsed.black_wins, 0);
        assert_eq!(parsed.white_wins, 2);
        assert_eq!(parsed.draws, 0);
        assert_eq!(parsed.retry.error_games, 1);
        assert_eq!(parsed.retry.error_pairs, 1);
        assert_eq!(parsed.retry.retried_pairs, 1);
        assert_eq!(parsed.retry.exhausted_pairs, 0);

        let penta = collect_sprt_penta(&path, "base", "test").unwrap();
        assert_eq!(
            penta,
            Penta {
                ww: 1,
                ..Penta::ZERO
            },
            "live SPRT と同じ世代入力は retry 世代の WW 1 ペアだけになる"
        );
    }

    #[test]
    fn reasons_count_all_results_without_changing_wld_or_penta() {
        let (dir, path) = write_retry_log(&[
            r#"{"type":"result","outcome":"draw","reason":"sennichite"}"#,
            r#"{"type":"result","outcome":"white_win","winner":"test","reason":"sennichite_perpetual_check"}"#,
            r#"{"type":"result","outcome":"draw","reason":"max_moves"}"#,
            r#"{"type":"result","outcome":"draw","reason":"adjudication_draw"}"#,
            r#"{"type":"result","outcome":"black_win","winner":"base","reason":"adjudication_resign"}"#,
            r#"{"type":"result","outcome":"draw"}"#,
            r#"{"type":"result","outcome":"draw","reason":"error: worker panic","error":true}"#,
            r#"{"type":"result","outcome":"draw","reason":"error: engine exit","error":true}"#,
            r#"{"type":"result","outcome":"draw","reason":"max_moves","pair_index":0,"pair_slot":0}"#,
        ]);
        let parsed = parse_normal_file(&path, false).unwrap();
        assert_eq!((parsed.black_wins, parsed.white_wins, parsed.draws), (1, 1, 4));
        assert_eq!(parsed.done, 6);
        assert_eq!(
            parsed.extra.reasons,
            BTreeMap::from([
                ("sennichite".to_string(), 1),
                ("sennichite_perpetual_check".to_string(), 1),
                ("max_moves".to_string(), 2),
                ("adjudication_draw".to_string(), 1),
                ("adjudication_resign".to_string(), 1),
                ("unknown".to_string(), 1),
                ("error".to_string(), 2),
            ])
        );
        assert_eq!(
            collect_sprt_penta(&path, "base", "test").unwrap(),
            Penta {
                wd: 1,
                dd: 1,
                dl: 1,
                ..Penta::ZERO
            }
        );
        dir.close().unwrap();
    }

    #[test]
    fn direct_aggregation_keeps_first_result_for_duplicate_slot() {
        let (_dir, path) = write_retry_log(&[
            r#"{"type":"result","outcome":"black_win","winner":"base","plies":20,"pair_index":0,"pair_slot":0}"#,
            r#"{"type":"result","outcome":"white_win","winner":"test","plies":30,"pair_index":0,"pair_slot":0}"#,
            r#"{"type":"result","outcome":"white_win","winner":"base","plies":40,"pair_index":0,"pair_slot":1}"#,
        ]);

        let parsed = parse_normal_file(&path, false).unwrap();
        assert_eq!(parsed.done, 2);
        assert_eq!(parsed.black_wins, 2);
        assert_eq!(parsed.white_wins, 0);
    }

    #[test]
    fn attempt_defaults_to_zero_and_exhausted_pair_is_excluded() {
        let legacy: ResultLog =
            serde_json::from_str(r#"{"outcome":"draw","pair_index":7,"pair_slot":0}"#).unwrap();
        assert_eq!(legacy.attempt, 0);

        let (_dir, path) = write_retry_log(&[
            r#"{"type":"result","outcome":"draw","pair_index":0,"pair_slot":0,"attempt":2,"error":true}"#,
            r#"{"type":"result","outcome":"white_win","winner":"base","pair_index":0,"pair_slot":1,"attempt":2}"#,
        ]);
        let parsed = parse_normal_file(&path, false).unwrap();
        assert_eq!(parsed.done, 0);
        assert_eq!(parsed.retry.error_pairs, 1);
        assert_eq!(parsed.retry.retried_pairs, 1);
        assert_eq!(parsed.retry.exhausted_pairs, 1);
        assert_eq!(collect_sprt_penta(&path, "base", "test").unwrap(), Penta::ZERO);
    }

    fn write_meta_jsonl_labels(
        dir: &std::path::Path,
        name: &str,
        label_black: &str,
        label_white: &str,
        base_label: Option<&str>,
    ) -> String {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        let base_field = match base_label {
            Some(s) => format!(",\"base_label\":\"{s}\""),
            None => String::new(),
        };
        writeln!(
            f,
            "{{\"type\":\"meta\",\"timestamp\":\"t\",\"settings\":{{\"games\":2}},\
             \"engine_cmd\":{{\"path_black\":\"/b\",\"path_white\":\"/w\",\
             \"label_black\":\"{label_black}\",\"label_white\":\"{label_white}\",\
             \"usi_options_black\":[],\"usi_options_white\":[]}}{base_field}}}"
        )
        .unwrap();
        path.display().to_string()
    }

    /// meta の base_label 記録（tournament --base-label）があればそれを base とする。
    #[test]
    fn infer_uses_meta_base_label() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "cand", "anchor", Some("anchor"));
        let files: Vec<&str> = vec![a.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert_eq!(inf.base, "anchor");
        assert_eq!(inf.test, "cand");
        assert!(!inf.assumed);
    }

    /// CLI で片方のみ指定された場合、もう片方をペアの残りラベルで補完する。
    /// CLI 指定は meta の base_label 記録より優先される。
    #[test]
    fn infer_completes_one_sided_cli_label() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "x", "y", Some("x"));
        let files: Vec<&str> = vec![a.as_str()];

        let inf = infer_labels_from_meta(&files, Some("y"), None).unwrap().unwrap();
        assert_eq!(inf.base, "y");
        assert_eq!(inf.test, "x");

        let inf = infer_labels_from_meta(&files, None, Some("y")).unwrap().unwrap();
        assert_eq!(inf.base, "x");
        assert_eq!(inf.test, "y");
        assert!(!inf.assumed);
    }

    /// 片方のラベルだけが "base" を含むなら、それを base と推定する。
    #[test]
    fn infer_base_name_heuristic() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "ftfact-100", "base-100", None);
        let files: Vec<&str> = vec![a.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert_eq!(inf.base, "base-100");
        assert_eq!(inf.test, "ftfact-100");
        assert!(!inf.assumed);
    }

    /// base_label 記録がラベル組に含まれない場合は無視して後続の推定にフォールバックする。
    #[test]
    fn infer_ignores_base_label_not_in_pair() {
        let dir = tempfile::tempdir().unwrap();
        let a =
            write_meta_jsonl_labels(dir.path(), "a.jsonl", "ftfact-100", "base-100", Some("v999"));
        let files: Vec<&str> = vec![a.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert_eq!(inf.base, "base-100");
        assert_eq!(inf.test, "ftfact-100");
        assert!(!inf.assumed);
    }

    /// 役割を示す情報が皆無なら label_black=test の既定に落ち、assumed=true になる。
    #[test]
    fn infer_falls_back_to_label_black_as_test() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "v100", "v101", None);
        let files: Vec<&str> = vec![a.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert_eq!(inf.test, "v100");
        assert_eq!(inf.base, "v101");
        assert!(inf.assumed);
    }

    /// 両ラベルが "base" を含む場合はヒューリスティックを使わず既定に落ちる。
    #[test]
    fn infer_ambiguous_base_names_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "base-a", "base-b", None);
        let files: Vec<&str> = vec![a.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert!(inf.assumed);
    }

    /// 同一ラベル組でもファイル間で base_label 記録が矛盾する場合は bail する
    /// （入力順で base/test の符号が反転するのを防ぐ）。
    #[test]
    fn infer_conflicting_base_label_records_bail() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "cand", "anchor", Some("anchor"));
        let b = write_meta_jsonl_labels(dir.path(), "b.jsonl", "cand", "anchor", Some("cand"));
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let err = infer_labels_from_meta(&files, None, None).unwrap_err();
        assert!(err.to_string().contains("base_label"));
    }

    /// base_label 記録を持つファイルと持たないファイルの混在は矛盾ではなく、
    /// 記録を持つ側から base を解決する。
    #[test]
    fn infer_merges_base_label_from_later_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "cand", "anchor", None);
        let b = write_meta_jsonl_labels(dir.path(), "b.jsonl", "cand", "anchor", Some("anchor"));
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let inf = infer_labels_from_meta(&files, None, None).unwrap().unwrap();
        assert_eq!(inf.base, "anchor");
        assert_eq!(inf.test, "cand");
        assert!(!inf.assumed);
    }

    /// 入力ファイル間でラベル組が一致しない場合は bail する。
    #[test]
    fn infer_conflicting_label_pairs_bails() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "x", "y", None);
        let b = write_meta_jsonl_labels(dir.path(), "b.jsonl", "p", "q", None);
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let err = infer_labels_from_meta(&files, None, None).unwrap_err();
        assert!(err.to_string().contains("ラベル組"));
    }

    /// CLI ラベル指定があれば、それを含まない別 run の meta は無視して bail しない。
    #[test]
    fn infer_cli_label_filters_unrelated_meta() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "x", "y", None);
        let b = write_meta_jsonl_labels(dir.path(), "b.jsonl", "p", "q", None);
        let files: Vec<&str> = vec![a.as_str(), b.as_str()];
        let inf = infer_labels_from_meta(&files, Some("y"), None).unwrap().unwrap();
        assert_eq!(inf.base, "y");
        assert_eq!(inf.test, "x");
    }

    /// 同一ラベル同士（自己対局）は役割を割り当てられないため None を返す。
    #[test]
    fn infer_identical_labels_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_meta_jsonl_labels(dir.path(), "a.jsonl", "same", "same", None);
        let files: Vec<&str> = vec![a.as_str()];
        let res = infer_labels_from_meta(&files, None, None).unwrap();
        assert!(res.is_none());
    }

    /// 破損 JSON の先頭行は当該ファイルのみスキップし、他ファイルから収集できる。
    /// （警告の eprintln! 出力はテストでは捕捉していない）
    #[test]
    fn broken_json_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.jsonl");
        std::fs::write(&broken, "{not json\n").unwrap();
        let good = write_meta_jsonl(
            dir.path(),
            "good.jsonl",
            Some(
                "{\"base_label\":\"v100\",\"test_label\":\"v101\",\"nelo0\":0.0,\"nelo1\":4.0,\"alpha\":0.05,\"beta\":0.05}",
            ),
        );
        let broken_str = broken.display().to_string();
        let files: Vec<&str> = vec![broken_str.as_str(), good.as_str()];
        let res = collect_sprt_meta(&files, None, None).unwrap();
        let got = res.expect("good file should still provide meta");
        assert_eq!(got.base_label, "v100");
    }
    #[test]
    fn by_startpos_prefers_result_position_and_preserves_names() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cycle.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({"type":"meta", "settings":{"games":1}, "engine_cmd":{
                "path_black":"base", "path_white":"test", "label_black":"base", "label_white":"test"
            }})
        )
        .unwrap();
        for slot in 0..2 {
            writeln!(file, "{}", serde_json::json!({"type":"result", "game_id":slot,
                "pair_index":0, "pair_slot":slot, "outcome":"draw", "plies":0,
                "startpos_idx":0, "startpos":"position startpos moves 7g7f", "startpos_name":"opening"
            })).unwrap();
        }
        drop(file);
        std::fs::write(
            dir.path().join("meta.json"),
            serde_json::json!({
                "start_positions":["position startpos"]
            })
            .to_string(),
        )
        .unwrap();
        for with_meta in [true, false] {
            if !with_meta {
                std::fs::remove_file(dir.path().join("meta.json")).unwrap();
            }
            let stats = parse_normal_file(path.to_str().unwrap(), true)
                .unwrap()
                .extra
                .by_startpos
                .unwrap();
            assert_eq!(stats.rows.len(), 1);
            assert_eq!(stats.rows["position startpos moves 7g7f"].games, 2);
            assert_eq!(stats.excluded_games, 0);
            assert_eq!(stats.json()["rows"][0]["startpos_name"], "opening");
            let mut merged = StartposStats::default();
            merged.merge(stats);
            assert_eq!(merged.json()["rows"][0]["startpos_name"], "opening");
        }
    }

    #[test]
    fn by_startpos_merges_runs_and_excludes_failed_attempts_and_legacy() {
        let mut combined = StartposStats::default();
        for reverse in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let positions = if reverse {
                vec![
                    "position startpos moves 7g7f",
                    "position startpos moves 2g2f",
                ]
            } else {
                vec![
                    "position startpos moves 2g2f",
                    "position startpos moves 7g7f",
                ]
            };
            std::fs::write(
                dir.path().join("meta.json"),
                serde_json::json!({"start_positions": positions}).to_string(),
            )
            .unwrap();
            for file_index in 0..2 {
                let path = dir.path().join(format!("{file_index}.jsonl"));
                let mut file = std::fs::File::create(&path).unwrap();
                writeln!(file, "{}", serde_json::json!({"type":"meta","settings":{"games":8},"engine_cmd":{"path_black":"a","path_white":"b"}})).unwrap();
                // error 世代は正常な相方も含めて除外。再試行だけを採用する。
                for (id, pair, slot, attempt, error, outcome, plies, index) in [
                    (0, 0, 0, 0, false, "black_win", 40, Some(0)),
                    (1, 0, 1, 0, true, "draw", 40, Some(0)),
                    (2, 0, 0, 1, false, "black_win", 40, Some(0)),
                    (3, 0, 1, 1, false, "white_win", 20, Some(0)),
                    (4, 1, 0, 0, false, "draw", 10, Some(1)),
                    (5, 1, 1, 0, false, "draw", 9, Some(1)),
                    (6, 2, 0, 0, false, "draw", 0, None),
                    (7, 2, 1, 0, false, "draw", 0, Some(99)),
                ] {
                    for ply in 1..=plies {
                        let usi = if file_index == 1 && ply == 20 {
                            "2g2f"
                        } else {
                            "7g7f"
                        };
                        writeln!(file, "{}", serde_json::json!({"type":"move","game_id":id,"ply":ply,"side_to_move":"black","engine":"a","elapsed_ms":100,"think_limit_ms":100,"timed_out":false,"move_usi":usi})).unwrap();
                    }
                    let result = serde_json::json!({"type":"result","game_id":id,"pair_index":pair,"pair_slot":slot,"attempt":attempt,"error":error,"outcome":outcome,"plies":plies,"startpos_idx":index,"reason":"max_moves"});
                    writeln!(file, "{result}").unwrap();
                    // 同一スロットの重複も通常集計と同じく除外。
                    if id == 2 {
                        writeln!(file, "{result}").unwrap();
                    }
                }
                drop(file);
                let parsed = parse_normal_file(path.to_str().unwrap(), true).unwrap();
                assert_eq!(parsed.done, 6);
                combined.merge(parsed.extra.by_startpos.unwrap());
            }
        }
        assert_eq!(combined.excluded_games, 8);
        assert_eq!(
            combined.rows.keys().cloned().collect::<Vec<_>>(),
            vec![
                "position startpos moves 2g2f",
                "position startpos moves 7g7f"
            ]
        );
        for row in combined.rows.values() {
            assert_eq!((row.games, row.black_wins, row.white_wins, row.draws), (8, 2, 2, 4));
            assert_eq!(row.reasons["max_moves"], 8);
            assert_eq!(row.plies, 158);
            assert_eq!(row.elapsed_ms, 15800);
            assert_eq!(row.prefix_games, [6, 4, 2]);
            assert_eq!(row.prefix_counts(), [1, 2, 2]);
        }
        let json = combined.json();
        assert_eq!(json["rows"][0]["black_score_rate"], 0.5);
        assert_eq!(json["rows"][0]["average_seconds"], 1.975);
        assert_eq!(json["rows"][0]["average_plies"], 19.75);
    }

    #[test]
    fn by_startpos_timeout_counts_elapsed_but_not_unapplied_move_at_boundaries() {
        for boundary in [10, 20, 40] {
            let mut lines = Vec::new();
            // 同じ ply 数でも、時間切れ側の最終手は盤上に適用されていない。
            for game_id in 0..2 {
                for ply in 1..=boundary {
                    lines.push(
                        serde_json::json!({
                            "type":"move", "game_id":game_id, "ply":ply,
                            "side_to_move":"black", "engine":"base",
                            "elapsed_ms":100, "think_limit_ms":100,
                            "timed_out":game_id == 0 && ply == boundary, "move_usi":"7g7f"
                        })
                        .to_string(),
                    );
                }
                lines.push(serde_json::json!({
                    "type":"result", "game_id":game_id, "pair_index":0,
                    "pair_slot":game_id, "outcome":"white_win", "plies":boundary,
                    "startpos_idx":0, "reason":if game_id == 0 { "timeout" } else { "max_moves" }
                }).to_string());
            }
            let (dir, path) =
                write_retry_log(&lines.iter().map(String::as_str).collect::<Vec<_>>());
            std::fs::write(
                dir.path().join("meta.json"),
                serde_json::json!({"start_positions":["position startpos"]}).to_string(),
            )
            .unwrap();
            let stats = parse_normal_file(&path, true).unwrap().extra.by_startpos.unwrap();
            let row = &stats.rows["position startpos"];
            assert_eq!(row.games, 2);
            assert_eq!(row.elapsed_ms, 2 * boundary * 100);
            for (i, len) in [10, 20, 40].into_iter().enumerate() {
                let expected = if len < boundary {
                    2
                } else {
                    u64::from(len == boundary)
                };
                assert_eq!(row.prefix_games[i], expected);
                assert_eq!(row.prefix_counts()[i], usize::from(len <= boundary));
            }
        }
    }

    #[test]
    fn by_startpos_compact_prefixes_distinguish_moves_and_normalize_usi() {
        // 各組は同じ盤上の手。組同士は成り・移動元・移動先・打つ駒・pass が異なる。
        let variants = [
            ["7c7b", "7c7bextra"],
            ["7c7b+", "7c7b+extra"],
            ["P*7b", "P*7bextra"],
            ["S*7b", "S*7bextra"],
            ["pass", "0000"],
            ["6c7b", "6c7bextra"],
            ["7c6b", "7c6bextra"],
        ];
        for changed_ply in [1, 10, 20, 40, 41] {
            let mut lines = Vec::new();
            for (game_id, usi) in variants.into_iter().flatten().enumerate() {
                for ply in 1..=41 {
                    lines.push(
                        serde_json::json!({
                            "type":"move", "game_id":game_id, "ply":ply,
                            "side_to_move":"black", "engine":"base",
                            "elapsed_ms":100, "think_limit_ms":100, "timed_out":false,
                            "move_usi":if ply == changed_ply { usi } else { "7g7f" }
                        })
                        .to_string(),
                    );
                }
                lines.push(
                    serde_json::json!({
                        "type":"result", "game_id":game_id, "pair_index":game_id / 2,
                        "pair_slot":game_id % 2, "outcome":"draw", "plies":41,
                        "startpos_idx":0, "reason":"max_moves"
                    })
                    .to_string(),
                );
            }
            let (dir, path) =
                write_retry_log(&lines.iter().map(String::as_str).collect::<Vec<_>>());
            std::fs::write(
                dir.path().join("meta.json"),
                serde_json::json!({"start_positions":["position startpos"]}).to_string(),
            )
            .unwrap();
            let stats = parse_normal_file(&path, true).unwrap().extra.by_startpos.unwrap();
            let row = &stats.rows["position startpos"];
            assert_eq!(row.prefix_games, [14; 3]);
            assert_eq!(row.elapsed_ms, 14 * 41 * 100);
            assert_eq!(
                row.prefix_counts(),
                [10, 20, 40].map(|len| if changed_ply <= len {
                    variants.len()
                } else {
                    1
                })
            );
            assert_eq!(
                stats.json(),
                parse_normal_file(&path, true).unwrap().extra.by_startpos.unwrap().json()
            );
        }
    }

    #[test]
    fn by_startpos_missing_move_stops_contiguous_prefix() {
        for missing_ply in [1, 10, 20, 40] {
            let mut lines = Vec::new();
            for game_id in 0..2 {
                for ply in (1..=41).filter(|&ply| ply != missing_ply) {
                    lines.push(
                        serde_json::json!({
                            "type":"move", "game_id":game_id, "ply":ply,
                            "side_to_move":"black", "engine":"base",
                            "elapsed_ms":100, "think_limit_ms":100, "timed_out":false,
                            "move_usi":"pass"
                        })
                        .to_string(),
                    );
                }
                lines.push(
                    serde_json::json!({
                        "type":"result", "game_id":game_id, "pair_index":0,
                        "pair_slot":game_id, "outcome":"draw", "plies":41,
                        "startpos_idx":0, "reason":"max_moves"
                    })
                    .to_string(),
                );
            }
            let (dir, path) =
                write_retry_log(&lines.iter().map(String::as_str).collect::<Vec<_>>());
            std::fs::write(
                dir.path().join("meta.json"),
                serde_json::json!({"start_positions":["position startpos"]}).to_string(),
            )
            .unwrap();
            let stats = parse_normal_file(&path, true).unwrap().extra.by_startpos.unwrap();
            let row = &stats.rows["position startpos"];
            assert_eq!(row.prefix_games, [10, 20, 40].map(|len| 2 * u64::from(len < missing_ply)));
            assert_eq!(row.prefix_counts(), [10, 20, 40].map(|len| usize::from(len < missing_ply)));
        }
    }

    #[test]
    fn by_startpos_missing_or_broken_meta_counts_exclusions() {
        let (dir, path) = write_retry_log(&[
            r#"{"type":"result","outcome":"draw","startpos_idx":0}"#,
            r#"{"type":"result","outcome":"draw","startpos_idx":0}"#,
        ]);
        for contents in [None, Some("{broken"), Some(r#"{"start_positions":[]}"#)] {
            if let Some(contents) = contents {
                std::fs::write(dir.path().join("meta.json"), contents).unwrap();
            }
            let stats = parse_normal_file(&path, true).unwrap().extra.by_startpos.unwrap();
            assert_eq!(stats.excluded_games, 2);
            assert!(stats.rows.is_empty());
        }
        assert!(parse_normal_file(&path, false).unwrap().extra.by_startpos.is_none());
    }

    #[test]
    fn job_spec_covers_every_argument() {
        assert_eq!(job_cli::check_spec(Cli::command(), &JOB_SPEC), Vec::<String>::new());
    }

    #[test]
    fn describe_json_lists_every_argument() {
        let json = serde_json::to_value(job_cli::describe(Cli::command(), &JOB_SPEC)).unwrap();
        assert_eq!(json["tool"], "analyze_selfplay");
        assert_eq!(json["capabilities"]["resume"]["mode"], "none");
        let args = json["command"]["args"].as_array().unwrap();
        assert_eq!(args.len(), JOB_SPEC.args.len() + 4);
        assert!(args.iter().all(|arg| arg["ui"]["gui"] != "blocked"));
    }

    fn validate_cli(argv: &[&str]) -> (serde_json::Value, Option<Vec<String>>) {
        let cli =
            Cli::try_parse_from(std::iter::once("analyze_selfplay").chain(argv.iter().copied()))
                .expect("parse");
        let mut validation = Validation::new();
        let prepared = validate(&cli, &mut validation);
        let report = serde_json::to_value(validation.into_report(prepared.as_ref().err()));
        (report.expect("json"), prepared.ok().map(|prepared| prepared.files))
    }

    #[test]
    fn validation_expands_run_directories_and_skips_auxiliary_logs() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "b.jsonl",
            "a.jsonl",
            "a.summary.jsonl",
            ENGINE_INIT_FILE_NAME,
            CONTROL_HISTORY_FILE_NAME,
            "meta.json",
        ] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let (report, files) = validate_cli(&[dir.path().to_str().unwrap(), "--sprt-nelo1", "3"]);
        assert_eq!(report["ok"], true, "{report}");
        let names: Vec<String> = files
            .unwrap()
            .iter()
            .map(|file| Path::new(file).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.jsonl", "b.jsonl"]);
        // 集計する 2 本と、一緒に読む meta.json・engine_init.jsonl。
        assert_eq!(report["plan"]["inputs"].as_array().unwrap().len(), 4);
        assert_eq!(report["plan"]["outputs"], serde_json::json!([]));
        assert_eq!(report["warnings"][0]["code"], "ignored_arg");
        assert_eq!(report["deferred_checks"][0]["code"], "log_content");
    }

    #[test]
    fn validation_reports_missing_inputs_and_bad_sweep_values() {
        let dir = tempfile::tempdir().unwrap();
        let (empty, _) = validate_cli(&[dir.path().to_str().unwrap()]);
        assert_eq!(empty["ok"], false);
        assert_eq!(empty["errors"][0]["code"], "input_not_found");

        let missing = dir.path().join("none.jsonl");
        let (report, _) = validate_cli(&[missing.to_str().unwrap()]);
        assert_eq!(report["errors"][0]["code"], "input_not_found");
        assert_eq!(report["errors"][0]["args"], serde_json::json!(["files"]));

        let log = dir.path().join("a.jsonl");
        std::fs::write(&log, "").unwrap();
        let (report, _) = validate_cli(&[
            log.to_str().unwrap(),
            "--adjudication-sweep",
            "--sweep-movecounts",
            "0,2",
        ]);
        assert_eq!(report["errors"][0]["code"], "invalid_value");
        assert_eq!(
            report["errors"][0]["args"],
            serde_json::json!(["sweep_scores", "sweep_movecounts"])
        );
    }

    #[test]
    fn validation_rejects_explicit_sprt_arguments_that_the_run_would_reject() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("a.jsonl");
        std::fs::write(&log, "").unwrap();
        let log = log.to_str().unwrap();

        let (same, _) = validate_cli(&[
            log,
            "--sprt",
            "--sprt-base-label",
            "x",
            "--sprt-test-label",
            "x",
        ]);
        assert_eq!(same["ok"], false);
        assert_eq!(same["errors"][0]["code"], "invalid_value");
        assert_eq!(
            same["errors"][0]["args"],
            serde_json::json!(["sprt_base_label", "sprt_test_label"])
        );

        let (alpha, _) = validate_cli(&[log, "--sprt", "--sprt-alpha", "0"]);
        assert_eq!(alpha["ok"], false);
        assert_eq!(alpha["errors"][0]["args"], serde_json::json!(["sprt_alpha"]));

        let (nelo, _) = validate_cli(&[log, "--sprt", "--sprt-nelo0", "5", "--sprt-nelo1", "5"]);
        assert_eq!(nelo["errors"][0]["args"], serde_json::json!(["sprt_nelo0", "sprt_nelo1"]));

        let (ok, _) = validate_cli(&[log, "--sprt", "--sprt-alpha", "0.1", "--sprt-nelo0", "-5"]);
        assert_eq!(ok["ok"], true, "{ok}");
        let (unused, _) = validate_cli(&[log, "--sprt-alpha", "0"]);
        assert_eq!(unused["ok"], true, "{unused}");
    }

    #[test]
    fn run_metadata_next_to_the_logs_is_protected_from_the_status_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.jsonl"), "").unwrap();
        let meta = dir.path().join("meta.json");
        std::fs::write(&meta, "{}").unwrap();
        let cli = Cli::try_parse_from(["analyze_selfplay", dir.path().to_str().unwrap()]).unwrap();
        let mut validation = Validation::new();
        protect_job_paths(&cli, &mut validation);
        let prepared = validate(&cli, &mut validation);
        let job_args = job_cli::JobArgs {
            job_status_file: Some(meta.clone()),
            ..job_cli::JobArgs::default()
        };
        assert!(
            job_cli::start_job(&JOB_SPEC, &job_args, job_cli::Mode::Run, validation, &prepared)
                .is_err()
        );
        assert_eq!(std::fs::read(&meta).unwrap(), b"{}");
    }
}
