//! 探索エンジンのエントリポイント
//!
//! USIプロトコルから呼び出すためのハイレベルインターフェース。

use crate::eval::EvalHash;
use crate::time::Instant;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

#[cfg(target_os = "linux")]
use super::ContinuationHistories;
#[cfg(target_os = "linux")]
use super::numa::{NumaPlan, NumaReplicas, NumaTopology};
use super::time_manager::{
    DEFAULT_MAX_MOVES_TO_DRAW, calculate_falling_eval, calculate_time_reduction,
    normalize_nodes_effort,
};
use super::{
    DEFAULT_DRAW_VALUE_BLACK, DEFAULT_DRAW_VALUE_WHITE, LimitsType, NumaPolicy, RootMove,
    SearchTuneParams, SearchWorker, SharedHistories, Skill, SkillOptions, ThreadPool,
    TimeManagement, TimePoint,
};
use crate::movegen::{MoveList, generate_legal_all_with_pass};
use crate::position::Position;
use crate::tt::TranspositionTable;
use crate::types::{Bound, Color, Depth, EnteringKingRule, MAX_PLY, Move, Value};

// =============================================================================
// SearchInfo - 探索情報（USI info出力用）
// =============================================================================

/// 探索情報（USI info出力用）
#[derive(Debug, Clone)]
pub struct SearchInfo {
    /// 探索深さ
    pub depth: Depth,
    /// 選択的深さ
    pub sel_depth: i32,
    /// 最善手のスコア
    pub score: Value,
    /// `score` の種類。探索窓の外で返った値は下界・上界になる
    pub bound: Bound,
    /// 探索ノード数
    pub nodes: u64,
    /// 経過時間（ミリ秒）
    pub time_ms: u64,
    /// NPS (nodes per second)
    pub nps: u64,
    /// 置換表使用率（千分率）
    pub hashfull: u32,
    /// Principal Variation（Search::go が公開する値は合法な接頭列。不正な続きは省略）
    pub pv: Vec<Move>,
    /// MultiPV番号（1-indexed）
    pub multi_pv: usize,
}

impl SearchInfo {
    /// USI形式のinfo文字列を生成
    pub fn to_usi_string(&self) -> String {
        let score_str =
            if self.score.is_mate_score() && self.score.raw().abs() < Value::INFINITE.raw() {
                // USIでは手数(plies)で出力し、負値は自分が詰まされる側を示す
                let mate_ply = self.score.mate_ply();
                let signed_ply = if self.score.is_loss() {
                    -mate_ply
                } else {
                    mate_ply
                };
                format!("mate {signed_ply}")
            } else {
                format!("cp {}", self.score.to_cp())
            };
        let score_str = match self.bound {
            Bound::Lower => format!("{score_str} lowerbound"),
            Bound::Upper => format!("{score_str} upperbound"),
            Bound::Exact | Bound::None => score_str,
        };

        let mut s = format!(
            "info depth {depth} seldepth {sel_depth} multipv {multi_pv} score {score} nodes {nodes} time {time_ms} nps {nps} hashfull {hashfull}",
            depth = self.depth,
            sel_depth = self.sel_depth,
            multi_pv = self.multi_pv,
            score = score_str,
            nodes = self.nodes,
            time_ms = self.time_ms,
            nps = self.nps,
            hashfull = self.hashfull
        );

        if !self.pv.is_empty() {
            s.push_str(" pv");
            for m in &self.pv {
                s.push(' ');
                s.push_str(&m.to_usi());
            }
        }

        s
    }
}

/// aspiration windowを計算
///
/// `stability` は評価値と最善手がともに安定した直前までの反復の数。
pub(crate) fn compute_aspiration_window(
    rm: &RootMove,
    thread_id: usize,
    stability: i32,
    tune_params: &SearchTuneParams,
) -> (Value, Value, Value) {
    // mean_squared_score がない場合は巨大なdeltaでフルウィンドウにする
    let fallback = {
        let inf = Value::INFINITE.raw() as i64;
        inf * inf
    };
    let mean_sq = rm.mean_squared_score.unwrap_or(fallback).abs();
    let mean_sq = mean_sq.min((Value::INFINITE.raw() as i64) * (Value::INFINITE.raw() as i64));

    let thread_offset = (thread_id % 8) as i32;
    let divisor = tune_params.aspiration_mean_sq_div.max(1) as i64;
    let mut delta_raw = tune_params.aspiration_delta_base
        + thread_offset
        + (mean_sq / divisor).min(i32::MAX as i64) as i32;
    if tune_params.asp_stability_sub > 0 {
        let narrowing =
            tune_params.asp_stability_sub * stability.min(tune_params.asp_stability_cap);
        // 再探索では幅を delta / 3 ずつ広げるので、3 未満に狭めると広がらなくなる。
        delta_raw = delta_raw.saturating_sub(narrowing).max(delta_raw.min(3));
    }
    let delta = Value::new(delta_raw);
    let alpha_raw = (rm.average_score.raw() - delta.raw()).max(-Value::INFINITE.raw());
    let beta_raw = (rm.average_score.raw() + delta.raw()).min(Value::INFINITE.raw());

    (Value::new(alpha_raw), Value::new(beta_raw), delta)
}

/// 根の手の前の反復の評価値から、この反復を詰みを狙う探索にするかを決める。
///
/// 閾値は深さが浅いほど高く、`threshold_base + 220000 / (root_depth * root_depth)`。
/// `threshold_base` が `Value::MATE` 以上なら常に偽。
pub(crate) fn seek_mate_for(previous_score: Value, root_depth: Depth, threshold_base: i32) -> bool {
    if threshold_base >= Value::MATE.raw() {
        return false;
    }
    // 前の反復で読んでいない手は -INFINITE のまま。
    let score = previous_score.raw().abs();
    if score >= Value::INFINITE.raw() {
        return false;
    }
    let depth = root_depth.max(1);
    score >= threshold_base + 220_000 / (depth * depth)
}

/// 目安時間の判定を票で決める go なら、票を入れるスレッドの数 (main を含む) を返す。
///
/// 補助スレッドが探索しない go、ponder (補助スレッドが ponderhit を受け取らない)、rtime、
/// 秒読みを使い切る局面では `None` を返し、main だけで判定する。
#[cfg(any(not(target_arch = "wasm32"), test))]
fn soft_stop_voters(
    pct: u32,
    limits: &LimitsType,
    active_helpers: usize,
    final_push: bool,
) -> Option<usize> {
    (pct > 0
        && active_helpers > 0
        && limits.use_time_management()
        && !limits.ponder
        && limits.rtime == 0
        && !final_push)
        .then_some(1 + active_helpers)
}

fn ms_to_nodes(ms: TimePoint, nodes_per_ms: u64) -> u64 {
    u64::try_from(ms.max(0)).unwrap_or(0).saturating_mul(nodes_per_ms)
}

/// 詰みスコアに対する深さ打ち切り判定
#[inline]
fn proven_mate_depth_exceeded(best_value: Value, depth: Depth) -> bool {
    if best_value.is_win() || best_value.is_loss() {
        let mate_ply = best_value.mate_ply();
        return (mate_ply + 2) * 5 / 2 < depth;
    }

    false
}

// =============================================================================
// SearchResult - 探索結果
// =============================================================================

/// 探索結果
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// 最善手
    pub best_move: Move,
    /// Ponder手（相手の予想応手）
    pub ponder_move: Move,
    /// 最善手のスコア
    pub score: Value,
    /// `score` の種類。中断した反復の結果を返すとき、下界・上界になることがある
    pub bound: Bound,
    /// 完了した探索深さ
    pub depth: Depth,
    /// 探索ノード数
    pub nodes: u64,
    /// Principal Variation（読み筋）。不正な続きは省略し、合法な接頭列だけを返す。
    pub pv: Vec<Move>,
    /// 探索統計レポート（search-stats feature有効時のみ内容あり）
    pub stats_report: String,
}

// =============================================================================
// PonderhitHandle - ponderhit 通知用のハンドル
// =============================================================================

/// Ponderhit を外部スレッドから signal するための clone 可能な handle。
///
/// `Search::ponderhit_handle()` で取得し、driver / コントローラスレッドから
/// `signal()` を呼ぶことで、探索ループ内部の ponderhit flag を立てる。
///
/// `Arc<AtomicBool>` を直接公開するのではなく型で wrap することで、
/// 外部からの誤った `store(false)` 等の操作を防ぐ。
///
/// # Lifetime
/// 内部に `Arc<AtomicBool>` を保持しているため、生成元の `Search` が
/// drop された後でも `signal()` 呼び出しは安全 (panic しない) だが、
/// 観測者がいないため no-op となる。
///
/// # `reset_flags` との相互作用
/// `Search::reset_flags()` 呼び出し後は内部 flag が clear されるため、
/// 必要に応じて再度 `signal()` を呼ぶ必要がある。
#[derive(Clone, Debug)]
pub struct PonderhitHandle {
    flag: Arc<AtomicBool>,
}

impl PonderhitHandle {
    /// Ponderhit を通知する。
    ///
    /// 複数回呼んでも安全 (冪等)。Search 側が観測 swap で消費するまで
    /// flag は立ったままになる。
    pub fn signal(&self) {
        // Relaxed: 観測側 (search_with_callback の swap 三箇所) も Relaxed。
        // flag 自体が唯一の同期点で、ponderhit 前に書いた他メモリの観測を
        // 探索側に保証する必要は無い。
        self.flag.store(true, Ordering::Relaxed);
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<PonderhitHandle>;
};

// =============================================================================
// Search - 探索エンジン
// =============================================================================

/// 探索エンジン
///
/// USIプロトコルから呼び出すための主要インターフェース。
/// デフォルトのEvalHashサイズ（MB）
pub const DEFAULT_EVAL_HASH_SIZE_MB: usize = 64;

/// 探索状態と補助探索スレッドを所有する。
/// native build では破棄時に補助探索へ停止を要求し、終了を待つ。
pub struct Search {
    /// 置換表
    tt: Arc<TranspositionTable>,
    /// 評価ハッシュ（NNUE評価値キャッシュ）
    eval_hash: Arc<EvalHash>,
    /// 置換表のサイズ（MB）
    tt_size_mb: usize,
    /// EvalHashのサイズ（MB）
    eval_hash_size_mb: usize,
    /// EvalHash の確保時に Large Pages を試みるか。
    eval_hash_large_pages: bool,
    /// 停止フラグ
    stop: Arc<AtomicBool>,
    /// ponderhit通知フラグ
    ponderhit_flag: Arc<AtomicBool>,
    /// 探索開始時刻
    start_time: Option<Instant>,
    /// 時間オプション
    time_options: super::TimeOptions,
    /// 局面数で数える時計の手番ごとの残り（局面数）。対局の最初の go で持ち時間から作る。
    nodes_time_remaining: [Option<u64>; Color::NUM],
    /// Skill Level オプション
    skill_options: SkillOptions,

    /// 探索スレッド数
    num_threads: usize,
    #[cfg(not(target_arch = "wasm32"))]
    game_mate_config: Option<super::game_mate::Config>,
    #[cfg(not(target_arch = "wasm32"))]
    game_mate: super::game_mate::GameMateSearch,
    /// 探索スレッドプール（helper threads）
    thread_pool: ThreadPool,
    /// main と helper の全スレッドで共有する履歴
    shared_histories: Arc<SharedHistories>,

    /// SearchWorker（長期保持して再利用）
    /// 履歴統計を含み、usinewgameでクリア、goでは保持
    worker: Option<Box<SearchWorker>>,

    /// 直前イテレーションのスコア
    best_previous_score: Option<Value>,
    /// 直前イテレーションの平均スコア
    best_previous_average_score: Option<Value>,
    /// 直近のイテレーション値（4要素リングバッファ）
    iter_value: [Value; 4],
    /// iter_valueの書き込み位置
    iter_idx: usize,
    /// 直前に安定したとみなした深さ
    last_best_move_depth: Depth,
    /// 直前の最善手（PV変化検出用）
    last_best_move: Move,
    /// totBestMoveChanges（世代減衰込み）
    tot_best_move_changes: f64,
    /// 直前の timeReduction次手に持ち回る）
    previous_time_reduction: f64,
    /// 直前の手数（手番反転の検出用）
    last_game_ply: Option<i32>,
    /// 次のiterationで深さを伸ばすかどうか
    increase_depth: bool,
    /// helperスレッドと共有するincrease_depthフラグ（main_manager()->increaseDepth）
    increase_depth_shared: Arc<AtomicBool>,
    /// 深さを伸ばせなかった回数（aspiration時の調整に使用）
    search_again_counter: i32,

    /// 引き分けまでの最大手数（エンジンオプション）
    max_moves_to_draw: i32,
    /// USI オプション `DrawValueBlack`
    draw_value_black: i32,
    /// USI オプション `DrawValueWhite`
    draw_value_white: i32,
    /// SPSA向け探索係数
    search_tune_params: SearchTuneParams,
    /// 入玉宣言勝ちルール
    entering_king_rule: EnteringKingRule,
    /// `NumaPolicy=auto` で有効なときだけ持つ状態。`none` や無効のときは `None` のまま。
    #[cfg(target_os = "linux")]
    numa: Option<NumaState>,
    /// `SharedContinuationHistory` が有効なときだけ持つ状態。
    #[cfg(target_os = "linux")]
    continuation_sharing: Option<ContinuationSharing>,
    /// `go` の中で起きた NUMA の失敗の理由。次の `prepare_numa_networks` で返す。
    #[cfg(target_os = "linux")]
    numa_report: Option<String>,
    /// 公開直前の PV を差し替える列。公開経路の検証が働いていることを確かめる。
    #[cfg(test)]
    corrupt_public_pv: Option<Vec<Move>>,
    /// 探索中の局面の書き出し。`go` の間だけ main worker に預ける。
    #[cfg(feature = "search-tree-sample")]
    tree_sampler: Option<Box<super::tree_sample::TreeSampler>>,
}

/// `NumaPolicy=auto` で有効なときの topology・割り当て・写し。
#[cfg(target_os = "linux")]
struct NumaState {
    topology: NumaTopology,
    plan: Arc<NumaPlan>,
    replicas: Option<NumaReplicas>,
}

/// 継続履歴を同じ L3 のスレッドで共有するときの、L3 の組・割り当て・組ごとの表。
#[cfg(target_os = "linux")]
struct ContinuationSharing {
    l3: NumaTopology,
    /// 1 スレッドでは共有する相手がいないので `None`。
    plan: Option<Arc<NumaPlan>>,
    tables: Vec<Option<Arc<ContinuationHistories>>>,
}

#[cfg(target_os = "linux")]
impl ContinuationSharing {
    fn tables_for(&self, thread_id: usize) -> Option<&Arc<ContinuationHistories>> {
        let plan = self.plan.as_ref()?;
        self.tables[plan.node_of_thread(thread_id)].as_ref()
    }

    /// 全ての組の表を埋める。探索中のスレッドが無いときに呼ぶ。
    fn fill(&self, init_val: i16) {
        for table in self.tables.iter().flatten().flat_map(|tables| tables.iter().flatten()) {
            table.fill_shared(init_val);
        }
    }

    fn describe(&self) -> String {
        match &self.plan {
            Some(plan) => {
                let threads: Vec<String> =
                    plan.threads_per_node().iter().map(usize::to_string).collect();
                format!("SharedContinuationHistory: threads per L3 {}", threads.join("+"))
            }
            None => "SharedContinuationHistory: no effect with 1 thread".to_string(),
        }
    }
}

/// best_move_changes を集約する（並列探索対応のためのヘルパー）
///
/// - `changes`: 各スレッドのbest_move_changes
/// - 戻り値: (合計, スレッド数)。スレッド数0の場合は(0.0, 1)を返しゼロ除算を避ける。
#[cfg(any(test, not(target_arch = "wasm32"), feature = "wasm-threads"))]
fn aggregate_best_move_changes(changes: &[f64]) -> (f64, usize) {
    if changes.is_empty() {
        return (0.0, 1);
    }
    let sum: f64 = changes.iter().copied().sum();
    (sum, changes.len())
}

// SearchProgress is only used in native multi-threaded builds.
// Wasm Rayon model doesn't use SearchProgress (passes None to search_helper).
#[cfg(not(target_arch = "wasm32"))]
/// SearchProgress はヘルパースレッドの進捗を追跡する。
/// False Sharing を防ぐため、各フィールドを別々のキャッシュラインに配置する。
#[repr(C, align(64))]
pub(crate) struct SearchProgress {
    nodes: AtomicU64,
    _pad1: [u8; 56], // 64バイト境界までパディング
    best_move_changes: super::progress::BestMoveChanges,
    _pad2: [u8; 48], // 64バイト境界までパディング
}

#[cfg(not(target_arch = "wasm32"))]
impl SearchProgress {
    pub(crate) fn new() -> Self {
        Self {
            nodes: AtomicU64::new(0),
            _pad1: [0; 56],
            best_move_changes: super::progress::BestMoveChanges::new(),
            _pad2: [0; 48],
        }
    }

    pub(crate) fn reset(&self) {
        self.nodes.store(0, Ordering::Relaxed);
        self.best_move_changes.reset();
    }

    pub(crate) fn update(&self, nodes: u64, best_move_changes: f64) {
        self.nodes.store(nodes, Ordering::Relaxed);
        self.best_move_changes.publish(best_move_changes);
    }

    pub(crate) fn nodes(&self) -> u64 {
        self.nodes.load(Ordering::Relaxed)
    }

    pub(crate) fn best_move_changes(&self) -> f64 {
        self.best_move_changes.cumulative()
    }

    pub(crate) fn take_best_move_changes(&self) -> f64 {
        self.best_move_changes.take_delta()
    }
}

struct ThreadSummary {
    id: usize,
    score: Value,
    bound: Bound,
    completed_depth: Depth,
    best_move: Move,
    pv_len: usize,
}

impl ThreadSummary {
    fn from_worker(id: usize, worker: &SearchWorker) -> Option<Self> {
        worker.state.root_moves.get(0).map(|rm| {
            let best_move = rm.pv.first().copied().unwrap_or_else(|| rm.mv());
            Self {
                id,
                score: rm.score,
                bound: rm.score_bound(),
                completed_depth: worker.state.completed_depth,
                best_move,
                pv_len: rm.pv.len(),
            }
        })
    }
}

#[inline]
fn thread_voting_value(summary: &ThreadSummary, min_score: Value) -> i64 {
    (summary.score.raw() - min_score.raw() + 14) as i64 * summary.completed_depth as i64
}

#[inline]
fn is_proven_loss(score: Value) -> bool {
    score != Value::new(-Value::INFINITE.raw()) && score.is_loss()
}

fn select_best_summary_index(summaries: &[ThreadSummary]) -> usize {
    if summaries.is_empty() {
        return 0;
    }

    let min_score =
        summaries.iter().map(|s| s.score).min_by_key(|s| s.raw()).unwrap_or(Value::ZERO);

    let mut votes = HashMap::with_capacity(2 * summaries.len());
    for summary in summaries {
        *votes.entry(summary.best_move).or_insert(0i64) += thread_voting_value(summary, min_score);
    }

    let mut best_idx = 0usize;
    for (idx, summary) in summaries.iter().enumerate() {
        let best = &summaries[best_idx];
        let best_vote = *votes.get(&best.best_move).unwrap_or(&0);
        let new_vote = *votes.get(&summary.best_move).unwrap_or(&0);

        // 中断した反復の bound 付きの詰み評価は証明済みとして扱わない。
        let best_exact = best.bound == Bound::Exact;
        let new_exact = summary.bound == Bound::Exact;
        let best_in_proven_win = best_exact && best.score.is_win();
        let new_in_proven_win = new_exact && summary.score.is_win();
        let best_in_proven_loss = best_exact && is_proven_loss(best.score);
        let new_in_proven_loss = new_exact && is_proven_loss(summary.score);

        let better_voting_value = thread_voting_value(summary, min_score)
            * (summary.pv_len > 2) as i64
            > thread_voting_value(best, min_score) * (best.pv_len > 2) as i64;

        if best_in_proven_win {
            if new_in_proven_win && summary.score > best.score {
                best_idx = idx;
            }
        } else if best_in_proven_loss {
            if new_in_proven_loss && summary.score < best.score {
                best_idx = idx;
            }
        } else if new_in_proven_win
            || new_in_proven_loss
            || (!summary.score.is_loss()
                && (new_vote > best_vote || (new_vote == best_vote && better_voting_value)))
        {
            best_idx = idx;
        }
    }

    // main threadと異なる手をhelper 1本だけが強く主張している場合は、
    // outlierに引っ張られて不自然な手を返しやすいためmainを優先する。
    if best_idx != 0 {
        let main = &summaries[0];
        let selected = &summaries[best_idx];
        let selected_proven_mate = selected.bound == Bound::Exact && selected.score.is_mate_score();
        if selected.best_move != main.best_move && !selected_proven_mate {
            let support_count =
                summaries.iter().filter(|s| s.best_move == selected.best_move).count();
            if support_count < 2 {
                return 0;
            }
        }
    }

    best_idx
}

#[inline]
fn best_thread_debug_enabled() -> bool {
    std::env::var("RSHOGI_DEBUG_BEST_THREAD")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "on" | "ON"))
        .unwrap_or(false)
}

#[inline]
fn helper_search_disabled() -> bool {
    std::env::var("RSHOGI_DISABLE_HELPER_SEARCH")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "on" | "ON"))
        .unwrap_or(false)
}

fn emit_best_thread_debug(
    summaries: &[ThreadSummary],
    votes: &HashMap<Move, i64>,
    selected_id: usize,
    applied: bool,
) {
    println!(
        "info string [best_thread] applied={} selected_id={} threads={}",
        applied,
        selected_id,
        summaries.len()
    );

    for summary in summaries {
        let vote = votes.get(&summary.best_move).copied().unwrap_or(0);
        println!(
            "info string [best_thread] id={} depth={} score={} move={} pv_len={} vote={}",
            summary.id,
            summary.completed_depth,
            summary.score.raw(),
            summary.best_move.to_usi(),
            summary.pv_len,
            vote
        );
    }
}

fn collect_thread_summaries(
    main_worker: &SearchWorker,
    thread_pool: &ThreadPool,
    #[cfg(not(target_arch = "wasm32"))] active_helpers: usize,
) -> Vec<ThreadSummary> {
    let mut summaries = Vec::new();
    if let Some(summary) = ThreadSummary::from_worker(0, main_worker) {
        summaries.push(summary);
    }

    // Native: Use helper_threads() to access Thread objects directly
    #[cfg(not(target_arch = "wasm32"))]
    for thread in thread_pool.helper_threads().iter().take(active_helpers) {
        if let Some(summary) = thread.with_worker(|worker: &mut SearchWorker| {
            ThreadSummary::from_worker(thread.id(), worker)
        }) {
            summaries.push(summary);
        }
    }

    // Wasm with wasm-threads: Use helper_results() to get collected results
    #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
    for result in thread_pool.helper_results() {
        summaries.push(ThreadSummary {
            id: result.thread_id,
            score: result.best_score,
            bound: result.best_bound,
            completed_depth: result.completed_depth,
            best_move: result.best_move,
            // Wasm helper結果にはPV長がないため、切り詰め判定を不利にしない値を与える。
            pv_len: 3,
        });
    }

    // Wasm without wasm-threads: No helper threads, suppress unused warning
    #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
    let _ = thread_pool;

    summaries
}

fn should_use_best_thread_selection(limits: &LimitsType, skill_enabled: bool) -> bool {
    // - MultiPV=1
    // - go depth では使わない
    // - Skill有効時は使わない
    limits.multi_pv == 1 && limits.depth == 0 && !skill_enabled
}

fn get_best_thread_id(
    main_worker: &SearchWorker,
    thread_pool: &ThreadPool,
    use_best_thread: bool,
    debug: bool,
    #[cfg(not(target_arch = "wasm32"))] active_helpers: usize,
) -> usize {
    let summaries = collect_thread_summaries(
        main_worker,
        thread_pool,
        #[cfg(not(target_arch = "wasm32"))]
        active_helpers,
    );
    if summaries.is_empty() {
        return 0;
    }

    let min_score =
        summaries.iter().map(|s| s.score).min_by_key(|s| s.raw()).unwrap_or(Value::ZERO);
    let mut votes = HashMap::with_capacity(2 * summaries.len());
    for summary in &summaries {
        *votes.entry(summary.best_move).or_insert(0i64) += thread_voting_value(summary, min_score);
    }

    let candidate_idx = select_best_summary_index(&summaries);
    let candidate_id = summaries[candidate_idx].id;
    let selected_id = if use_best_thread { candidate_id } else { 0 };

    if debug {
        emit_best_thread_debug(&summaries, &votes, selected_id, use_best_thread);
    }

    selected_id
}

struct BestThreadResult {
    best_move: Move,
    score: Value,
    bound: Bound,
    completed_depth: Depth,
    sel_depth: i32,
    nodes: u64,
    best_previous_score: Option<Value>,
    best_previous_average_score: Option<Value>,
    pv: Vec<Move>,
}

fn collect_best_thread_result(
    worker: &SearchWorker,
    pos: &Position,
    limits: &LimitsType,
    skill_enabled: bool,
    skill: &mut Skill,
) -> BestThreadResult {
    let completed_depth = worker.state.completed_depth;
    let nodes = worker.state.nodes;
    let best_previous_score = worker.state.root_moves.get(0).map(|rm| rm.score);
    let best_previous_average_score = worker.state.root_moves.get(0).map(|rm| {
        if rm.average_score.raw() == -Value::INFINITE.raw() {
            rm.score
        } else {
            rm.average_score
        }
    });

    if worker.state.root_moves.is_empty() {
        return BestThreadResult {
            best_move: Move::NONE,
            // searchmoves による候補ゼロは、実際の合法手ゼロと区別する。
            score: if super::RootMoves::from_legal_moves(pos, &[]).is_empty() {
                Value::mated_in(0)
            } else {
                Value::ZERO
            },
            bound: Bound::Exact,
            completed_depth,
            sel_depth: worker.state.sel_depth,
            nodes,
            best_previous_score,
            best_previous_average_score,
            pv: Vec::new(),
        };
    }

    let mut effective_multi_pv = limits.multi_pv;
    if skill_enabled {
        effective_multi_pv = effective_multi_pv.max(4);
    }
    effective_multi_pv = effective_multi_pv.min(worker.state.root_moves.len());

    let mut best_move = worker.state.best_move;
    if skill_enabled && effective_multi_pv > 0 {
        let mut rng = rand::rng();
        let best = skill.pick_best(&worker.state.root_moves, effective_multi_pv, &mut rng);
        if best != Move::NONE {
            best_move = best;
        }
    }

    let best_rm = worker.state.root_moves.iter().find(|rm| rm.mv() == best_move);

    let score = best_rm
        .map(|rm| rm.score)
        .unwrap_or(worker.state.root_moves.get(0).map(|rm| rm.score).unwrap_or(Value::ZERO));

    let bound = best_rm.map_or(Bound::Exact, |rm| rm.score_bound());
    let sel_depth = best_rm.map(|rm| rm.sel_depth).unwrap_or(worker.state.sel_depth);
    let pv = best_rm.map(|rm| rm.pv.clone()).unwrap_or_default();

    BestThreadResult {
        best_move,
        score,
        bound,
        completed_depth,
        sel_depth,
        nodes,
        best_previous_score,
        best_previous_average_score,
        pv,
    }
}

impl Search {
    /// 時間計測用のメトリクスを準備（対局/Go開始時）
    fn prepare_time_metrics(&mut self, ply: i32) {
        // 手番が変わっている場合はスコア符号を反転
        if let Some(last_ply) = self.last_game_ply
            && (last_ply - ply).abs() & 1 == 1
        {
            if let Some(prev_score) = self.best_previous_score
                && prev_score != Value::INFINITE
            {
                self.best_previous_score = Some(Value::new(-prev_score.raw()));
            }
            if let Some(prev_avg) = self.best_previous_average_score
                && prev_avg != Value::INFINITE
            {
                self.best_previous_average_score = Some(Value::new(-prev_avg.raw()));
            }
        }

        // best_previous_score が番兵(INFINITE)のときは 0 初期化
        if self.best_previous_score == Some(Value::INFINITE) {
            self.iter_value = [Value::ZERO; 4];
        } else {
            let seed = self.best_previous_score.unwrap_or(Value::ZERO);
            self.iter_value = [seed; 4];
        }
        self.iter_idx = 0;
        self.last_best_move_depth = 0;
        self.last_best_move = Move::NONE;
        self.tot_best_move_changes = 0.0;
        self.last_game_ply = Some(ply);
        self.increase_depth = true;
        self.increase_depth_shared.store(true, Ordering::Relaxed);
        self.search_again_counter = 0;
    }

    /// このSearchが共有するTTの書込診断。探索前後の差分で全workerを集計する。
    #[cfg(feature = "tt-write-stats")]
    pub fn tt_write_stats(&self) -> crate::tt::TTWriteStats {
        self.tt.write_stats()
    }

    /// 通常ページの EvalHash を持つ新しいSearchを作成
    ///
    /// # Arguments
    /// * `tt_size_mb` - 置換表のサイズ（MB）
    pub fn new(tt_size_mb: usize) -> Self {
        Self::new_with_eval_hash(tt_size_mb, DEFAULT_EVAL_HASH_SIZE_MB)
    }

    /// 新しいSearchを作成し、通常ページの EvalHash サイズも同時に指定する。
    ///
    /// # Arguments
    /// * `tt_size_mb` - 置換表のサイズ（MB）
    /// * `eval_hash_size_mb` - EvalHash のサイズ（MB）
    pub fn new_with_eval_hash(tt_size_mb: usize, eval_hash_size_mb: usize) -> Self {
        Self::new_with_eval_hash_large_pages(tt_size_mb, eval_hash_size_mb, false)
    }

    /// EvalHash のサイズと Large Pages の使用設定を指定して作成する。
    pub fn new_with_eval_hash_large_pages(
        tt_size_mb: usize,
        eval_hash_size_mb: usize,
        large_pages: bool,
    ) -> Self {
        let tt = Arc::new(TranspositionTable::new(tt_size_mb));
        let eval_hash = Arc::new(EvalHash::new_with_large_pages(eval_hash_size_mb, large_pages));
        let stop = Arc::new(AtomicBool::new(false));
        let ponderhit_flag = Arc::new(AtomicBool::new(false));
        let increase_depth_shared = Arc::new(AtomicBool::new(true));
        let max_moves_to_draw = DEFAULT_MAX_MOVES_TO_DRAW;
        let search_tune_params = SearchTuneParams::default();
        let shared_histories = Arc::new(SharedHistories::new(1));
        let thread_pool = ThreadPool::new(
            1,
            Arc::clone(&tt),
            Arc::clone(&eval_hash),
            Arc::clone(&shared_histories),
            Arc::clone(&stop),
            Arc::clone(&ponderhit_flag),
            Arc::clone(&increase_depth_shared),
            max_moves_to_draw,
            search_tune_params,
        );

        Self {
            tt,
            eval_hash,
            tt_size_mb,
            eval_hash_size_mb,
            eval_hash_large_pages: large_pages,
            stop,
            ponderhit_flag,
            start_time: None,
            time_options: super::TimeOptions::default(),
            nodes_time_remaining: [None; Color::NUM],
            skill_options: SkillOptions::default(),
            num_threads: 1,
            #[cfg(not(target_arch = "wasm32"))]
            game_mate_config: None,
            #[cfg(not(target_arch = "wasm32"))]
            game_mate: super::game_mate::GameMateSearch::default(),
            thread_pool,
            shared_histories,
            // workerは遅延初期化（最初のgoで作成）
            worker: None,
            best_previous_score: Some(Value::INFINITE),
            best_previous_average_score: Some(Value::INFINITE),
            iter_value: [Value::ZERO; 4],
            iter_idx: 0,
            last_best_move_depth: 0,
            last_best_move: Move::NONE,
            tot_best_move_changes: 0.0,
            previous_time_reduction: 0.85,
            last_game_ply: None,
            increase_depth: true,
            increase_depth_shared,
            search_again_counter: 0,
            max_moves_to_draw,
            draw_value_black: DEFAULT_DRAW_VALUE_BLACK,
            draw_value_white: DEFAULT_DRAW_VALUE_WHITE,
            search_tune_params,
            entering_king_rule: EnteringKingRule::default(),
            #[cfg(target_os = "linux")]
            numa: None,
            #[cfg(target_os = "linux")]
            continuation_sharing: None,
            #[cfg(target_os = "linux")]
            numa_report: None,
            #[cfg(test)]
            corrupt_public_pv: None,
            #[cfg(feature = "search-tree-sample")]
            tree_sampler: None,
        }
    }

    /// 置換表のサイズを変更
    pub fn resize_tt(&mut self, size_mb: usize) {
        self.tt = Arc::new(TranspositionTable::new(size_mb));
        self.tt_size_mb = size_mb;
        // workerが存在する場合、TT参照を更新
        if let Some(worker) = &mut self.worker {
            worker.tt = Arc::clone(&self.tt);
        }
        self.thread_pool.update_tt(Arc::clone(&self.tt));
    }

    /// 置換表をクリア
    ///
    /// 作り直さずに、Threads と同じ数のスレッドで並列にゼロへ戻す。
    /// 作り直すと表の大きさに比例した時間がかかり、usinewgame の直後の go の持ち時間を食う。
    pub fn clear_tt(&mut self) {
        self.thread_pool.wait_for_search_finished();
        self.tt.clear_in_place(self.num_threads);
    }

    /// TTの明示的Large Pages確保に成功したかを返す（Windows）。
    pub fn tt_uses_large_pages(&self) -> bool {
        self.tt.uses_large_pages()
    }

    /// TTのhuge-page hint要求が成功したかを返す（Linux/Android）。
    /// 実backingの確認ではない。
    pub fn tt_huge_page_hint_requested(&self) -> bool {
        self.tt.huge_page_hint_requested()
    }

    /// Windows の明示的な Large Pages 確保から通常ページへ切り替えた理由を返す。
    pub fn tt_large_page_fallback_reason(&self) -> Option<&'static str> {
        self.tt.large_page_fallback_reason()
    }

    /// EvalHashのサイズを変更
    ///
    /// # 注意
    /// このメソッドは**探索停止中にのみ**呼び出すこと。
    /// `&mut self` を取るため、探索中（`go` 実行中）には呼び出せない。
    /// USIプロトコルでは `setoption` は探索中に送られないため、
    /// 通常の使用では問題ない。
    pub fn resize_eval_hash(&mut self, size_mb: usize) {
        // 全 worker の参照を空の表へ差し替え、新しい領域の確保前に旧表を手放す。
        // 呼び出し側が eval_hash() の Arc を保持している場合、その参照の寿命までは残る。
        self.replace_eval_hash(Arc::new(EvalHash::new(0)));
        self.replace_eval_hash(Arc::new(EvalHash::new_with_large_pages(
            size_mb,
            self.eval_hash_large_pages,
        )));
        self.eval_hash_size_mb = size_mb;
    }

    fn replace_eval_hash(&mut self, eval_hash: Arc<EvalHash>) {
        self.eval_hash = eval_hash;
        // workerが存在する場合、EvalHash参照を更新
        if let Some(worker) = &mut self.worker {
            worker.eval_hash = Arc::clone(&self.eval_hash);
        }
        self.thread_pool.update_eval_hash(Arc::clone(&self.eval_hash));
    }

    /// Large Pages の使用設定を変更し、現在のサイズで EvalHash を再確保する。
    pub fn set_eval_hash_large_pages(&mut self, large_pages: bool) {
        if self.eval_hash_large_pages != large_pages {
            self.eval_hash_large_pages = large_pages;
            self.resize_eval_hash(self.eval_hash_size_mb);
        }
    }

    /// EvalHash を in-place でクリアする（worker と共有する Arc をそのまま使う）
    pub fn clear_eval_hash(&self) {
        self.eval_hash.clear();
    }

    /// EvalHashへの参照を取得
    pub fn eval_hash(&self) -> Arc<EvalHash> {
        Arc::clone(&self.eval_hash)
    }

    /// EvalHashの現在サイズ（MB）を返す。
    pub fn eval_hash_size_mb(&self) -> usize {
        self.eval_hash_size_mb
    }

    /// 新しい対局の前に、置換表と EvalHash 以外の探索状態を初期化する（usinewgame 時に呼ぶ）。
    ///
    /// 全 worker の履歴（`SearchWorker::clear`）、共有履歴、前の対局から持ち越す時間配分と
    /// 手番反転検出の状態を戻す。
    /// 置換表と EvalHash は `clear_tt` / `clear_eval_hash` で別に消す。
    pub fn clear_for_new_game(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.clear();
        }
        self.thread_pool.clear_histories();
        self.thread_pool.wait_for_search_finished();
        // 最初の go までは共有表が設定値で初期化済みで、探索による更新もない。
        if self.worker.is_some() {
            self.shared_histories.clear(self.search_tune_params.pawn_history_init as i16);
            self.clear_shared_continuation();
        }
        self.best_previous_score = Some(Value::INFINITE);
        self.best_previous_average_score = Some(Value::INFINITE);
        self.iter_value = [Value::ZERO; 4];
        self.iter_idx = 0;
        self.last_best_move_depth = 0;
        self.last_best_move = Move::NONE;
        self.tot_best_move_changes = 0.0;
        self.previous_time_reduction = 0.85;
        self.last_game_ply = None;
        self.increase_depth = true;
        self.increase_depth_shared.store(true, Ordering::Relaxed);
        self.search_again_counter = 0;
        self.nodes_time_remaining = [None; Color::NUM];
    }

    /// 次の `go` を、同じ設定で新しく作った `Search` と同じ探索にする。
    ///
    /// 互いに独立な局面を順に探索し、どの局面をどの `Search` が受け持っても結果を変えない用途向け。
    /// 置換表は呼び出しスレッドだけで消す（[`TranspositionTable::clear_on_current_thread`]）。
    /// EvalHash は局面の静的評価だけを 64 bit key 全体の照合で返すため探索結果を変えず、消さない。
    pub fn reset_to_fresh_state(&mut self) {
        self.tt.clear_on_current_thread();
        self.clear_for_new_game();
        // helper を使った go は終了時に stop を立てたまま戻る。
        self.reset_flags();
    }

    /// 停止フラグを取得（探索スレッドに渡す用）
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// ponderhitフラグを取得（探索スレッドへの通知に使用）
    #[deprecated(note = "use ponderhit_handle()")]
    pub fn ponderhit_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ponderhit_flag)
    }

    /// Ponderhit を外部スレッドから signal するための handle を取得する。
    ///
    /// 返り値の handle は `Clone` 可能で、探索 thread とは独立に保持できる。
    /// 同一 `Search` から複数回取得した handle はすべて同じ ponderhit flag を共有する。
    pub fn ponderhit_handle(&self) -> PonderhitHandle {
        PonderhitHandle {
            flag: Arc::clone(&self.ponderhit_flag),
        }
    }

    /// 探索を停止
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub(crate) fn analysis_worker_depths(&self) -> Vec<Depth> {
        let mut depths =
            vec![self.worker.as_ref().map_or(0, |worker| worker.state.completed_depth)];
        depths.extend(self.thread_pool.completed_depths());
        depths
    }

    pub(crate) fn stop_and_wait(&self) {
        self.stop();
        self.thread_pool.wait_for_search_finished();
    }

    /// stop/ponderhitフラグをリセット（go() 呼び出し前にUSI層から呼ぶ）
    ///
    /// go() 内部ではなくスレッド生成前に呼ぶことで、USI層で既にセットされた
    /// フラグが競合で失われるのを防ぐ。
    pub fn reset_flags(&self) {
        self.stop.store(false, Ordering::SeqCst);
        self.ponderhit_flag.store(false, Ordering::SeqCst);
    }

    /// 時間オプションを設定（USI setoptionから呼び出す想定）
    pub fn set_time_options(&mut self, opts: super::TimeOptions) {
        if opts.nodes_per_ms != self.time_options.nodes_per_ms {
            self.nodes_time_remaining = [None; Color::NUM];
        }
        self.time_options = opts;
    }

    /// 局面数で数える時計で、手番側の残り時間を自前の残りに置き換える。
    ///
    /// 持ち時間で指す `go` (ponder を除く) のときだけ手番を返し、探索後に `charge_nodes_time` で使った局面数を引く。
    /// GUI の残り時間は壁時計で減るので、対局の最初の `go` の値だけを使う。
    fn apply_nodes_time(&mut self, limits: &mut LimitsType, us: Color) -> Option<Color> {
        let npms = self.time_options.nodes_per_ms;
        if npms == 0
            || !limits.use_time_management()
            || limits.rtime > 0
            || limits.ponder
            || (limits.time_left(us) <= 0
                && limits.increment(us) <= 0
                && limits.byoyomi_time(us) <= 0)
        {
            return None;
        }
        let remaining = *self.nodes_time_remaining[us.index()]
            .get_or_insert_with(|| ms_to_nodes(limits.time_left(us), npms));
        limits.time[us.index()] = TimePoint::try_from(remaining / npms).unwrap_or(TimePoint::MAX);
        Some(us)
    }

    /// 局面数で数える時計の残りから、探索で使った局面数を引いて加算時間を足す。
    ///
    /// 秒読みでは秒読みを超えた分だけを持ち時間から引く。
    fn charge_nodes_time(&mut self, limits: &LimitsType, us: Color, used_nodes: u64) {
        let npms = self.time_options.nodes_per_ms;
        let inc = ms_to_nodes(limits.increment(us), npms);
        let byoyomi = ms_to_nodes(limits.byoyomi_time(us), npms);
        let slot = &mut self.nodes_time_remaining[us.index()];
        let remaining = slot.unwrap_or(0);
        *slot = Some(if byoyomi > 0 {
            remaining.saturating_sub(used_nodes.saturating_sub(byoyomi)).saturating_add(inc)
        } else {
            remaining.saturating_add(inc).saturating_sub(used_nodes)
        });
    }

    /// 局面数で数える時計の手番側の残り（局面数）。対局の最初の go の前は `None`。
    #[cfg(test)]
    pub(crate) fn nodes_time_remaining(&self, side: Color) -> Option<u64> {
        self.nodes_time_remaining[side.index()]
    }

    /// 時間オプションを取得
    pub fn time_options(&self) -> super::TimeOptions {
        self.time_options
    }

    /// Skillオプションを設定（USI setoptionから呼び出す想定）
    pub fn set_skill_options(&mut self, opts: SkillOptions) {
        self.skill_options = opts;
    }

    /// Skillオプションを取得
    pub fn skill_options(&self) -> SkillOptions {
        self.skill_options
    }

    /// 引き分けまでの最大手数を設定
    pub fn set_max_moves_to_draw(&mut self, v: i32) {
        self.max_moves_to_draw = if v > 0 { v } else { DEFAULT_MAX_MOVES_TO_DRAW };
    }

    /// 引き分けまでの最大手数を取得
    pub fn max_moves_to_draw(&self) -> i32 {
        self.max_moves_to_draw
    }

    /// USI オプション `DrawValueBlack` を設定する。
    ///
    /// 有効範囲は `[-30000, 30000]`。
    pub fn set_draw_value_black(&mut self, v: i32) {
        self.draw_value_black = v.clamp(-30000, 30000);
        if let Some(worker) = &mut self.worker {
            worker.draw_value_black = self.draw_value_black;
        }
    }

    /// 現在の `DrawValueBlack` を取得する。
    pub fn draw_value_black(&self) -> i32 {
        self.draw_value_black
    }

    /// USI オプション `DrawValueWhite` を設定する。
    ///
    /// 有効範囲は `[-30000, 30000]`。
    pub fn set_draw_value_white(&mut self, v: i32) {
        self.draw_value_white = v.clamp(-30000, 30000);
        if let Some(worker) = &mut self.worker {
            worker.draw_value_white = self.draw_value_white;
        }
    }

    /// 現在の `DrawValueWhite` を取得する。
    pub fn draw_value_white(&self) -> i32 {
        self.draw_value_white
    }

    /// 入玉宣言勝ちルールを設定する。
    pub fn set_entering_king_rule(&mut self, rule: EnteringKingRule) {
        self.entering_king_rule = rule;
    }

    /// 現在の入玉宣言勝ちルールを取得する。
    pub fn entering_king_rule(&self) -> EnteringKingRule {
        self.entering_king_rule
    }

    /// 通常対局で詰み探索に割ける最大スレッド数。0 で無効になる。
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_game_mate_options(
        &mut self,
        threads: usize,
        hash_mb: usize,
        mode: crate::mate::dfpn::MateMode,
    ) {
        self.game_mate_config = (threads > 0).then_some(super::game_mate::Config {
            threads,
            hash_mb: hash_mb.clamp(1, 4096),
            mode,
        });
    }

    /// 通常対局の詰みワーカーを停止し、別の詰み探索を起動する前に回収する。
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_game_mate(&mut self) {
        self.game_mate.drain();
    }

    /// 探索スレッド数を設定する。スレッド数が変わると、共有履歴と各 worker の履歴を初期化する。
    pub fn set_num_threads(&mut self, num: usize) {
        // WASM builds without wasm-threads feature use single-threaded search only.
        // With wasm-threads feature, multi-threading via wasm-bindgen-rayon is supported.
        #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
        let _ = num; // シングルスレッドモードでは引数を無視
        #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
        let num = 1;
        #[cfg(not(all(target_arch = "wasm32", not(feature = "wasm-threads"))))]
        let num = num.clamp(1, 512);
        let threads_changed = num != self.num_threads;
        let rebuild_shared_histories =
            SharedHistories::scale_for(num) != self.shared_histories.scale();
        let pawn_history_init = self.search_tune_params.pawn_history_init as i16;
        if rebuild_shared_histories {
            // 表の大きさは倍率で決まるので、倍率が変わるときだけ作り直す。
            self.shared_histories =
                Arc::new(SharedHistories::new_with_pawn_history_init(num, pawn_history_init));
            if let Some(worker) = &mut self.worker {
                worker.shared_histories = Arc::clone(&self.shared_histories);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.game_mate.ensure_thread_limit(num);
        self.num_threads = num;
        #[cfg(target_os = "linux")]
        self.update_thread_plan();
        self.thread_pool.set_num_threads(
            num,
            Arc::clone(&self.tt),
            Arc::clone(&self.eval_hash),
            Arc::clone(&self.shared_histories),
            self.max_moves_to_draw,
            self.search_tune_params,
        );
        #[cfg(target_os = "linux")]
        self.attach_shared_continuation();
        if threads_changed {
            if let Some(worker) = &mut self.worker {
                worker.clear();
            }
            // Native は helper を作り直すが、Wasm は既存の worker を再利用する。
            #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
            self.thread_pool.clear_histories();
            if !rebuild_shared_histories {
                self.shared_histories.clear(pawn_history_init);
            }
        }
    }

    /// 探索スレッド数を取得
    pub fn num_threads(&self) -> usize {
        self.num_threads
    }

    /// USI オプション `NumaPolicy` を設定し、利用者に伝える 1 行 (有効にした割り当て、または
    /// `none` と同じに振る舞う理由) を返す。`none` を設定したときは `None` を返す。
    ///
    /// 有効になると helper を node ごとに固定して作り直し、重みの写しは次の
    /// [`Search::prepare_numa_networks`] か `go` で作る。
    pub fn set_numa_policy(&mut self, policy: NumaPolicy) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            let (topology, message) = match policy {
                NumaPolicy::None => (None, None),
                NumaPolicy::Auto => match super::numa::detect() {
                    super::numa::NumaDetection::MultiNode(topology) => (Some(topology), None),
                    super::numa::NumaDetection::Disabled(reason) => {
                        (None, Some(format!("NumaPolicy=auto: {reason}; behaving as none")))
                    }
                },
            };
            match topology {
                Some(topology) => self.enable_numa(topology),
                None => {
                    if self.numa.is_some() {
                        self.release_numa_networks();
                        self.numa = None;
                        self.rebuild_helpers();
                    }
                }
            }
            message.or_else(|| self.numa.as_ref().map(|numa| numa.plan.describe()))
        }
        #[cfg(not(target_os = "linux"))]
        {
            (policy == NumaPolicy::Auto)
                .then(|| "NumaPolicy=auto: supported only on Linux; behaving as none".to_string())
        }
    }

    /// USI オプション `SharedContinuationHistory` を設定し、利用者に伝える 1 行 (スレッドの
    /// 割り当て、または無効にした理由) を返す。`false` を設定したときは `None` を返す。
    ///
    /// 有効にすると、同じ L3 を使う探索スレッドが 1 つの継続履歴を読み書きする。使える CPU が
    /// 複数の L3 にまたがるときは、各スレッドを割り当てた L3 の CPU 集合に固定する。
    /// 設定が変わると helper を作り直す。
    pub fn set_shared_continuation_history(&mut self, enabled: bool) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            if enabled == self.continuation_sharing.is_some() {
                return self.continuation_sharing.as_ref().map(ContinuationSharing::describe);
            }
            if enabled {
                match super::numa::detect_l3() {
                    Ok(l3) => self.enable_shared_continuation(l3),
                    Err(reason) => {
                        return Some(format!("SharedContinuationHistory: {reason}; disabled"));
                    }
                }
            } else {
                self.continuation_sharing = None;
                self.rebuild_helpers();
            }
            self.continuation_sharing.as_ref().map(ContinuationSharing::describe)
        }
        #[cfg(not(target_os = "linux"))]
        {
            enabled
                .then(|| "SharedContinuationHistory: supported only on Linux; disabled".to_string())
        }
    }

    /// `NumaPolicy=auto` で有効なとき、ロード済みの評価関数の写しを node ごとに作り、各スレッドに
    /// 渡す。評価関数・Threads・NumaPolicy が前回から変わっていなければ何もしない。
    ///
    /// 評価関数のロード後 (isready) に呼ぶと、最初の `go` の持ち時間で写しを作らずに済む。
    /// 呼ばなくても `go` の開始時に同じ処理をする。写しを作れなかったときは NUMA を無効にして
    /// 共有の重みに戻し、その理由を返す。CPU 固定に失敗したスレッドがあればその理由も返す。
    /// 前回からの間に `go` の中で起きた失敗があれば、その理由も返す。
    pub fn prepare_numa_networks(&mut self) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            if let Some(message) = self.sync_numa_networks() {
                self.add_numa_report(message);
            } else if self.numa.is_none()
                && let Some(reason) = self.thread_pool.numa_pin_error()
            {
                self.add_numa_report(format!("{}: {reason}", self.pin_option_name()));
            }
            self.numa_report.take()
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// 探索チューニングパラメータを取得
    pub fn search_tune_params(&self) -> SearchTuneParams {
        self.search_tune_params
    }

    /// 探索チューニングパラメータを一括設定
    pub fn set_search_tune_params(&mut self, params: SearchTuneParams) {
        let previous = self.search_tune_params;
        self.search_tune_params = params;
        if let Some(worker) = &mut self.worker {
            worker.update_search_tune_params(params);
        }
        self.thread_pool.update_search_tune_params(params);
        if self.worker.is_none() {
            if previous.pawn_history_init != params.pawn_history_init {
                self.shared_histories.clear(params.pawn_history_init as i16);
            }
            if previous.continuation_history_init != params.continuation_history_init {
                self.clear_shared_continuation();
            }
            // Threads が SPSA の読み込みより先に設定されると、helper はすでに生成されている。
            if previous.main_history_init != params.main_history_init
                || previous.low_ply_history_init != params.low_ply_history_init
                || previous.capture_history_init != params.capture_history_init
                || previous.continuation_history_init != params.continuation_history_init
            {
                self.thread_pool.clear_histories();
            }
        }
    }

    /// 探索チューニング項目を1つ更新（USI option名ベース）
    pub fn set_search_tune_option(
        &mut self,
        name: &str,
        value: i32,
    ) -> Option<super::SearchTuneSetResult> {
        let mut params = self.search_tune_params;
        let result = params.set_from_usi_name(name, value)?;
        self.set_search_tune_params(params);
        Some(result)
    }

    /// `topology` に従ってスレッドを node に割り当て、helper を固定して作り直す。
    #[cfg(target_os = "linux")]
    fn enable_numa(&mut self, topology: NumaTopology) {
        if self.numa.as_ref().is_some_and(|numa| numa.topology == topology) {
            return;
        }
        self.release_numa_networks();
        let plan = Arc::new(NumaPlan::new(&topology, self.num_threads));
        self.numa = Some(NumaState {
            topology,
            plan,
            replicas: None,
        });
        self.rebuild_helpers();
    }

    /// 計画を作り直し、変わったら helper を新しい割り当てで作り直させる。
    #[cfg(target_os = "linux")]
    fn update_thread_plan(&mut self) {
        let numa_changed = self.update_numa_plan();
        let sharing_changed = self.update_continuation_sharing();
        if numa_changed || sharing_changed {
            self.thread_pool.set_numa_plan(self.pin_plan());
        }
    }

    /// node への割り当てを作り直し、変わったら古い写しを手放して `true` を返す。
    #[cfg(target_os = "linux")]
    fn update_numa_plan(&mut self) -> bool {
        let Some(numa) = &self.numa else {
            return false;
        };
        let plan = NumaPlan::new(&numa.topology, self.num_threads);
        if *numa.plan == plan {
            return false;
        }
        self.release_numa_networks();
        if let Some(numa) = &mut self.numa {
            numa.plan = Arc::new(plan);
        }
        true
    }

    #[cfg(target_os = "linux")]
    fn enable_shared_continuation(&mut self, l3: NumaTopology) {
        self.continuation_sharing = Some(ContinuationSharing {
            l3,
            plan: None,
            tables: Vec::new(),
        });
        self.rebuild_helpers();
    }

    /// L3 への割り当てを作り直し、変わったら組ごとの表も新しくして `true` を返す。
    ///
    /// 表を確保できなかったときは共有をやめ、理由を次の `prepare_numa_networks` で返す。
    #[cfg(target_os = "linux")]
    fn update_continuation_sharing(&mut self) -> bool {
        let Some(sharing) = &mut self.continuation_sharing else {
            return false;
        };
        let base = self.numa.as_ref().map(|numa| &*numa.plan);
        let plan = (self.num_threads > 1)
            .then(|| NumaPlan::split_by_l3(base, &sharing.l3, self.num_threads));
        if sharing.plan.as_deref() == plan.as_ref() {
            return false;
        }
        let init_val = self.search_tune_params.continuation_history_init as i16;
        let tables = plan.as_ref().map_or_else(
            || Ok(Vec::new()),
            |plan| super::numa::build_continuation_histories(plan, init_val),
        );
        match tables {
            Ok(tables) => {
                sharing.plan = plan.map(Arc::new);
                sharing.tables = tables;
            }
            Err(reason) => {
                self.continuation_sharing = None;
                self.add_numa_report(format!("SharedContinuationHistory: {reason}; disabled"));
            }
        }
        true
    }

    /// 各スレッドの継続履歴を、属する組の表に差し替える。
    ///
    /// 共有をやめたときの main worker には何もしない。ほかの参照は helper と一緒に消えているので、
    /// 残った表がそのまま main 専用になる。
    #[cfg(target_os = "linux")]
    fn attach_shared_continuation(&mut self) {
        let Some(sharing) = &self.continuation_sharing else {
            return;
        };
        if let Some(worker) = &mut self.worker
            && let Some(tables) = sharing.tables_for(0)
        {
            worker.set_continuation_histories(tables);
        }
        self.thread_pool.set_continuation_histories(|id| sharing.tables_for(id));
    }

    fn clear_shared_continuation(&self) {
        #[cfg(target_os = "linux")]
        if let Some(sharing) = &self.continuation_sharing {
            sharing.fill(self.search_tune_params.continuation_history_init as i16);
        }
    }

    /// 各スレッドの固定先。L3 の組は node より細かいので、組が 2 つ以上あればそちらを使う。
    #[cfg(target_os = "linux")]
    fn pin_plan(&self) -> Option<Arc<NumaPlan>> {
        self.l3_pin_plan()
            .or_else(|| self.numa.as_ref().map(|numa| Arc::clone(&numa.plan)))
    }

    #[cfg(target_os = "linux")]
    fn l3_pin_plan(&self) -> Option<Arc<NumaPlan>> {
        let plan = self.continuation_sharing.as_ref()?.plan.as_ref()?;
        (plan.node_count() > 1).then(|| Arc::clone(plan))
    }

    /// 固定の失敗を伝えるときに付ける、固定の原因になったオプションの名前。
    #[cfg(target_os = "linux")]
    fn pin_option_name(&self) -> &'static str {
        if self.numa.is_some() {
            "NumaPolicy=auto"
        } else {
            "SharedContinuationHistory"
        }
    }

    /// 全スレッドから写しを外し、写しの組を捨てる。
    #[cfg(target_os = "linux")]
    fn release_numa_networks(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.set_numa_network(None);
        }
        self.thread_pool.set_numa_networks(|_| None);
        if let Some(numa) = &mut self.numa {
            numa.replicas = None;
        }
    }

    #[cfg(target_os = "linux")]
    fn sync_numa_networks(&mut self) -> Option<String> {
        let numa = self.numa.as_ref()?;
        let plan = Arc::clone(&numa.plan);
        let global = crate::nnue::get_network();
        let fresh = match (&numa.replicas, &global) {
            (Some(replicas), Some(global)) => {
                Arc::ptr_eq(&replicas.source, global) && Arc::ptr_eq(&replicas.plan, &plan)
            }
            (None, None) => true,
            _ => false,
        };
        if !fresh {
            self.release_numa_networks();
            if let Some(global) = global {
                match NumaReplicas::build(plan, global) {
                    Ok(replicas) => {
                        if let Some(numa) = &mut self.numa {
                            numa.replicas = Some(replicas);
                        }
                    }
                    Err(reason) => {
                        self.fall_back_to_shared_network();
                        return Some(format!(
                            "NumaPolicy=auto: cannot build per-node networks ({reason}); \
                             behaving as none"
                        ));
                    }
                }
            }
        }
        let replicas = self.numa.as_ref().and_then(|numa| numa.replicas.as_ref());
        if let Some(worker) = &mut self.worker {
            worker.set_numa_network(replicas.and_then(|r| r.for_thread(0)));
        }
        self.thread_pool.set_numa_networks(|id| replicas.and_then(|r| r.for_thread(id)));
        self.thread_pool
            .numa_pin_error()
            .map(|reason| format!("NumaPolicy=auto: {reason}"))
    }

    /// 次の `prepare_numa_networks` で返す理由に `message` を足す。
    #[cfg(target_os = "linux")]
    // 固定の失敗は helper が覚えたままで go のたびに同じ理由が返るので、同じ文は重ねない。
    fn add_numa_report(&mut self, message: String) {
        self.numa_report = Some(match self.numa_report.take() {
            Some(earlier) if earlier.split("; ").any(|m| m == message) => earlier,
            Some(earlier) => format!("{earlier}; {message}"),
            None => message,
        });
    }

    /// 写しを作れなかったときに NUMA をやめ、共有の重みで探索を続けられる状態に戻す。
    ///
    /// `go` の中からも呼ばれ、そこで helper を作り直すと探索の直前に履歴を失うので、作り直さずに
    /// 各 helper をプロセスが使える CPU 全体へ固定し直す。
    #[cfg(target_os = "linux")]
    fn fall_back_to_shared_network(&mut self) {
        self.release_numa_networks();
        if let Some(numa) = self.numa.take()
            && self.l3_pin_plan().is_none()
        {
            self.thread_pool.release_numa_plan(numa.topology.allowed());
        }
    }

    /// helper を今の割り当てで作り直す。
    #[cfg(target_os = "linux")]
    fn rebuild_helpers(&mut self) {
        self.update_continuation_sharing();
        self.thread_pool.set_numa_plan(self.pin_plan());
        self.thread_pool.set_num_threads(
            self.num_threads,
            Arc::clone(&self.tt),
            Arc::clone(&self.eval_hash),
            Arc::clone(&self.shared_histories),
            self.max_moves_to_draw,
            self.search_tune_params,
        );
        self.attach_shared_continuation();
    }

    /// 探索を実行
    ///
    /// # Arguments
    /// * `pos` - 探索対象の局面
    /// * `limits` - 探索制限
    /// * `on_info` - 探索情報のコールバック（Optional）
    ///
    /// # Returns
    /// 探索結果
    pub fn go<F>(
        &mut self,
        pos: &mut Position,
        limits: LimitsType,
        on_info: Option<F>,
    ) -> SearchResult
    where
        F: FnMut(&SearchInfo),
    {
        #[cfg(feature = "search-updates")]
        let result = self.go_impl(pos, limits, on_info, None);
        #[cfg(not(feature = "search-updates"))]
        let result = self.go_impl(pos, limits, on_info);
        result
    }

    /// 探索を実行し、長い探索の途中経過も `on_update` へ渡す（`search-updates` feature）。
    ///
    /// `on_info` は [`Search::go`] と同じく深さを 1 段読み終えるたびに呼ばれる。`on_update` には
    /// メインスレッドの局面数が `options.min_nodes` を超えてから、段の途中の
    /// [`SearchUpdate`] が届く。どちらも探索を呼んだスレッドから呼ばれる。
    /// [`SearchUpdate::PvLine`] の読み筋は `on_info` と同じく合法な接頭列に切り詰めてある。
    ///
    /// `on_update` には `Send` を求める（探索の状態を別スレッドへ渡せるようにするため）。呼ばれるのは
    /// `go_with_updates` を呼んだスレッドだけなので、`Send` でない値（wasm の JS 関数など）は
    /// そのスレッドの thread-local に置き、値を取り込まないクロージャーから呼べばよい。
    #[cfg(feature = "search-updates")]
    pub fn go_with_updates<F, U>(
        &mut self,
        pos: &mut Position,
        limits: LimitsType,
        on_info: Option<F>,
        options: super::SearchUpdateOptions,
        on_update: U,
    ) -> SearchResult
    where
        F: FnMut(&SearchInfo),
        U: FnMut(&super::SearchUpdate<'_>) + Send + 'static,
    {
        let sink = self.update_sink(pos, options, on_update);
        self.go_impl(pos, limits, on_info, Some(sink))
    }

    /// `root` から探索するときの通知先を作る。`PvLine` の読み筋は合法な接頭列に切り詰めて渡す。
    #[cfg(feature = "search-updates")]
    pub(crate) fn update_sink<U>(
        &self,
        root: &Position,
        options: super::SearchUpdateOptions,
        mut on_update: U,
    ) -> super::updates::UpdateSink
    where
        U: FnMut(&super::SearchUpdate<'_>) + Send + 'static,
    {
        use super::SearchUpdate;
        let root_pos = root.clone();
        let rule = self.entering_king_rule;
        let callback = Box::new(move |update: &SearchUpdate<'_>| match update {
            SearchUpdate::PvLine(info) => {
                let mut public_info = (*info).clone();
                public_info.pv.truncate(legal_pv_prefix_len(&root_pos, &public_info.pv, rule));
                on_update(&SearchUpdate::PvLine(&public_info));
            }
            other => on_update(other),
        });
        super::updates::UpdateSink::new(options, callback)
    }

    #[cfg(feature = "search-updates")]
    pub(crate) fn go_with_sink<F>(
        &mut self,
        pos: &mut Position,
        limits: LimitsType,
        on_info: Option<F>,
        sink: super::updates::UpdateSink,
    ) -> SearchResult
    where
        F: FnMut(&SearchInfo),
    {
        self.go_impl(pos, limits, on_info, Some(sink))
    }

    fn go_impl<F>(
        &mut self,
        pos: &mut Position,
        mut limits: LimitsType,
        mut on_info: Option<F>,
        #[cfg(feature = "search-updates")] updates: Option<super::updates::UpdateSink>,
    ) -> SearchResult
    where
        F: FnMut(&SearchInfo),
    {
        let ply = pos.game_ply();
        #[cfg(feature = "allocation-stats")]
        let _allocation_scope =
            crate::allocation_stats::Scope::enter(crate::allocation_stats::Phase::Setup);
        if !limits.analysis.as_ref().is_some_and(|run| run.resume) {
            self.prepare_time_metrics(ply);
        }
        // 注意: stop/ponderhitフラグのリセットは go() の呼び出し元
        // (USI層の cmd_go) でスレッド生成前に行うこと。
        // ここでリセットすると、USI層で既にセットされたフラグが失われる競合が発生する。
        self.start_time = Some(Instant::now());
        // 置換表の世代を進める
        if !limits.analysis.as_ref().is_some_and(|run| run.resume) {
            self.tt.new_search();
        }
        // ヘルパースレッドの結果をクリア
        // スレッド数が1の場合でも呼び出し、前回のマルチスレッド探索の結果が残らないようにする
        self.thread_pool.clear_helper_results();

        // デバッグ用の helper 有効化制御
        // go depth を含め helper を有効化する。
        // 追加の切り分けは環境変数 RSHOGI_DISABLE_HELPER_SEARCH で行う。
        let helper_search_enabled = self.num_threads > 1 && !helper_search_disabled();

        // go nodes は全スレッドの合計で打ち切る。
        // helper が無いときは自分のノード数だけで判定し、共有カウンタの atomic 操作を避ける。
        // 途中経過の局面数も補助スレッドの分を含めるため、同じ共有カウンタで集計する。
        #[cfg(feature = "search-updates")]
        let share_nodes =
            limits.nodes > 0 || updates.is_some() || self.time_options.nodes_per_ms > 0;
        #[cfg(not(feature = "search-updates"))]
        let share_nodes = limits.nodes > 0 || self.time_options.nodes_per_ms > 0;
        limits.searched_nodes =
            (share_nodes && helper_search_enabled).then(|| Arc::new(AtomicU64::new(0)));

        let nodes_time_side = self.apply_nodes_time(&mut limits, pos.side_to_move());
        limits.opening_time_scale = super::time_manager::opening_time_scale(
            ply,
            self.best_previous_score,
            &self.search_tune_params,
        );

        // 時間管理
        let mut time_manager =
            TimeManagement::new(Arc::clone(&self.stop), Arc::clone(&self.ponderhit_flag));
        time_manager.set_options(&self.time_options);
        time_manager.set_previous_time_reduction(self.previous_time_reduction);
        // ply（現在の手数）は局面から取得、max_moves_to_drawはデフォルトを使う
        time_manager.init(&limits, pos.side_to_move(), ply, self.max_moves_to_draw);
        #[cfg(feature = "search-updates")]
        time_manager.set_updates(updates);
        log::trace!(
            target: "rshogi_core::search::time",
            "event=init ply={} side={:?} remaining_ms={} increment_ms={} byoyomi_ms={} optimum_ms={} maximum_ms={} minimum_ms={} network_delay_ms={} network_delay2_ms={} slow_mover={} round_up={} ponder={} usi_ponder={} stochastic_ponder={}",
            ply, pos.side_to_move(), limits.time_left(pos.side_to_move()),
            limits.increment(pos.side_to_move()), limits.byoyomi_time(pos.side_to_move()),
            time_manager.optimum(), time_manager.maximum(), time_manager.minimum(),
            self.time_options.network_delay, self.time_options.network_delay2,
            self.time_options.slow_mover, self.time_options.round_up_to_full_second,
            limits.ponder, self.time_options.usi_ponder, self.time_options.stochastic_ponder,
        );

        // 固定先があれば main スレッド (go を呼んだスレッド) も thread 0 の node か L3 に固定し、
        // go を抜けるときに元の CPU 集合へ戻す。写しの用意は固定より前に済ませ、失敗しても
        // 共有の重みで探索を続ける。失敗の理由は次の prepare_numa_networks (isready) で返す。
        #[cfg(target_os = "linux")]
        let numa_affinity = {
            if let Some(message) = self.sync_numa_networks() {
                self.add_numa_report(message);
            }
            match self.pin_plan().map(|plan| plan.cpus_of_thread(0).to_vec()) {
                Some(cpus) => match super::numa::AffinityGuard::pin(&cpus) {
                    Ok(guard) => Some(guard),
                    Err(reason) => {
                        self.add_numa_report(format!("{}: {reason}", self.pin_option_name()));
                        None
                    }
                },
                None => None,
            }
        };

        // workerは遅延初期化、再利用する
        let tt_clone = Arc::clone(&self.tt);
        let eval_hash_clone = Arc::clone(&self.eval_hash);
        let max_moves = self.max_moves_to_draw;
        let search_tune_params = self.search_tune_params;
        let draw_value_black = self.draw_value_black;
        let draw_value_white = self.draw_value_white;
        let shared_histories = Arc::clone(&self.shared_histories);
        let worker = self.worker.get_or_insert_with(|| {
            SearchWorker::new_with_shared(
                tt_clone,
                eval_hash_clone,
                shared_histories,
                max_moves,
                0,
                search_tune_params,
            )
        });

        #[cfg(target_os = "linux")]
        if let Some(replicas) = self.numa.as_ref().and_then(|numa| numa.replicas.as_ref()) {
            worker.set_numa_network(replicas.for_thread(0));
        }
        #[cfg(target_os = "linux")]
        if let Some(tables) =
            self.continuation_sharing.as_ref().and_then(|sharing| sharing.tables_for(0))
        {
            worker.set_continuation_histories(tables);
        }

        // setoptionで変更された可能性があるため、最新値を反映
        worker.max_moves_to_draw = self.max_moves_to_draw;
        worker.search_tune_params = self.search_tune_params;
        worker.draw_value_black = self.draw_value_black;
        worker.draw_value_white = self.draw_value_white;
        worker.entering_king_rule = self.entering_king_rule;

        // 探索状態のリセット（履歴はクリアしない）
        worker.prepare_search(&limits);
        worker.allow_tt_write = true;

        // 探索深さを決定
        let max_depth = if limits.depth > 0 {
            limits.depth
        } else {
            MAX_PLY // 可能な限り深く探索
        };

        // SkillLevel設定を構築（手加減）
        let mut skill = Skill::from_options(&self.skill_options);
        let skill_enabled = skill.enabled();

        #[cfg(not(target_arch = "wasm32"))]
        let game_mate_started = {
            self.game_mate.reap();
            let side = pos.side_to_move();
            self.game_mate_config.is_some_and(|mut config| {
                config.threads = config.threads.min(self.num_threads.saturating_sub(1));
                if !helper_search_enabled
                    || self.game_mate.busy_threads() != 0
                    || config.threads == 0
                    || skill_enabled
                    || limits.ponder
                    || limits.infinite
                    || limits.analysis.is_some()
                    || limits.nodes != 0
                    || limits.depth != 0
                    || limits.rtime != 0
                    || limits.perft != 0
                    || limits.multi_pv != 1
                    || !limits.search_moves.is_empty()
                    || (limits.movetime <= 0
                        && limits.time_left(side) <= 0
                        && limits.byoyomi_time(side) <= 0
                        && limits.increment(side) <= 0)
                    || self.entering_king_rule == EnteringKingRule::TryRule
                    || pos.declaration_win(self.entering_king_rule) != Move::NONE
                    || !crate::mate::dfpn::game::has_checking_move(pos)
                {
                    return false;
                }
                let Some(deadline) = time_manager.maximum_deadline() else {
                    return false;
                };
                self.game_mate.start(
                    config,
                    pos,
                    self.max_moves_to_draw,
                    deadline,
                    Arc::clone(&self.stop),
                )
            })
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            limits.reserved_game_mate_threads = self.game_mate.busy_threads();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let active_helpers = self.num_threads.saturating_sub(1 + limits.reserved_game_mate_threads);

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(voters) = soft_stop_voters(
            self.time_options.soft_stop_vote_pct,
            &limits,
            if helper_search_enabled {
                active_helpers
            } else {
                0
            },
            time_manager.is_final_push(),
        ) {
            let vote = Arc::new(super::SoftStopVote::new(
                voters,
                self.time_options.soft_stop_vote_pct,
                super::TimeFactorSeed {
                    iter_value: self.iter_value,
                    best_previous_average_score: self.best_previous_average_score,
                    previous_time_reduction: self.previous_time_reduction,
                },
            ));
            limits.soft_stop_vote = Some(Arc::clone(&vote));
            time_manager.set_soft_stop_vote(vote);
        }

        if helper_search_enabled {
            self.thread_pool.start_thinking(
                pos,
                limits.clone(),
                max_depth,
                self.time_options,
                self.max_moves_to_draw,
                draw_value_black,
                draw_value_white,
                self.entering_king_rule,
                skill_enabled,
            );
        }

        // 探索実行（コールバックなしの場合はダミーを渡す）
        let _effective_multi_pv = match on_info.as_mut() {
            Some(callback) => {
                // 検証は公開用コピーに限定し、内部 RootMoves/previous_pv を変えない。
                let root_pos = pos.clone();
                let rule = self.entering_king_rule;
                #[cfg(test)]
                let corrupt = self.corrupt_public_pv.clone();
                self.search_with_callback(
                    pos,
                    &limits,
                    &mut time_manager,
                    max_depth,
                    &mut |info: &SearchInfo| {
                        #[cfg(feature = "allocation-stats")]
                        let _allocation_scope = crate::allocation_stats::Scope::enter(
                            crate::allocation_stats::Phase::Output,
                        );
                        let mut public_info = info.clone();
                        #[cfg(test)]
                        if let Some(pv) = corrupt.as_ref() {
                            public_info.pv = pv.clone();
                        }
                        public_info.pv.truncate(legal_pv_prefix_len(
                            &root_pos,
                            &public_info.pv,
                            rule,
                        ));
                        callback(&public_info);
                    },
                    skill_enabled,
                )
            }
            None => {
                let mut noop = |_info: &SearchInfo| {};
                self.search_with_callback(
                    pos,
                    &limits,
                    &mut time_manager,
                    max_depth,
                    &mut noop,
                    skill_enabled,
                )
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        let game_mate = self.game_mate.finish().filter(|_| game_mate_started);

        if helper_search_enabled {
            self.stop.store(true, Ordering::SeqCst);
            self.thread_pool.wait_for_search_finished();
        }

        let use_best_thread = limits.analysis.is_none()
            && self.num_threads > 1
            && should_use_best_thread_selection(&limits, skill_enabled);
        let debug_best_thread = best_thread_debug_enabled();

        let best_thread_id = {
            let worker = self
                .worker
                .as_ref()
                .expect("worker should be initialized by search_with_callback");
            get_best_thread_id(
                worker,
                &self.thread_pool,
                use_best_thread,
                debug_best_thread,
                #[cfg(not(target_arch = "wasm32"))]
                active_helpers,
            )
        };

        let best_result = if best_thread_id == 0 {
            let worker = self
                .worker
                .as_ref()
                .expect("worker should be initialized by search_with_callback");
            collect_best_thread_result(worker, pos, &limits, skill_enabled, &mut skill)
        } else {
            // Native: Use helper_threads() to access Thread objects directly.
            // Wasm without wasm-threads: helper_threads() is always empty, so this
            // yields None and the main worker result below is used.
            #[cfg(not(all(target_arch = "wasm32", feature = "wasm-threads")))]
            let result = {
                let mut result = None;
                for thread in self.thread_pool.helper_threads() {
                    if thread.id() == best_thread_id {
                        result = Some(thread.with_worker(|worker: &mut SearchWorker| {
                            collect_best_thread_result(
                                worker,
                                pos,
                                &limits,
                                skill_enabled,
                                &mut skill,
                            )
                        }));
                        break;
                    }
                }
                result
            };

            // Wasm with wasm-threads: Use helper_results() to get collected results
            #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
            let result = {
                let helper_results = self.thread_pool.helper_results();
                helper_results.iter().find(|r| r.thread_id == best_thread_id).map(|r| {
                    // Apply skill-based move weakening if enabled
                    let (best_move, score) = if skill_enabled && !r.top_moves.is_empty() {
                        let mut rng = rand::rng();
                        let picked = skill.pick_best_from_pairs(&r.top_moves, &mut rng);
                        if picked != Move::NONE {
                            // Find the score of the picked move from top_moves
                            let picked_score = r
                                .top_moves
                                .iter()
                                .find(|(mv, _)| *mv == picked)
                                .map(|(_, score)| *score)
                                .unwrap_or(r.best_score);
                            (picked, picked_score)
                        } else {
                            (r.best_move, r.best_score)
                        }
                    } else {
                        (r.best_move, r.best_score)
                    };
                    BestThreadResult {
                        best_move,
                        score,
                        // skill 有効時は MultiPV が 2 以上なので、中断した反復の結果は採用されず Exact になる。
                        bound: if skill_enabled {
                            Bound::Exact
                        } else {
                            r.best_bound
                        },
                        completed_depth: r.completed_depth,
                        sel_depth: self.worker.as_ref().map(|w| w.state.sel_depth).unwrap_or(0),
                        nodes: r.nodes,
                        // Use the actual best score (not skill-weakened) for time management
                        // and aspiration window initialization, matching native behavior.
                        best_previous_score: Some(r.best_score),
                        best_previous_average_score: Some(r.best_score),
                        pv: Vec::new(), // Cannot get PV from helper in Wasm
                    }
                })
            };

            result.unwrap_or_else(|| {
                let worker = self
                    .worker
                    .as_ref()
                    .expect("worker should be initialized by search_with_callback");
                collect_best_thread_result(worker, pos, &limits, skill_enabled, &mut skill)
            })
        };

        #[cfg(not(target_arch = "wasm32"))]
        let best_result = if let Some(mate) = game_mate {
            if best_result.best_move == Move::WIN {
                best_result
            } else {
                println!(
                    "info string game mate verified: {} in {} plies",
                    mate.first.to_usi(),
                    mate.plies
                );
                BestThreadResult {
                    best_move: mate.first,
                    score: Value::mate_in(i32::from(mate.plies)),
                    bound: Bound::Lower,
                    pv: vec![mate.first],
                    ..best_result
                }
            }
        } else {
            best_result
        };
        let BestThreadResult {
            best_move,
            score,
            bound,
            completed_depth,
            sel_depth,
            nodes: _best_nodes,
            best_previous_score,
            best_previous_average_score,
            mut pv,
        } = best_result;
        // helper 採択と skill 選択で公開する手が変わるため、確定した後に検証する。
        if pv.is_empty() && best_move != Move::NONE {
            pv.push(best_move);
        }
        #[cfg(test)]
        if let Some(corrupt) = self.corrupt_public_pv.as_ref() {
            pv = corrupt.clone();
        }
        pv.truncate(legal_pv_prefix_len(pos, &pv, self.entering_king_rule));
        let ponder_move = pv.get(1).copied().filter(|mv| !mv.is_win()).unwrap_or(Move::NONE);
        let total_nodes = {
            let main_nodes = self.worker.as_ref().map(|w| w.state.nodes).unwrap_or(0);

            // Native: Use helper_threads() to get node counts
            #[cfg(not(target_arch = "wasm32"))]
            let helper_nodes =
                self.thread_pool.helper_threads().iter().take(active_helpers).fold(
                    0u64,
                    |acc, thread| {
                        acc.saturating_add(thread.with_worker(|worker| worker.state.nodes))
                    },
                );

            // Wasm with wasm-threads: Use helper_nodes() to get node counts
            #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
            let helper_nodes = self.thread_pool.helper_nodes();

            // Wasm without wasm-threads: No helper threads
            #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
            let helper_nodes = 0u64;

            main_nodes.saturating_add(helper_nodes)
        };

        // 読み終えていない段の途中の本を出したまま止まったら、完了した反復の 2 本目以降を出し直す。
        // 本ごとの最後の info を読む呼出側に、深さの違う本が混ざって同じ手が 2 本に並ばないようにする。
        // MultiPV が 2 以上なら根の手は完了した反復に戻っている。
        #[cfg(feature = "search-updates")]
        if time_manager.take_unfinished_pv_lines()
            && limits.analysis.is_none()
            && completed_depth > 0
            && let Some(callback) = on_info.as_mut()
            && let Some(worker) = self.worker.as_ref()
        {
            let time_ms = time_manager.wall_elapsed().max(0) as u64;
            let nps = total_nodes.saturating_mul(1000) / time_ms.max(1);
            let hashfull = self.tt.hashfull(3) as u32;
            for (idx, root_move) in
                worker.state.root_moves.iter().enumerate().take(_effective_multi_pv).skip(1)
            {
                if !root_score_is_initialized(root_move.score) {
                    continue;
                }
                let mut line_pv = root_move.pv.clone();
                line_pv.truncate(legal_pv_prefix_len(pos, &line_pv, self.entering_king_rule));
                callback(&SearchInfo {
                    depth: completed_depth,
                    sel_depth: root_move.sel_depth,
                    score: root_move.score,
                    bound: root_move.score_bound(),
                    nodes: total_nodes,
                    time_ms,
                    nps,
                    hashfull,
                    pv: line_pv,
                    multi_pv: idx + 1,
                });
            }
        }

        // Lazy SMPで採択したbestThreadのPVをbestmove直前の最終infoとして再出力する。
        // 最後の info の pv 先頭を bestmove に揃えるため、採択ライン (multipv 1) を出す。
        // score が番兵 (±INFINITE) のまま = depth 1 の初手完了前に中断した場合は
        // 出さない。
        // Wasm helper 採択で PV を取得できない場合も bestmove 1 手の PV で保証を保つ。
        if let Some(callback) = on_info.as_mut()
            && limits.analysis.is_none()
            && best_move != Move::NONE
            && root_score_is_initialized(score)
        {
            #[cfg(feature = "allocation-stats")]
            let _allocation_scope =
                crate::allocation_stats::Scope::enter(crate::allocation_stats::Phase::Output);
            let final_pv = pv.clone();
            let time_ms = time_manager.wall_elapsed() as u64;
            let nps = total_nodes.saturating_mul(1000) / time_ms.max(1);
            let info = SearchInfo {
                depth: completed_depth,
                sel_depth,
                score,
                bound,
                nodes: total_nodes,
                time_ms,
                nps,
                hashfull: self.tt.hashfull(3) as u32,
                pv: final_pv,
                multi_pv: 1,
            };
            callback(&info);
        }

        if let Some(side) = nodes_time_side {
            self.charge_nodes_time(&limits, side, total_nodes);
        }

        // 次の手番のために timeReduction を持ち回る
        self.previous_time_reduction = time_manager.previous_time_reduction();

        // 次回のfallingEval計算のために平均スコアを保存
        self.best_previous_score = best_previous_score;
        self.best_previous_average_score = best_previous_average_score;
        self.last_game_ply = Some(ply);

        // 探索統計レポートを取得（search-stats feature有効時のみ内容あり）
        let stats_report = self.worker.as_ref().map(|w| w.get_stats_report()).unwrap_or_default();

        #[cfg(target_os = "linux")]
        drop(numa_affinity);

        SearchResult {
            best_move,
            ponder_move,
            score,
            bound,
            depth: completed_depth,
            nodes: total_nodes,
            pv,
            stats_report,
        }
    }

    /// コールバック付きで探索を実行
    fn search_with_callback<F>(
        &mut self,
        pos: &mut Position,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
        max_depth: Depth,
        mut on_info: F,
        skill_enabled: bool,
    ) -> usize
    where
        F: FnMut(&SearchInfo),
    {
        // 深さペーシングの状態を初期化
        self.increase_depth = true;
        self.increase_depth_shared.store(true, Ordering::Relaxed);
        self.search_again_counter = 0;

        // workerを一時的に取り出す（借用チェッカー対策）
        let mut worker = self.worker.take().expect("worker should be available");

        // MainThreadState を構築
        let mut main_state = MainThreadState {
            ponderhit_flag: &self.ponderhit_flag,
            start_time: self.start_time.unwrap(),
            tt: &self.tt,
            #[cfg(any(not(target_arch = "wasm32"), feature = "wasm-threads"))]
            thread_pool: &self.thread_pool,
            increase_depth: self.increase_depth,
            search_again_counter: self.search_again_counter,
            best_previous_average_score: self.best_previous_average_score,
            iter_value: self.iter_value,
            iter_idx: self.iter_idx,
            last_best_move: self.last_best_move,
            last_best_move_depth: self.last_best_move_depth,
            tot_best_move_changes: self.tot_best_move_changes,
            increase_depth_shared: &self.increase_depth_shared,
        };

        #[cfg(feature = "search-tree-sample")]
        {
            worker.state.tree_sampler = self.tree_sampler.take();
            if let Some(sampler) = worker.state.tree_sampler.as_deref_mut() {
                sampler.begin_search(pos.game_ply());
            }
        }
        let mut noop_progress = |_nodes: u64, _bmc: f64| {};
        let result = iterative_deepening(
            &mut worker,
            pos,
            limits,
            time_manager,
            max_depth,
            skill_enabled,
            &self.increase_depth_shared,
            Some(&mut main_state),
            &mut on_info,
            &mut noop_progress,
        );

        // MainThreadState から書き戻し
        self.increase_depth = main_state.increase_depth;
        self.search_again_counter = main_state.search_again_counter;
        self.iter_value = main_state.iter_value;
        self.iter_idx = main_state.iter_idx;
        self.last_best_move = main_state.last_best_move;
        self.last_best_move_depth = main_state.last_best_move_depth;
        self.tot_best_move_changes = main_state.tot_best_move_changes;

        #[cfg(feature = "search-tree-sample")]
        {
            self.tree_sampler = worker.state.tree_sampler.take();
        }

        // workerを戻す
        self.worker = Some(worker);

        result
    }

    /// 探索中の局面の書き出しを設定する。`None` で止める。累計とバッファは捨てる。
    ///
    /// 書き出すのは main thread の探索だけ。`config.probability` が 0..=1 の外なら panic する。
    #[cfg(feature = "search-tree-sample")]
    pub fn set_tree_sample(&mut self, config: Option<super::TreeSampleConfig>, seed: u64) {
        self.tree_sampler =
            config.map(|config| Box::new(super::tree_sample::TreeSampler::new(config, seed)));
    }

    /// 書き出しの乱数を `seed` から始め直す。設定が無ければ何もしない。
    #[cfg(feature = "search-tree-sample")]
    pub fn reseed_tree_sample(&mut self, seed: u64) {
        if let Some(sampler) = self.tree_sampler.as_deref_mut() {
            sampler.reseed(seed);
        }
    }

    /// 積んだ標本を `out` の末尾へ移す。
    #[cfg(feature = "search-tree-sample")]
    pub fn drain_tree_samples(&mut self, out: &mut Vec<super::TreeSample>) {
        if let Some(sampler) = self.tree_sampler.as_deref_mut() {
            sampler.drain_into(out);
        }
    }

    /// 設定してからの条件ごとの累計。
    #[cfg(feature = "search-tree-sample")]
    pub fn tree_sample_stats(&self) -> super::TreeSampleStats {
        self.tree_sampler.as_deref().map(|sampler| sampler.stats()).unwrap_or_default()
    }
}

/// メインスレッド固有の可変状態
///
/// `search_with_callback` 呼び出し前に `Search` のフィールドから構築し、
/// 戻った後に書き戻す。
struct MainThreadState<'a> {
    ponderhit_flag: &'a AtomicBool,
    start_time: Instant,
    tt: &'a TranspositionTable,
    #[cfg(any(not(target_arch = "wasm32"), feature = "wasm-threads"))]
    thread_pool: &'a ThreadPool,
    // owned (書き戻し対象)
    increase_depth: bool,
    search_again_counter: i32,
    best_previous_average_score: Option<Value>,
    iter_value: [Value; 4],
    iter_idx: usize,
    last_best_move: Move,
    last_best_move_depth: Depth,
    tot_best_move_changes: f64,
    increase_depth_shared: &'a AtomicBool,
}

impl MainThreadState<'_> {
    /// メインスレッドの局面数に補助スレッドの分を足す。
    fn total_nodes(&self, main_nodes: u64) -> u64 {
        // Native: Use helper_threads() to get node counts
        #[cfg(not(target_arch = "wasm32"))]
        let helper_nodes = self
            .thread_pool
            .helper_threads()
            .iter()
            .fold(0u64, |acc, thread| acc.saturating_add(thread.nodes()));

        // Wasm with wasm-threads: Use helper_nodes() for realtime node counts
        #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
        let helper_nodes = self.thread_pool.helper_nodes();

        // Wasm without wasm-threads: No helper threads
        #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
        let helper_nodes = 0u64;

        main_nodes.saturating_add(helper_nodes)
    }

    fn compute_time_factors(
        &self,
        best_value: Value,
        completed_depth: Depth,
        tot_best_move_changes: f64,
        thread_count: usize,
    ) -> (f64, f64, f64, usize) {
        let prev_avg_raw = self.best_previous_average_score.unwrap_or(Value::INFINITE).raw();
        let iter_val = self.iter_value[self.iter_idx];
        log::trace!(
            target: "rshogi_core::search::time",
            "event=evaluation_reference depth={} previous_average_raw={} iteration_reference_raw={} best_raw={} last_best_depth={}",
            completed_depth, prev_avg_raw, iter_val.raw(), best_value.raw(), self.last_best_move_depth,
        );
        let falling_eval = calculate_falling_eval(prev_avg_raw, iter_val.raw(), best_value.raw());
        let time_reduction = calculate_time_reduction(completed_depth, self.last_best_move_depth);
        (falling_eval, time_reduction, tot_best_move_changes, thread_count)
    }

    fn update_time_factor_state(&mut self, best_value: Value, tot_best_move_changes: f64) {
        self.iter_value[self.iter_idx] = best_value;
        self.iter_idx = (self.iter_idx + 1) % self.iter_value.len();
        self.tot_best_move_changes = tot_best_move_changes;
    }
}

/// 補助スレッドが目安時間の票を決めるための、自分の反復の安定度の状態。
///
/// main の `MainThreadState` と同じ式で目安時間を求める。最善手の変化は自分の分だけを数える。
struct HelperSoftStopState {
    iter_value: [Value; 4],
    iter_idx: usize,
    best_previous_average_score: Option<Value>,
    last_best_move: Move,
    last_best_move_depth: Depth,
    tot_best_move_changes: f64,
}

impl HelperSoftStopState {
    fn new(seed: &super::TimeFactorSeed) -> Self {
        Self {
            iter_value: seed.iter_value,
            iter_idx: 0,
            best_previous_average_score: seed.best_previous_average_score,
            last_best_move: Move::NONE,
            last_best_move_depth: 0,
            tot_best_move_changes: 0.0,
        }
    }

    /// 反復を終えたときに呼び、目安時間に達していれば票を入れる。
    fn on_iteration(
        &mut self,
        worker: &SearchWorker,
        depth: Depth,
        best_move_changes: f64,
        time_manager: &mut TimeManagement,
    ) {
        if worker.state.best_move != self.last_best_move {
            self.last_best_move = worker.state.best_move;
            self.last_best_move_depth = depth;
        }
        self.tot_best_move_changes = self.tot_best_move_changes / 2.0 + best_move_changes;
        let Some(best) = worker.state.root_moves.get(0) else {
            return;
        };
        let best_value = best.score;
        let falling_eval = calculate_falling_eval(
            self.best_previous_average_score.unwrap_or(Value::INFINITE).raw(),
            self.iter_value[self.iter_idx].raw(),
            best_value.raw(),
        );
        let time_reduction =
            calculate_time_reduction(worker.state.completed_depth, self.last_best_move_depth);
        let total_time = time_manager.total_time_for_iteration(
            falling_eval,
            time_reduction,
            self.tot_best_move_changes,
            1,
        );
        let total_time = if worker.state.root_moves.len() == 1 {
            total_time.min(500.0)
        } else {
            total_time
        };
        let nodes_effort = normalize_nodes_effort(best.effort, worker.state.nodes);
        time_manager.vote_if_soft_limit_reached(
            time_manager.elapsed(),
            total_time,
            nodes_effort,
            worker.state.completed_depth,
        );
        self.iter_value[self.iter_idx] = best_value;
        self.iter_idx = (self.iter_idx + 1) % self.iter_value.len();
    }
}

/// メインスレッドとワーカーで共用する反復深化ループ。
///
/// メインスレッドでは `main_state = Some(...)` で呼び出し、
/// ヘルパースレッドでは `main_state = None` で呼び出す。
/// `main_state` がある場合だけメインスレッド用の処理を行う。
fn iterative_deepening<FInfo, FProgress>(
    worker: &mut SearchWorker,
    pos: &mut Position,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
    max_depth: Depth,
    skill_enabled: bool,
    increase_depth_shared: &AtomicBool,
    mut main_state: Option<&mut MainThreadState>,
    on_info: &mut FInfo,
    on_progress: &mut FProgress,
) -> usize
where
    FInfo: FnMut(&SearchInfo),
    FProgress: FnMut(u64, f64),
{
    let is_main = main_state.is_some();
    #[cfg(feature = "allocation-stats")]
    let _allocation_scope =
        crate::allocation_stats::Scope::enter(crate::allocation_stats::Phase::Iteration);

    let soft_stop_seed = if is_main {
        None
    } else {
        time_manager.soft_stop_vote().map(|vote| *vote.seed())
    };
    let mut helper_soft_stop = soft_stop_seed.map(|seed| {
        time_manager.set_previous_time_reduction(seed.previous_time_reduction);
        HelperSoftStopState::new(&seed)
    });

    // 毎 go の開始時に全スロットの cutoff_cnt をクリアする。孫スロット方式のクリア経路に
    // 穴があっても go をまたぐ寿命比例の蓄積と i32 overflow を起こさないための防御で、
    // go 内の蓄積は保持される。
    for stack in &mut worker.state.stack {
        stack.cutoff_cnt = 0;
    }

    // ルート手を初期化
    if worker.state.completed_depth == 0 {
        worker.state.root_moves = super::RootMoves::from_legal_moves(pos, &limits.search_moves);
    }

    // root の入玉宣言勝ちチェック
    // 探索内の宣言勝ち判定は probe_transposition と qsearch で行う。
    let decl_move = pos.declaration_win(worker.entering_king_rule);
    if decl_move != Move::NONE {
        // 宣言勝ち可能: root_moves に追加してスコア MATE を設定
        // searchmoves に関係なく追加する
        if worker.state.root_moves.find(decl_move).is_none() {
            worker.state.root_moves.push(super::RootMove::new(decl_move));
        }
        if let Some(idx) = worker.state.root_moves.find(decl_move) {
            worker.state.root_moves[idx].score = Value::MATE;
            worker.state.root_moves.move_to_front(idx);
        }
        worker.state.best_move = decl_move;
        worker.state.completed_depth = 1;

        if is_main {
            println!("info string declaration win: {}", decl_move.to_usi());
        }

        wait_for_search_release(worker.state.abort, limits, time_manager, main_state.as_deref());
        return 0;
    }

    if worker.state.root_moves.is_empty() {
        worker.state.best_move = Move::NONE;
        wait_for_search_release(worker.state.abort, limits, time_manager, main_state.as_deref());
        return 0;
    }

    // 合法手が1つの場合は500ms上限を適用
    if limits.analysis.is_none() && worker.state.root_moves.len() == 1 {
        time_manager.apply_single_move_limit();
    }

    let mut effective_multi_pv = limits.multi_pv;
    if skill_enabled {
        effective_multi_pv = effective_multi_pv.max(4);
    }
    effective_multi_pv = effective_multi_pv.min(worker.state.root_moves.len());

    // 中断したとき、MultiPV・skill の順位や確定値を求める呼出側の結果を完了した反復へ戻すために保存する。
    let mut completed_root_moves = if worker.state.completed_depth > 0 {
        worker.state.root_moves.clone()
    } else {
        super::RootMoves::new()
    };

    // ヘルパー用のローカル search_again_counter
    let mut local_search_again_counter: i32 = 0;

    // 評価値・最善手がそれぞれ続けて安定した反復の数 (aspiration の初期幅に使う)
    let mut eval_stability = 0;
    let mut pv_stability = 0;
    let mut last_best_root_move = Move::NONE;

    // 反復深化ループ開始前に best_move を初期化
    // nodes 制限等で depth 1 完了前に abort された場合でも有効な手を返すため
    if !worker.state.root_moves.is_empty() {
        worker.state.best_move = worker.state.root_moves[0].mv();
    }

    // 反復深化ループ
    for depth in (worker.state.completed_depth + 1)..=max_depth {
        time_manager.publish_nodes(worker.state.nodes);
        if worker.state.abort || time_manager.stop_requested() {
            if is_main {
                time_manager.trace_external_stop();
            }
            worker.state.abort = true;
            break;
        }

        // search_again_counter 更新
        let inc_depth = if let Some(ref ms) = main_state {
            ms.increase_depth
        } else {
            increase_depth_shared.load(Ordering::Relaxed)
        };
        if !inc_depth {
            if let Some(ref mut ms) = main_state {
                ms.search_again_counter += 1;
            } else {
                local_search_again_counter += 1;
            }
        }

        // メインのみ: ponderhit検出、should_stop チェック
        if let Some(ref ms) = main_state {
            if ms.ponderhit_flag.swap(false, Ordering::Relaxed) {
                time_manager.on_ponderhit();
            }
            let is_pondering = time_manager.is_pondering();
            if depth > 1 && !is_pondering && time_manager.should_stop(depth) {
                break;
            }
        }

        // 詰みを読みきった場合の早期終了
        // ponder中は stop/ponderhit を待つ必要があるため早期終了しない（USI仕様準拠）
        let is_pondering_now = main_state.as_ref().is_some_and(|_| time_manager.is_pondering());
        if effective_multi_pv == 1
            && depth > 1
            && !is_pondering_now
            && !worker.state.root_moves.is_empty()
        {
            let best_value = worker.state.root_moves[0].score;

            if proven_mate_depth_exceeded(best_value, depth) {
                break;
            }
        }

        // メインのみ: if (!mainThread) continue; に対応する部分はループ末尾で処理

        let iteration_start = (is_main
            && log::log_enabled!(target: "rshogi_core::search::time", log::Level::Trace))
        .then(|| time_manager.elapsed());
        if let Some(elapsed) = iteration_start {
            log::trace!(
                target: "rshogi_core::search::time",
                "event=iteration_start depth={} elapsed_ms={} effective_elapsed_ms={} increase_depth={} deadline_ms={}",
                depth, elapsed, time_manager.elapsed_from_ponderhit(), inc_depth,
                time_manager.search_end(),
            );
        }

        let search_depth = depth;
        worker.state.root_depth = search_depth;
        worker.state.sel_depth = 0;

        let search_again_counter = if let Some(ref ms) = main_state {
            ms.search_again_counter
        } else {
            local_search_again_counter
        };

        // MultiPVループ
        let mut processed_pv = 0;
        let mut depth_aborted = false;
        for pv_idx in 0..effective_multi_pv {
            if worker.state.abort {
                break;
            }

            // Aspiration Window（average/mean_squaredベース）
            let (mut alpha, mut beta, mut delta) = compute_aspiration_window(
                &worker.state.root_moves[pv_idx],
                worker.thread_id,
                eval_stability.min(pv_stability),
                &worker.search_tune_params,
            );
            worker.state.seek_mate = seek_mate_for(
                worker.state.root_moves[pv_idx].previous_score,
                search_depth,
                worker.search_tune_params.seek_mate_threshold_base,
            );
            let mut failed_high_cnt = 0;
            let mut pv_aborted = false;

            // Aspiration Windowループ
            loop {
                let adjusted_depth =
                    (search_depth - failed_high_cnt - (3 * (search_again_counter + 1) / 4)).max(1);

                // Aspiration retry ごとに node budget を測る。guard 自体は一度発火したら
                // go の残り全体で有効にし、別 retry で同じ病的連鎖が再発するのを防ぐ。
                worker.state.begin_depth_liveness_attempt();
                let score = if pv_idx == 0 {
                    worker.search_root(pos, adjusted_depth, alpha, beta, limits, time_manager)
                } else {
                    worker.search_root_for_pv(
                        pos,
                        search_depth,
                        alpha,
                        beta,
                        pv_idx,
                        limits,
                        time_manager,
                    )
                };

                // aspiration loop 内ソート
                worker.state.root_moves.stable_sort_range(pv_idx, worker.state.root_moves.len());

                // nodes 制限等で探索が中断された場合の停止判定
                // abort フラグに加え、nodes 制限超過も直接チェックする
                // （check_abort は頻度制御で呼び出されるため、abort フラグが
                //   立っていないまま search_root が返ることがある）
                time_manager.publish_nodes(worker.state.nodes);
                if worker.state.abort
                    || time_manager.node_limit_reached(limits, worker.state.nodes)
                    || time_manager.stop_requested()
                {
                    if is_main {
                        time_manager.trace_external_stop();
                    }
                    worker.state.abort = true;
                    pv_aborted = true;
                    depth_aborted = true;
                    break;
                }

                // Window調整
                if score <= alpha {
                    beta = alpha;
                    alpha = Value::new(
                        score.raw().saturating_sub(delta.raw()).max(-Value::INFINITE.raw()),
                    );
                    failed_high_cnt = 0;
                    // メインのみ
                    if is_main {
                        time_manager.reset_stop_on_ponderhit();
                    }
                } else if score >= beta {
                    alpha = Value::new((beta.raw() - delta.raw()).max(alpha.raw()));
                    beta = Value::new(
                        score.raw().saturating_add(delta.raw()).min(Value::INFINITE.raw()),
                    );
                    failed_high_cnt += 1;
                } else {
                    break;
                }

                // delta 更新
                delta = Value::new(
                    delta.raw().saturating_add(delta.raw() / 3).min(Value::INFINITE.raw()),
                );
            }

            // 安定ソート [pv_idx..]
            worker.state.root_moves.stable_sort_range(pv_idx, worker.state.root_moves.len());
            // 探索済みのPVライン全体も安定ソートして順位を保つ
            // abortしたdepthのinfoは出さない。最終infoは反復深化の後に決めた結果 (完了した反復、
            // または根の先頭に別の手が残った中断反復) から作る。
            // 完了済みラインの取りこぼしはMultiPV>1のみで許容し、探索状態の安定ソートは中断時も維持する。
            worker.state.root_moves.stable_sort_range(0, pv_idx + 1);
            if !pv_aborted {
                processed_pv = pv_idx + 1;
            }

            // 最後の本は反復の終わりの on_info で全部の本と一緒に出す。
            #[cfg(feature = "search-updates")]
            if let Some(ref ms) = main_state
                && !pv_aborted
                && pv_idx + 1 < effective_multi_pv
                && time_manager.updates_active(worker.state.nodes)
            {
                report_finished_pv_lines(worker, ms, time_manager, depth, pv_idx + 1);
            }
        }

        // MultiPVループ完了後の最終ソート
        if !worker.state.abort && effective_multi_pv > 1 {
            worker.state.root_moves.stable_sort_range(0, effective_multi_pv);
        }

        if let Some(start) = iteration_start {
            let elapsed = time_manager.elapsed();
            log::trace!(
                target: "rshogi_core::search::time",
                "event=iteration_end depth={} elapsed_ms={} effective_elapsed_ms={} iteration_ms={} aborted={} main_nodes={} best_move={} score_raw={}",
                depth, elapsed, time_manager.elapsed_from_ponderhit(),
                elapsed.saturating_sub(start), worker.state.abort, worker.state.nodes,
                worker.state.root_moves[0].mv().to_usi(), worker.state.root_moves[0].score.raw(),
            );
        }

        // メインのみ: info出力（GUI詰まり防止）
        if let Some(ref ms) = main_state
            && processed_pv > 0
            && !depth_aborted
        {
            let elapsed = ms.start_time.elapsed();
            let time_ms = elapsed.as_millis() as u64;
            let total_nodes = ms.total_nodes(worker.state.nodes);
            // 途中経過を出しているときは、段の途中の値と同じ時計・共有カウンタにそろえ、
            // 続けて届く値が逆戻りしないようにする。
            #[cfg(feature = "search-updates")]
            let (time_ms, total_nodes) = if time_manager.has_updates() {
                time_manager.publish_nodes(worker.state.nodes);
                (
                    time_manager.wall_elapsed().max(0) as u64,
                    time_manager.budget_nodes(worker.state.nodes),
                )
            } else {
                (time_ms, total_nodes)
            };
            let nps = total_nodes.saturating_mul(1000).checked_div(time_ms).unwrap_or(0);

            for pv_idx in 0..processed_pv {
                let root_move = &worker.state.root_moves[pv_idx];
                if !root_score_is_initialized(root_move.score) {
                    continue;
                }
                let info = SearchInfo {
                    depth,
                    sel_depth: root_move.sel_depth,
                    score: root_move.score,
                    bound: root_move.score_bound(),
                    nodes: total_nodes,
                    time_ms,
                    nps,
                    hashfull: ms.tt.hashfull(3) as u32,
                    pv: root_move.pv.clone(),
                    multi_pv: pv_idx + 1, // 1-indexed
                };
                on_info(&info);
            }
        }

        // Depth完了後の処理
        if !worker.state.abort {
            #[cfg(feature = "search-updates")]
            time_manager.complete_pv_lines();
            worker.state.completed_depth = search_depth;
            worker.state.best_move = worker.state.root_moves[0].mv();

            let best_root = &worker.state.root_moves[0];
            if (best_root.score.raw() - best_root.average_score.raw()).abs()
                < worker.search_tune_params.asp_stability_eval_margin
            {
                eval_stability += 1;
            } else {
                eval_stability = 0;
            }
            if best_root.mv() == last_best_root_move {
                pv_stability += 1;
            } else {
                pv_stability = 0;
            }
            last_best_root_move = best_root.mv();

            // previous_scoreを次のiterationのためにシード
            // 前回のスコアを保存する。
            for rm in worker.state.root_moves.iter_mut() {
                rm.previous_score = rm.score;
            }

            completed_root_moves.clone_from(&worker.state.root_moves);

            let best_move_changes = worker.state.best_move_changes;
            worker.state.best_move_changes = 0.0;

            if let Some(ref mut ms) = main_state {
                // メインのみ: last_best_move 更新
                if worker.state.best_move != ms.last_best_move {
                    ms.last_best_move = worker.state.best_move;
                    ms.last_best_move_depth = depth;
                }

                // 評価変動・timeReduction・最善手不安定性をまとめて適用
                let best_value = if worker.state.root_moves.is_empty() {
                    Value::ZERO
                } else {
                    worker.state.root_moves[0].score
                };
                let completed_depth = worker.state.completed_depth;
                let effort = if worker.state.root_moves.is_empty() {
                    0.0
                } else {
                    worker.state.root_moves[0].effort
                };
                let nodes = worker.state.nodes;
                let root_moves_len = worker.state.root_moves.len();

                // Native: Use helper_threads() to collect best_move_changes
                #[cfg(not(target_arch = "wasm32"))]
                let (changes_sum, thread_count) = {
                    let helpers = ms.thread_pool.helper_threads();
                    let helper_threads =
                        &helpers[..helpers.len().saturating_sub(limits.reserved_game_mate_threads)];
                    let mut changes = Vec::with_capacity(helper_threads.len() + 1);
                    changes.push(best_move_changes);
                    for thread in helper_threads {
                        changes.push(thread.take_best_move_changes());
                    }
                    aggregate_best_move_changes(&changes)
                };

                // Wasm with wasm-threads: Use helper_best_move_changes() for realtime values
                #[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
                let (changes_sum, thread_count) = {
                    let helper_changes = ms.thread_pool.take_helper_best_move_changes();
                    let mut changes = Vec::with_capacity(helper_changes.len() + 1);
                    changes.push(best_move_changes);
                    changes.extend(helper_changes);
                    aggregate_best_move_changes(&changes)
                };

                // Wasm without wasm-threads: Only main thread
                #[cfg(all(target_arch = "wasm32", not(feature = "wasm-threads")))]
                let (changes_sum, thread_count) = (best_move_changes, 1);

                // totBestMoveChanges /= 2
                let tot_best_move_changes = ms.tot_best_move_changes / 2.0 + changes_sum;

                if limits.use_time_management()
                    && !time_manager.stop_on_ponderhit()
                    && time_manager.search_end() == 0
                {
                    let (falling_eval, time_reduction, tot_changes, threads) = ms
                        .compute_time_factors(
                            best_value,
                            completed_depth,
                            tot_best_move_changes,
                            thread_count,
                        );
                    let total_time = time_manager.total_time_for_iteration(
                        falling_eval,
                        time_reduction,
                        tot_changes,
                        threads,
                    );

                    let nodes_effort = normalize_nodes_effort(effort, nodes);

                    let total_time = if root_moves_len == 1 {
                        total_time.min(500.0)
                    } else {
                        total_time
                    };
                    let elapsed_time = time_manager.elapsed_from_ponderhit() as f64;
                    time_manager.apply_iteration_timing(
                        time_manager.elapsed(),
                        total_time,
                        nodes_effort,
                        completed_depth,
                    );

                    // 次iterationで深さを伸ばすかの判定
                    ms.increase_depth =
                        time_manager.is_pondering() || elapsed_time <= total_time * 0.503;
                    ms.increase_depth_shared.store(ms.increase_depth, Ordering::Relaxed);

                    ms.update_time_factor_state(best_value, tot_best_move_changes);
                }
                ms.tot_best_move_changes = tot_best_move_changes;
            } else {
                // ヘルパー: progress コールバック
                on_progress(worker.state.nodes, best_move_changes);
                if let Some(state) = helper_soft_stop.as_mut() {
                    state.on_iteration(worker, depth, best_move_changes, time_manager);
                }
            }

            // 詰みスコアが見つかっていたら早期終了
            // ponder中は stop/ponderhit を待つ必要があるためスキップ（USI仕様準拠）
            if effective_multi_pv == 1
                && depth > 1
                && !is_pondering_now
                && !worker.state.root_moves.is_empty()
            {
                let best_value = worker.state.root_moves[0].score;

                if proven_mate_depth_exceeded(best_value, depth) {
                    break;
                }
            }
        }
    }

    // 反復深化を抜けた補助スレッドは、これ以上止めるのを妨げないよう票を入れる。
    if helper_soft_stop.is_some() {
        time_manager.cast_soft_stop_vote();
    }

    // 反復深化が自然終了した場合も、終局分岐と同じ通知待機を通る。
    wait_for_search_release(worker.state.abort, limits, time_manager, main_state.as_deref());

    time_manager.publish_nodes(worker.state.nodes);
    if worker.state.abort && !completed_root_moves.is_empty() {
        // 中断した反復で根の先頭に完了した反復と別の手が残っていれば、その手・評価値・PV を返す。
        // 評価値は窓の外の下界・上界のこともあり、bound として呼出側へ渡す。
        // 先頭が同じ手なら、aspiration の再探索中に止まった bound と短い PV より完了した反復の値を返す。
        // 番兵の値、未完了の探索から来た負け評価、MultiPV の順位、再開に使う解析の完了結果、
        // 確定値だけを求める呼出側 (`return_completed_iteration`) は完了した反復の結果へ戻す。
        let head = &worker.state.root_moves[0];
        let keep_partial = limits.analysis.is_none()
            && !limits.return_completed_iteration
            && effective_multi_pv == 1
            && head.mv() != completed_root_moves[0].mv()
            && root_score_is_initialized(head.score)
            && !head.score.is_loss();
        if keep_partial {
            worker.state.best_move = worker.state.root_moves[0].mv();
        } else {
            worker.state.root_moves = completed_root_moves;
        }
    }

    effective_multi_pv
}

/// mainだけが終了通知を待つ。helperは待たずに呼出側へ戻る。
fn wait_for_search_release(
    aborted: bool,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
    main_state: Option<&MainThreadState<'_>>,
) {
    if let Some(ms) = main_state {
        while !aborted
            && !time_manager.stop_requested()
            && (time_manager.is_pondering() || limits.infinite)
        {
            if ms.ponderhit_flag.swap(false, Ordering::Relaxed) {
                time_manager.on_ponderhit();
            }
            thread::sleep(Duration::from_millis(1));
        }
        time_manager.trace_external_stop();
    }
}
/// 公開用 PV の合法な接頭列の長さ。元の局面と探索用 PV は変更しない。
fn legal_pv_prefix_len(root: &Position, pv: &[Move], rule: EnteringKingRule) -> usize {
    if pv.is_empty() {
        return 0;
    }
    let mut pos = root.clone();
    for (idx, &mv) in pv.iter().enumerate() {
        if mv.is_win() {
            return idx + usize::from(pos.declaration_win(rule) == Move::WIN);
        }
        // is_legal 単独には pseudo-legal 入力の前提があるため、全合法手と照合する。
        let mut legal = MoveList::new();
        generate_legal_all_with_pass(&pos, &mut legal);
        if !legal.as_slice().contains(&mv) {
            return idx;
        }
        if idx + 1 < pv.len() {
            let check = pos.gives_check(mv);
            pos.do_move(mv, check);
        }
    }
    pv.len()
}

/// 反復の途中で確定した先頭 `lines` 本の読み筋を途中経過として渡す。
#[cfg(feature = "search-updates")]
fn report_finished_pv_lines(
    worker: &SearchWorker,
    ms: &MainThreadState<'_>,
    time_manager: &mut TimeManagement,
    depth: Depth,
    lines: usize,
) {
    // SearchUpdate::Progress と同じ時刻・共有カウンタを基準にし、続けて届く値が逆戻りしないようにする。
    // 通知先があるとき、補助スレッドがあれば共有カウンタは必ず有効になっている。
    let time_ms = time_manager.wall_elapsed().max(0) as u64;
    time_manager.publish_nodes(worker.state.nodes);
    let total_nodes = time_manager.budget_nodes(worker.state.nodes);
    let nps = total_nodes.saturating_mul(1000).checked_div(time_ms).unwrap_or(0);
    let hashfull = ms.tt.hashfull(3) as u32;
    for (idx, root_move) in worker.state.root_moves.iter().take(lines).enumerate() {
        if !root_score_is_initialized(root_move.score) {
            continue;
        }
        let info = SearchInfo {
            depth,
            sel_depth: root_move.sel_depth,
            score: root_move.score,
            bound: root_move.score_bound(),
            nodes: total_nodes,
            time_ms,
            nps,
            hashfull,
            pv: root_move.pv.clone(),
            multi_pv: idx + 1,
        };
        time_manager.report_pv_line(worker.state.nodes, &info);
    }
}

fn root_score_is_initialized(score: Value) -> bool {
    let raw = score.raw();
    -Value::INFINITE.raw() < raw && raw < Value::INFINITE.raw()
}

// search_helper_impl is a thin wrapper that calls iterative_deepening with main_state=None.
// Only compiled for Native and Wasm with wasm-threads (single-threaded Wasm doesn't use helper threads).
#[cfg(any(not(target_arch = "wasm32"), feature = "wasm-threads"))]
fn search_helper_impl<F>(
    worker: &mut SearchWorker,
    pos: &mut Position,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
    max_depth: Depth,
    skill_enabled: bool,
    increase_depth_shared: &AtomicBool,
    mut on_depth_complete: F,
) -> usize
where
    F: FnMut(u64, f64),
{
    // 恒久修正評価のため、go depth を含め helper からのTT書き込みを有効にする。
    worker.allow_tt_write = true;

    let mut cumulative_changes = 0.0;
    let mut noop_info = |_info: &SearchInfo| {};
    let completed = iterative_deepening(
        worker,
        pos,
        limits,
        time_manager,
        max_depth,
        skill_enabled,
        increase_depth_shared,
        None,
        &mut noop_info,
        &mut |nodes, changes| {
            cumulative_changes += changes;
            on_depth_complete(nodes, cumulative_changes);
        },
    );
    on_depth_complete(worker.state.nodes, cumulative_changes + worker.state.best_move_changes);
    completed
}

// Native version: takes progress parameter for tracking helper thread statistics.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn search_helper(
    worker: &mut SearchWorker,
    pos: &mut Position,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
    max_depth: Depth,
    skill_enabled: bool,
    progress: Option<&SearchProgress>,
    increase_depth_shared: &AtomicBool,
) -> usize {
    search_helper_impl(
        worker,
        pos,
        limits,
        time_manager,
        max_depth,
        skill_enabled,
        increase_depth_shared,
        |nodes, bmc| {
            if let Some(p) = progress {
                p.update(nodes, bmc);
            }
        },
    )
}

// Wasm with wasm-threads: takes progress parameter for tracking helper thread statistics.
#[cfg(all(target_arch = "wasm32", feature = "wasm-threads"))]
pub(crate) fn search_helper(
    worker: &mut SearchWorker,
    pos: &mut Position,
    limits: &LimitsType,
    time_manager: &mut TimeManagement,
    max_depth: Depth,
    skill_enabled: bool,
    progress: Option<&super::thread::HelperProgress>,
    increase_depth_shared: &AtomicBool,
) -> usize {
    search_helper_impl(
        worker,
        pos,
        limits,
        time_manager,
        max_depth,
        skill_enabled,
        increase_depth_shared,
        |nodes, bmc| {
            if let Some(p) = progress {
                p.update(nodes, bmc);
            }
        },
    )
}

// Wasm without wasm-threads: search_helper is not needed because there are no helper threads.
// Single-threaded Wasm only uses the main thread search in search_with_callback().

// =============================================================================
// テスト
// =============================================================================

#[cfg(test)]
impl Search {
    /// テスト専用: ponderhit flag の現在値を読み取る。
    pub(crate) fn ponderhit_flag_for_test(&self) -> bool {
        self.ponderhit_flag.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_mate_is_off_with_default_threshold() {
        let base = SearchTuneParams::default().seek_mate_threshold_base;
        for depth in [1, 2, 16, 100, MAX_PLY] {
            for score in [
                -32002, -32001, -32000, -31000, 0, 31000, 32000, 32001, 32002,
            ] {
                assert!(!seek_mate_for(Value::new(score), depth, base));
            }
        }
    }

    #[test]
    fn seek_mate_threshold_falls_with_depth() {
        // 750 + 220000 / d²: d=10 で 2950、d=20 で 1300。
        assert!(!seek_mate_for(Value::new(2949), 10, 750));
        assert!(seek_mate_for(Value::new(-2950), 10, 750));
        assert!(!seek_mate_for(Value::new(1299), 20, 750));
        assert!(seek_mate_for(Value::new(1300), 20, 750));
        assert!(!seek_mate_for(-Value::INFINITE, 20, 750));
    }

    #[test]
    fn soft_stop_vote_is_only_used_with_helpers_and_time_control() {
        let mut timed = LimitsType::new();
        timed.time[Color::Black.index()] = 10_000;
        assert_eq!(soft_stop_voters(50, &timed, 3, false), Some(4));
        assert_eq!(soft_stop_voters(0, &timed, 3, false), None);
        assert_eq!(soft_stop_voters(50, &timed, 0, false), None);
        assert_eq!(soft_stop_voters(50, &timed, 3, true), None);
        for limits in [
            LimitsType {
                ponder: true,
                ..timed.clone()
            },
            LimitsType {
                rtime: 1_000,
                ..timed.clone()
            },
            LimitsType {
                depth: 5,
                ..timed.clone()
            },
            LimitsType {
                movetime: 1_000,
                ..timed.clone()
            },
        ] {
            assert_eq!(soft_stop_voters(50, &limits, 3, false), None);
        }
    }

    /// SearchWorkerは大きなスタック領域を使うため、テストは別スレッドで実行
    const STACK_SIZE: usize = 64 * 1024 * 1024; // 64MB

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn changing_helper_count_does_not_signal_stop() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new_with_eval_hash(1, 1);
                let stop = search.stop_flag();
                for count in [2, 3, 1] {
                    search.set_num_threads(count);
                    assert!(!stop.load(Ordering::SeqCst), "Threads={count} requested stop");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// main と helper は同じ表を参照し、共有表は倍率が変わるときだけ作り直す。
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn helpers_share_histories_with_main_worker() {
        use crate::types::{Color, Piece, Square};

        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new_with_eval_hash(1, 1);
                search.set_num_threads(2);
                let params = SearchTuneParams {
                    main_history_init: 512,
                    pawn_history_init: -7,
                    lmr_table_coeff: 3200,
                    ..SearchTuneParams::default()
                };
                search.set_search_tune_params(params);
                let reductions =
                    crate::search::alpha_beta::build_reductions(params.lmr_table_coeff);
                let check_worker = |worker: &mut SearchWorker| {
                    let history = worker.history.get_mut();
                    assert_eq!(
                        history.main_history.get(Color::Black, Move::NONE),
                        params.main_history_init as i16
                    );
                    assert_eq!(worker.reductions, reductions);
                    assert_eq!(
                        worker.shared_histories.pawn_history(0, Piece::B_PAWN, Square::SQ_55),
                        params.pawn_history_init as i16
                    );
                };
                for thread in search.thread_pool.helper_threads() {
                    thread.with_worker(check_worker);
                }
                search.set_num_threads(1);
                let mut pos = Position::new();
                pos.set_hirate();
                let limits = LimitsType {
                    depth: 1,
                    ..Default::default()
                };
                search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
                let mut previous = Arc::clone(&search.shared_histories);
                for (count, rebuilt) in [(3, true), (4, false), (2, true)] {
                    search.set_num_threads(count);
                    let shared = Arc::clone(&search.shared_histories);
                    assert_eq!(!Arc::ptr_eq(&previous, &shared), rebuilt, "Threads={count}");
                    previous = Arc::clone(&shared);
                    let main = search.worker.as_ref().unwrap();
                    assert!(Arc::ptr_eq(&main.shared_histories, &shared));
                    for thread in search.thread_pool.helper_threads() {
                        thread.with_worker(|worker| {
                            assert!(Arc::ptr_eq(&worker.shared_histories, &shared));
                            check_worker(worker);
                        });
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn changing_threads_after_search_resets_histories_to_current_params() {
        use crate::types::{Color, Piece, Square};

        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new_with_eval_hash(1, 1);
                search.set_num_threads(3);
                let mut pos = Position::new();
                pos.set_hirate();
                let limits = LimitsType {
                    depth: 2,
                    ..Default::default()
                };
                search.go(&mut pos, limits, None::<fn(&SearchInfo)>);

                let shared = Arc::clone(&search.shared_histories);
                shared.update_pawn_correction(0, Color::Black, 123);
                let params = SearchTuneParams {
                    pawn_history_init: -7,
                    main_history_init: 512,
                    ..SearchTuneParams::default()
                };
                search.set_search_tune_params(params);
                search.set_num_threads(4);

                let mut fresh = Search::new_with_eval_hash(1, 1);
                fresh.set_search_tune_params(params);
                fresh.set_num_threads(4);
                fresh.clear_for_new_game();

                let pawn_initial_value = |histories: &SharedHistories| {
                    histories.pawn_history(0, Piece::B_PAWN, Square::SQ_55)
                };
                assert!(Arc::ptr_eq(&shared, &search.shared_histories));
                assert_eq!(
                    pawn_initial_value(&shared),
                    pawn_initial_value(&fresh.shared_histories)
                );
                assert_eq!(
                    shared.pawn_correction(0, Color::Black),
                    fresh.shared_histories.pawn_correction(0, Color::Black)
                );

                let main_initial_value = |worker: &mut SearchWorker| {
                    worker.history.get_mut().main_history.get(Color::Black, Move::NONE)
                };
                let expected =
                    fresh.thread_pool.helper_threads()[0].with_worker(main_initial_value);
                let main = search.worker.as_mut().unwrap();
                assert!(Arc::ptr_eq(&main.shared_histories, &shared));
                assert_eq!(main_initial_value(main), expected);
                for thread in search.thread_pool.helper_threads() {
                    thread.with_worker(|worker| {
                        assert!(Arc::ptr_eq(&worker.shared_histories, &shared));
                        assert_eq!(main_initial_value(worker), expected);
                    });
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn tuned_history_matches_after_new_game() {
        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let params = SearchTuneParams {
                    main_history_init: 512,
                    capture_history_init: -123,
                    continuation_history_init: -1024,
                    pawn_history_init: -7,
                    low_ply_history_init: 256,
                    lmr_table_coeff: 3200,
                    ..SearchTuneParams::default()
                };
                let new_search = || {
                    let mut search = Search::new_with_eval_hash(1, 1);
                    search.set_search_tune_params(params);
                    search
                };
                let run = |search: &mut Search, pos: &mut Position| {
                    let limits = LimitsType {
                        nodes: 8_000,
                        ..Default::default()
                    };
                    let result = search.go(pos, limits, None::<fn(&SearchInfo)>);
                    (result.nodes, result.best_move, result.score)
                };

                let mut target = Position::new();
                target.set_hirate();
                let expected = {
                    let mut fresh = new_search();
                    fresh.clear_for_new_game();
                    run(&mut fresh, &mut target.clone())
                };

                let mut reused = new_search();
                let mut other = Position::new();
                other
                    .set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2")
                    .unwrap();
                run(&mut reused, &mut other);
                reused.clear_tt();
                reused.clear_eval_hash();
                reused.clear_for_new_game();
                assert_eq!(run(&mut reused, &mut target.clone()), expected);
                drop(reused);
                assert_eq!(run(&mut new_search(), &mut target), expected);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// reset_to_fresh_state の後と、usinewgame と同じ初期化の後の go は、前に何を探索していても
    /// 新しい Search と同じ木になる。
    #[test]
    fn reset_to_fresh_state_matches_new_search() {
        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let sfens = [
                    "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
                    "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
                    "lnsgkgsnl/1r5b1/pppppp1pp/6p2/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL b - 3",
                    "lnsgkg1nl/1r5s1/pppppp1pp/6p2/9/2P6/PP1PPPPPP/7R1/LNSGKGSNL b Bb 5",
                ];
                let run = |search: &mut Search, sfen: &str| {
                    let mut pos = Position::new();
                    pos.set_sfen(sfen).unwrap();
                    let limits = LimitsType {
                        depth: 7,
                        ..Default::default()
                    };
                    let result = search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
                    (result.nodes, result.best_move, result.score)
                };
                let mut reused = Search::new_with_eval_hash(1, 1);
                let mut new_game = Search::new_with_eval_hash(1, 1);
                for &i in &[3, 0, 2, 1, 3, 2] {
                    reused.reset_to_fresh_state();
                    new_game.clear_tt();
                    new_game.clear_eval_hash();
                    new_game.clear_for_new_game();
                    let fresh = run(&mut Search::new_with_eval_hash(1, 1), sfens[i]);
                    assert_eq!(run(&mut reused, sfens[i]), fresh, "{}", sfens[i]);
                    assert_eq!(run(&mut new_game, sfens[i]), fresh, "{}", sfens[i]);
                }
                assert_ne!(new_game.best_previous_score, Some(Value::INFINITE));
                new_game.clear_for_new_game();
                assert_eq!(new_game.best_previous_score, Some(Value::INFINITE));
                assert_eq!(new_game.previous_time_reduction, 0.85);
                // 浅い探索では漏れが結果に出にくいので、探索スタックが go ごとに新品に戻ることも
                // 直接見る（解析の再開だけは持ち越す）。
                let worker = reused.worker.as_mut().unwrap();
                worker.state.stack.iter_mut().for_each(|e| {
                    e.tt_pv = true;
                    e.ply = -1;
                    e.cont_history_ptr = std::ptr::NonNull::dangling();
                });
                let resume = LimitsType {
                    analysis: Some(crate::search::analysis::AnalysisRun::resumed_for_test()),
                    ..Default::default()
                };
                worker.prepare_search(&resume);
                assert!(worker.state.stack.iter().all(|e| e.tt_pv && e.ply == -1));
                worker.prepare_search(&LimitsType::default());
                let (sentinel, correction_sentinel) =
                    (worker.cont_history_sentinel, worker.cont_correction_sentinel);
                assert!(worker.state.stack.iter().enumerate().all(|(i, e)| {
                    !e.tt_pv
                        && e.ply == i as i32
                        && e.cont_history_ptr == sentinel
                        && e.cont_correction_ptr == correction_sentinel
                }));

                // helper を使った探索の後も、次の go は深さ上限まで進む。
                reused.set_num_threads(2);
                run(&mut reused, sfens[0]);
                reused.reset_to_fresh_state();
                let mut pos = Position::new();
                pos.set_sfen(sfens[0]).unwrap();
                let limits = LimitsType {
                    depth: 5,
                    ..Default::default()
                };
                assert_eq!(reused.go(&mut pos, limits, None::<fn(&SearchInfo)>).depth, 5);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// callback の panic で所有された Search が破棄されても helper を終了できる。
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn callback_panic_joins_search_helpers() {
        use std::io::{BufRead, BufReader};
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::process::{Command, Stdio};

        const CHILD_ENV: &str = "RSHOGI_TEST_CALLBACK_PANIC_CHILD";
        const CHILD_DONE: &str = "callback-panic-helpers-joined";
        if std::env::var_os(CHILD_ENV).is_none() {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "search::engine::tests::callback_panic_joins_search_helpers",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .env_remove("RSHOGI_DISABLE_HELPER_SEARCH")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let output = std::thread::spawn(move || {
                let mut completed = false;
                for line in BufReader::new(stdout).lines() {
                    completed |= line.unwrap().ends_with(CHILD_DONE);
                }
                completed
            });
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    let completed = output.join().unwrap();
                    assert!(status.success(), "callback panic child failed: {status}");
                    assert!(completed, "child did not complete the helper shutdown assertions");
                    return;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    output.join().unwrap();
                    panic!("callback panic left a helper running during Search destruction");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new_with_eval_hash(1, 1);
                search.set_num_threads(2);
                search.reset_flags();
                let stop = search.stop_flag();
                let tt = Arc::downgrade(&search.tt);
                let eval_hash = Arc::downgrade(&search.eval_hash);
                let progress = search.thread_pool.helper_threads()[0].progress_for_test();
                let helper_started = Arc::new(AtomicBool::new(false));
                let started = Arc::clone(&helper_started);
                let result = catch_unwind(AssertUnwindSafe(move || {
                    // closure 内で所有し、panic の unwind 中に Search を破棄する。
                    let mut search = search;
                    let mut pos = Position::new();
                    pos.set_hirate();
                    search.go(
                        &mut pos,
                        LimitsType {
                            infinite: true,
                            ..LimitsType::default()
                        },
                        Some(|_info: &SearchInfo| {
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while progress.nodes() == 0 {
                                assert!(
                                    Instant::now() < deadline,
                                    "helper did not begin searching"
                                );
                                std::thread::yield_now();
                            }
                            started.store(true, Ordering::SeqCst);
                            panic!("search info callback failure");
                        }),
                    );
                }));
                assert!(result.is_err(), "callback panic must propagate");
                assert!(helper_started.load(Ordering::SeqCst));
                assert!(stop.load(Ordering::SeqCst));
                assert!(tt.upgrade().is_none(), "helper retained its TT after Search was dropped");
                assert!(
                    eval_hash.upgrade().is_none(),
                    "helper retained its EvalHash after Search was dropped"
                );
            })
            .unwrap()
            .join()
            .unwrap();
        drop(guard);
        println!("{CHILD_DONE}");
    }

    #[test]
    fn terminal_roots_wait_after_initialization() {
        use std::sync::mpsc;
        let mate = "4k4/9/9/9/9/9/4r4/4g4/4K4 b - 1";
        let declaration = "KGG6/SS7/PPPPPP3/9/9/9/2pppppp1/1ss1gg1nl/4k2nl b 2R2B3p 1";
        for (sfen, expected) in [(mate, Move::NONE), (declaration, Move::WIN)] {
            for mode in 0..4 {
                let (ready_tx, ready_rx) = mpsc::channel();
                let (done_tx, done_rx) = mpsc::channel();
                let thread = std::thread::Builder::new()
                    .stack_size(STACK_SIZE)
                    .spawn(move || {
                        let mut search = Search::new_with_eval_hash(1, 1);
                        let mut pos = Position::new();
                        pos.set_sfen(sfen).unwrap();
                        if expected == Move::NONE {
                            assert!(pos.in_check());
                            assert!(
                                super::super::RootMoves::from_legal_moves(&pos, &[]).is_empty()
                            );
                        }
                        let mut limits = LimitsType::new();
                        limits.ponder = mode == 1 || mode == 2;
                        limits.infinite = mode == 3;
                        limits.set_start_time();
                        search.start_time = limits.start_time;
                        let mut tm = TimeManagement::new(
                            Arc::clone(&search.stop),
                            Arc::clone(&search.ponderhit_flag),
                        );
                        tm.init(&limits, pos.side_to_move(), pos.game_ply(), 256);
                        let mut worker = SearchWorker::new(
                            Arc::clone(&search.tt),
                            Arc::clone(&search.eval_hash),
                            256,
                            0,
                            SearchTuneParams::default(),
                        );
                        worker.entering_king_rule = EnteringKingRule::Point27;
                        worker.prepare_search(&limits);
                        search.worker = Some(worker);
                        // F01のinit resetより後に同期し、通知消失と終局待機を分離する。
                        ready_tx
                            .send((Arc::clone(&search.stop), Arc::clone(&search.ponderhit_flag)))
                            .unwrap();
                        search.search_with_callback(
                            &mut pos,
                            &limits,
                            &mut tm,
                            1,
                            |_info: &SearchInfo| {},
                            false,
                        );
                        done_tx.send(search.worker.as_ref().unwrap().state.best_move).unwrap();
                    })
                    .unwrap();
                let (stop, hit) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                if mode != 0 {
                    assert!(matches!(
                        done_rx.recv_timeout(Duration::from_millis(100)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ));
                    if mode == 1 {
                        hit.store(true, Ordering::Relaxed);
                    } else {
                        if mode == 3 {
                            hit.store(true, Ordering::Relaxed);
                            assert!(
                                matches!(
                                    done_rx.recv_timeout(Duration::from_millis(50)),
                                    Err(mpsc::RecvTimeoutError::Timeout)
                                ),
                                "infiniteはhitだけで終了しない"
                            );
                        }
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                let result = done_rx.recv_timeout(Duration::from_secs(2));
                stop.store(true, Ordering::Relaxed);
                thread.join().unwrap();
                assert_eq!(result.unwrap(), expected, "mode={mode}");
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn helper_publishes_cumulative_changes_through_search_end() {
        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                for stop_after_first in [false, true] {
                    let stop = Arc::new(AtomicBool::new(false));
                    let hit = Arc::new(AtomicBool::new(false));
                    let mut tm = TimeManagement::new(Arc::clone(&stop), hit);
                    let mut pos = Position::new();
                    pos.set_hirate();
                    let limits = LimitsType {
                        depth: 3,
                        ..Default::default()
                    };
                    tm.init(&limits, pos.side_to_move(), pos.game_ply(), 100000);
                    let mut worker = SearchWorker::new(
                        Arc::new(TranspositionTable::new(1)),
                        Arc::new(EvalHash::new(1)),
                        100000,
                        1,
                        SearchTuneParams::default(),
                    );
                    worker.prepare_search(&limits);
                    worker.state.best_move_changes = 3.0;
                    let mut publications = Vec::new();
                    let completed = search_helper_impl(
                        &mut worker,
                        &mut pos,
                        &limits,
                        &mut tm,
                        3,
                        false,
                        &AtomicBool::new(true),
                        |nodes, changes| {
                            publications.push((nodes, changes));
                            if stop_after_first {
                                stop.store(true, Ordering::Relaxed);
                            }
                        },
                    );
                    assert_eq!(publications.len(), worker.state.completed_depth as usize + 1);
                    assert_eq!(completed, 1);
                    assert!(publications[0].1 >= 3.0);
                    assert!(publications.windows(2).all(|p| p[0].1 <= p[1].1));
                    assert_eq!(publications.last().unwrap().0, worker.state.nodes);
                    let progress = SearchProgress::new();
                    for (nodes, cumulative) in &publications {
                        progress.update(*nodes, *cumulative);
                    }
                    assert_eq!(progress.best_move_changes(), publications.last().unwrap().1);
                    assert_eq!(progress.best_move_changes(), publications.last().unwrap().1);
                    assert_eq!(progress.take_best_move_changes(), publications.last().unwrap().1);
                    assert_eq!(progress.take_best_move_changes(), 0.0);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn clearing_helper_results_resets_unconsumed_progress() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new_with_eval_hash(1, 1);
                search.set_num_threads(2);
                let helper = &search.thread_pool.helper_threads()[0];
                let progress = helper.progress_for_test();
                progress.update(10, 4.0);
                assert_eq!(helper.take_best_move_changes(), 4.0);
                progress.update(20, 8.0);
                search.thread_pool.clear_helper_results();
                assert_eq!(helper.nodes(), 0);
                assert_eq!(helper.take_best_move_changes(), 0.0);
                progress.update(30, 2.0);
                assert_eq!(helper.take_best_move_changes(), 2.0);
                assert_eq!(helper.take_best_move_changes(), 0.0);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_aggregate_best_move_changes_empty() {
        let (sum, threads) = aggregate_best_move_changes(&[]);
        assert_eq!(sum, 0.0);
        assert_eq!(threads, 1);
    }

    #[test]
    fn test_aggregate_best_move_changes_multi() {
        let (sum, threads) = aggregate_best_move_changes(&[1.0, 2.0, 3.0]);
        assert!((sum - 6.0).abs() < 1e-9, "sum should be 6.0, got {sum}");
        assert_eq!(threads, 3);
    }

    #[test]
    fn test_best_thread_selection_requires_single_pv_without_fixed_depth_or_skill() {
        let mut limits = LimitsType::default();
        assert!(should_use_best_thread_selection(&limits, false));

        limits.depth = 8;
        assert!(
            !should_use_best_thread_selection(&limits, false),
            "go depth ではbest thread選抜を使わない"
        );

        limits.depth = 0;
        limits.multi_pv = 2;
        assert!(
            !should_use_best_thread_selection(&limits, false),
            "MultiPV>1 ではbest thread選抜を使わない"
        );

        limits.multi_pv = 1;
        assert!(
            !should_use_best_thread_selection(&limits, true),
            "Skill有効時はbest thread選抜を使わない"
        );
    }

    #[test]
    fn test_select_best_summary_index_prefers_move_vote_over_single_outlier() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_6i7h = Move::from_usi("6i7h").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::new(30),
                bound: Bound::Exact,
                completed_depth: 10,
                best_move: m_2g2f,
                pv_len: 4,
            },
            ThreadSummary {
                id: 1,
                score: Value::new(28),
                bound: Bound::Exact,
                completed_depth: 9,
                best_move: m_2g2f,
                pv_len: 4,
            },
            ThreadSummary {
                id: 2,
                score: Value::new(90),
                bound: Bound::Exact,
                completed_depth: 1,
                best_move: m_6i7h,
                pv_len: 4,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(summaries[idx].best_move, m_2g2f);
    }

    #[test]
    fn test_select_best_summary_index_prefers_shorter_win_line() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_7g7f = Move::from_usi("7g7f").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::mate_in(7),
                bound: Bound::Exact,
                completed_depth: 12,
                best_move: m_2g2f,
                pv_len: 4,
            },
            ThreadSummary {
                id: 1,
                score: Value::mate_in(5),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_7g7f,
                pv_len: 4,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(idx, 1, "勝ち筋同士ではより短手数の詰みを優先する");
    }

    #[test]
    fn test_select_best_summary_index_keeps_proven_win_over_bounded_shorter_win() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_7g7f = Move::from_usi("7g7f").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::mate_in(7),
                bound: Bound::Exact,
                completed_depth: 12,
                best_move: m_2g2f,
                pv_len: 4,
            },
            ThreadSummary {
                id: 1,
                score: Value::mate_in(5),
                bound: Bound::Upper,
                completed_depth: 8,
                best_move: m_7g7f,
                pv_len: 4,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(idx, 0);
    }

    #[test]
    fn test_select_best_summary_index_does_not_treat_bounded_win_as_proven() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_7g7f = Move::from_usi("7g7f").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::mate_in(5),
                bound: Bound::Upper,
                completed_depth: 12,
                best_move: m_2g2f,
                pv_len: 4,
            },
            ThreadSummary {
                id: 1,
                score: Value::mate_in(7),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_7g7f,
                pv_len: 4,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(idx, 1);
    }

    #[test]
    fn test_select_best_summary_index_rejects_single_helper_outlier_move() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_6i7h = Move::from_usi("6i7h").expect("valid move");
        let m_7g7f = Move::from_usi("7g7f").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::new(35),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_2g2f,
                pv_len: 6,
            },
            ThreadSummary {
                id: 1,
                score: Value::new(180),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_6i7h,
                pv_len: 6,
            },
            ThreadSummary {
                id: 2,
                score: Value::new(34),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_7g7f,
                pv_len: 6,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(idx, 0, "helper単独の外れ値手ではmain threadを優先する");
    }

    #[test]
    fn test_select_best_summary_index_allows_helper_when_supported_by_multiple_threads() {
        let m_2g2f = Move::from_usi("2g2f").expect("valid move");
        let m_6i7h = Move::from_usi("6i7h").expect("valid move");
        let summaries = vec![
            ThreadSummary {
                id: 0,
                score: Value::new(35),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_2g2f,
                pv_len: 6,
            },
            ThreadSummary {
                id: 1,
                score: Value::new(120),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_6i7h,
                pv_len: 6,
            },
            ThreadSummary {
                id: 2,
                score: Value::new(110),
                bound: Bound::Exact,
                completed_depth: 8,
                best_move: m_6i7h,
                pv_len: 6,
            },
        ];

        let idx = select_best_summary_index(&summaries);
        assert_eq!(summaries[idx].best_move, m_6i7h);
    }

    #[test]
    fn test_prepare_time_metrics_resets_iter_state() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new(16);
                search.best_previous_score = Some(Value::new(200));
                search.best_previous_average_score = Some(Value::new(123));
                search.last_game_ply = Some(5);
                search.iter_value = [Value::new(1), Value::new(2), Value::new(3), Value::new(4)];
                search.iter_idx = 2;
                search.last_best_move_depth = 5;
                search.tot_best_move_changes = 7.5;

                search.prepare_time_metrics(6);

                assert_eq!(search.best_previous_score, Some(Value::new(-200)));
                assert_eq!(search.best_previous_average_score, Some(Value::new(-123)));
                assert_eq!(search.iter_value, [Value::new(-200); 4]);
                assert_eq!(search.iter_idx, 0);
                assert_eq!(search.last_best_move_depth, 0);
                assert_eq!(search.tot_best_move_changes, 0.0);
                assert_eq!(search.last_game_ply, Some(6));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_prepare_time_metrics_seeds_zero_for_infinite() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new(16);
                search.best_previous_score = Some(Value::INFINITE);
                search.best_previous_average_score = Some(Value::INFINITE);

                search.prepare_time_metrics(1);

                assert_eq!(search.iter_value, [Value::ZERO; 4]);
                assert_eq!(search.iter_idx, 0);
                assert_eq!(search.best_previous_score, Some(Value::INFINITE));
                assert_eq!(search.best_previous_average_score, Some(Value::INFINITE));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_set_max_moves_to_draw_option() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new(16);
                search.set_max_moves_to_draw(512);
                assert_eq!(search.max_moves_to_draw(), 512);

                search.set_max_moves_to_draw(0);
                assert_eq!(search.max_moves_to_draw(), DEFAULT_MAX_MOVES_TO_DRAW);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_set_draw_value_options() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new(16);

                search.set_draw_value_black(123);
                search.set_draw_value_white(-456);
                assert_eq!(search.draw_value_black(), 123);
                assert_eq!(search.draw_value_white(), -456);

                search.set_draw_value_black(40000);
                search.set_draw_value_white(-40000);
                assert_eq!(search.draw_value_black(), 30000);
                assert_eq!(search.draw_value_white(), -30000);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_search_with_callback_last_info_matches_best_move() {
        // NNUE 未ロードでも探索できるよう material 評価を有効化 (guard が終了時に復元)
        let guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);

        // スタックサイズを増やした別スレッドで実行
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                let mut search = Search::new(16);
                let mut pos = Position::new();
                pos.set_hirate();

                let limits = LimitsType {
                    depth: 2,
                    ..Default::default()
                };

                let mut last_info_pv_head = Move::NONE;
                let result = search.go(
                    &mut pos,
                    limits,
                    Some(|info: &SearchInfo| {
                        if let Some(&mv) = info.pv.first() {
                            last_info_pv_head = mv;
                        }
                    }),
                );

                assert!(result.depth >= 1);
                assert_ne!(result.best_move, Move::NONE, "Should find a best move");
                assert_eq!(
                    last_info_pv_head, result.best_move,
                    "Last info PV head should match the returned best move"
                );
            })
            .unwrap()
            .join()
            .unwrap();

        drop(guard);
    }

    #[test]
    fn test_search_info_to_usi() {
        let info = SearchInfo {
            depth: 5,
            sel_depth: 7,
            score: Value::new(123),
            bound: Bound::Exact,
            nodes: 10000,
            time_ms: 500,
            nps: 20000,
            hashfull: 100,
            pv: vec![],
            multi_pv: 1,
        };

        let usi = info.to_usi_string();
        assert!(usi.contains("depth 5"));
        assert!(usi.contains("seldepth 7"));
        assert!(usi.contains("multipv 1"));
        // Value::new(123) → to_cp() = 100 * 123 / 90 = 136
        assert!(usi.contains("score cp 136"));
        assert!(usi.contains("nodes 10000"));
    }

    #[test]
    fn test_search_info_to_usi_formats_mate_score() {
        let info = SearchInfo {
            depth: 9,
            sel_depth: 9,
            score: Value::mate_in(5),
            bound: Bound::Exact,
            nodes: 42,
            time_ms: 10,
            nps: 4200,
            hashfull: 0,
            pv: vec![],
            multi_pv: 1,
        };

        let usi = info.to_usi_string();
        assert!(usi.contains("score mate 5"));
    }

    #[test]
    fn test_search_info_to_usi_formats_mated_score_with_negative_sign() {
        let info = SearchInfo {
            depth: 9,
            sel_depth: 9,
            score: Value::mated_in(4),
            bound: Bound::Exact,
            nodes: 42,
            time_ms: 10,
            nps: 4200,
            hashfull: 0,
            pv: vec![],
            multi_pv: 1,
        };

        let usi = info.to_usi_string();
        assert!(usi.contains("score mate -4"));
    }

    #[test]
    fn test_search_info_to_usi_marks_bound_after_score() {
        let mut info = SearchInfo {
            depth: 9,
            sel_depth: 9,
            score: Value::new(90),
            bound: Bound::Lower,
            nodes: 42,
            time_ms: 10,
            nps: 4200,
            hashfull: 0,
            pv: vec![],
            multi_pv: 1,
        };
        assert!(info.to_usi_string().contains("score cp 100 lowerbound nodes"));
        info.bound = Bound::Upper;
        assert!(info.to_usi_string().contains("score cp 100 upperbound nodes"));
    }

    #[test]
    fn root_score_is_initialized_rejects_infinite_sentinel() {
        assert!(!root_score_is_initialized(Value::new(-Value::INFINITE.raw())));
        assert!(!root_score_is_initialized(Value::INFINITE));
        assert!(root_score_is_initialized(Value::new(0)));
        assert!(root_score_is_initialized(Value::mate_in(1)));
        assert!(root_score_is_initialized(Value::mated_in(1)));
    }

    #[test]
    fn ponderhit_before_go_returns_bestmove_without_stop() {
        let guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        let mut search = Search::new_with_eval_hash(1, 1);
        search.reset_flags();
        let stop = search.stop_flag();
        let ponderhit = search.ponderhit_handle();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let search_barrier = Arc::clone(&barrier);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(move || {
                let mut pos = Position::new();
                pos.set_hirate();
                search_barrier.wait();
                let result = search.go(
                    &mut pos,
                    LimitsType {
                        ponder: true,
                        depth: 1,
                        ..LimitsType::default()
                    },
                    None::<fn(&SearchInfo)>,
                );
                tx.send((result.best_move, search.ponderhit_flag_for_test())).unwrap();
            })
            .unwrap();
        ponderhit.signal();
        barrier.wait();
        let result = rx.recv_timeout(Duration::from_secs(5));
        // 回帰時にも探索スレッドを残さず、stop による返却を成功扱いしない。
        if result.is_err() {
            stop.store(true, Ordering::SeqCst);
        }
        worker.join().unwrap();
        let (best_move, pending) = result.expect("ponderhit alone must release bestmove");
        assert_ne!(best_move, Move::NONE);
        assert!(!pending);
        drop(guard);
    }

    #[test]
    fn eval_hash_defaults_and_replacement_release_old_tables() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(|| {
                for mut search in [Search::new(1), Search::new_with_eval_hash(1, 1)] {
                    assert!(!search.eval_hash_large_pages);
                    assert!(!search.eval_hash.uses_large_pages());
                    assert!(!search.eval_hash.huge_page_hint_requested());
                    search.set_num_threads(2);
                    for large_pages in [true, false] {
                        let old = Arc::downgrade(&search.eval_hash);
                        search.set_eval_hash_large_pages(large_pages);
                        assert!(old.upgrade().is_none());
                        let old = Arc::downgrade(&search.eval_hash);
                        search.resize_eval_hash(1);
                        assert!(old.upgrade().is_none());
                        search.eval_hash.store(1, 42);
                        assert_eq!(search.eval_hash.probe(1), Some(42));
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn ponderhit_handle_signals_from_other_thread() {
        let search = Search::new_with_eval_hash(1, 1);
        let handle = search.ponderhit_handle();
        std::thread::spawn(move || handle.signal()).join().unwrap();
        assert!(search.ponderhit_flag_for_test());
    }

    #[test]
    fn ponderhit_handle_outlives_search_drop() {
        let handle = {
            let search = Search::new_with_eval_hash(1, 1);
            search.ponderhit_handle()
        };
        // Search drop 後でも panic しないことを確認する。
        // flag の状態は観測できないため、panic 不在のみが検査対象。
        handle.signal();
    }

    #[test]
    fn ponderhit_handle_cleared_by_reset_flags() {
        let search = Search::new_with_eval_hash(1, 1);
        let handle = search.ponderhit_handle();
        handle.signal();
        assert!(search.ponderhit_flag_for_test());
        search.reset_flags();
        assert!(!search.ponderhit_flag_for_test());
    }
}

#[cfg(test)]
#[path = "tests/public_pv.rs"]
mod public_pv_tests;

#[cfg(all(test, target_os = "linux", feature = "halfkx-arch"))]
#[path = "numa_search_tests.rs"]
mod numa_search_tests;
