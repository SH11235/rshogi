//! Policy/value Monte Carlo 木探索。

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rshogi_core::movegen::{MAX_MOVES, MoveList, generate_legal, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, EnteringKingRule, Move, RepetitionState};
use rshogi_dl::Evaluator;
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};

mod batch;
mod graph;
mod history;
mod mate;
#[cfg(feature = "leaf-mate-bench")]
#[doc(hidden)]
pub use mate::LeafMateBenchmark;
mod parallel;
pub use parallel::{SharedTreeMemory, SharedTreeMemoryStats};
mod turn_start;
mod view;
use mate::LeafMateSearch;
pub use mate::{
    RootMateSearch, mate_line_valid_for_game, mate_line_valid_until, short_mate_for_game,
};
pub use turn_start::TurnStart;
use view::{EdgeRef, NodeRef, View};
mod reuse;
pub use graph::TranspositionStats;
pub use history::History;

/// 現在の手番から見た、ルールまたは木全体から確定した結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Draw,
}

#[derive(Clone, Copy)]
struct Terminal {
    outcome: Option<Outcome>,
    declaration_move: Move,
    scope: TerminalScope,
    leaf_value_only: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TerminalScope {
    Position,
    GameRepetition,
    NonRoot,
}

/// 終局判定と詰み証明の採否を決める設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalRules {
    max_game_ply: i32,
    entering_king_rule: EnteringKingRule,
    hand_repetition: HandRepetitionMode,
    twofold_repetition: bool,
    history_window_repetition: bool,
}

fn position_outcome(
    rules: TerminalRules,
    pos: &Position,
    repetition: Option<Outcome>,
    no_moves: bool,
) -> (Option<Outcome>, Move) {
    let declaration_move = pos.declaration_win(rules.entering_king_rule);
    let outcome = repetition.or_else(|| {
        if declaration_move != Move::NONE {
            Some(Outcome::Win)
        } else if no_moves {
            Some(Outcome::Loss)
        } else if pos.game_ply() > rules.max_game_ply {
            Some(Outcome::Draw)
        } else {
            None
        }
    });
    (outcome, declaration_move)
}

fn terminal_outcome(
    rules: TerminalRules,
    pos: &Position,
    history: &History,
    depth: usize,
    no_moves: bool,
    interrupted: &impl Fn() -> bool,
) -> Result<Terminal, mate::Interrupted> {
    if interrupted() {
        return Err(mate::Interrupted);
    }
    if rules.history_window_repetition {
        if depth != 0 {
            let outcome = if pos.game_ply() > rules.max_game_ply {
                Some(Outcome::Draw)
            } else {
                history.history_window_repetition(pos)
            };
            if outcome.is_some() {
                return Ok(Terminal {
                    outcome,
                    declaration_move: Move::NONE,
                    scope: TerminalScope::NonRoot,
                    leaf_value_only: false,
                });
            }
        }
        let (outcome, declaration_move) = position_outcome(rules, pos, None, no_moves);
        return Ok(Terminal {
            outcome,
            declaration_move,
            scope: TerminalScope::Position,
            leaf_value_only: false,
        });
    }

    let repetition = history.outcome_until(interrupted)?;
    let (mut outcome, declaration_move) = position_outcome(rules, pos, repetition, no_moves);
    let mut scope = if repetition.is_some() {
        TerminalScope::GameRepetition
    } else {
        TerminalScope::Position
    };
    let mut leaf_value_only = false;
    if depth != 0 && outcome.is_none() {
        if rules.twofold_repetition {
            outcome = history.tree_repetition(depth);
        }
        if outcome.is_none() && rules.hand_repetition != HandRepetitionMode::Disabled {
            // repetition_state は距離を厳密な不等号で比較する。
            outcome = match pos.repetition_state(17) {
                RepetitionState::Superior => Some(Outcome::Win),
                RepetitionState::Inferior => Some(Outcome::Loss),
                _ => None,
            };
            leaf_value_only = rules.hand_repetition == HandRepetitionMode::LeafValue;
        }
        if outcome.is_some() {
            scope = TerminalScope::NonRoot;
        }
    }
    Ok(Terminal {
        outcome,
        declaration_move: if outcome == Some(Outcome::Win) {
            declaration_move
        } else {
            Move::NONE
        },
        scope,
        leaf_value_only,
    })
}

/// 引き分けの価値を選ぶ基準。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawValueMode {
    Fixed,
    Mover,
    Root,
}

/// 持駒の優劣を検出した葉の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandRepetitionMode {
    Disabled,
    LeafValue,
    Proven,
}

/// 未訪問手の価値の計算方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpuMode {
    /// 勝率 0.5。
    Fixed,
    /// 選択のたびに事前確率を累積する。
    Cumulative,
    /// 完了訪問がある辺の事前確率を合計する。
    Visited,
}

/// 訪問数に応じて探索係数に加える対数項。
#[derive(Debug, Clone, Copy)]
pub struct CpuctLog {
    /// 対数に掛ける係数（0〜100）。0 で無効。
    pub factor: f32,
    /// 訪問数を割る基準値（1〜1,000,000）。
    pub base: u32,
    /// 訪問数に 1 を足してから対数項を求めるか。
    pub add_one: bool,
}

impl Default for CpuctLog {
    fn default() -> Self {
        Self {
            factor: 0.0,
            base: 28288,
            add_one: false,
        }
    }
}

impl CpuctLog {
    fn coefficient(self, init: f32, visits: u64) -> f32 {
        if self.factor == 0.0 {
            return init;
        }
        let relative = (visits as f64 + f64::from(u8::from(self.add_one))) / f64::from(self.base);
        init + self.factor * relative.ln_1p() as f32
    }
}

/// 根の最終着手の選択方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BestMoveMode {
    /// 最多訪問手を選ぶ。
    Visits,
    /// 訪問数の条件を満たす候補から勝率最大の手を選ぶ。
    VisitGatedQ,
    /// 訪問数の下限を満たす候補から勝率の下側信頼限界が最大の手を選ぶ。
    LowerConfidenceBound,
}

/// 下側信頼限界の幅に使う標準偏差の取り方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LcbSpread {
    /// 勝率尺度で 0.25 の固定の標準偏差を `√(訪問数 + 1)` で割る。
    Fixed,
    /// 子の値の 2 乗和から標準誤差を出し、少数訪問では最大の分散の事前値を小さく混ぜる。
    Measured,
}

/// 探索前に固定する設定。
#[derive(Debug, Clone)]
pub struct Config {
    /// 共有木を探索するワーカー数。
    pub threads: usize,
    /// 共有木のワーカーが保持するバッチ数。1 なら推論結果を反映してから次を集める。
    pub worker_batches: usize,
    /// 根の子に割り当てる強制訪問数の係数。0 で無効。
    pub root_forced_visits_coeff: f64,
    /// 根の候補の事前確率を持ち上げる確率（千分率）。
    pub root_prior_boost_permille: u16,
    /// 根の事前確率に混ぜる Dirichlet 雑音の割合。
    pub root_dirichlet_weight: f64,
    /// 根の合法手に配分する Dirichlet 分布の総集中度。
    pub root_dirichlet_total_concentration: f64,
    /// 抽選する最終手数。0 で無効
    pub random_ply: u32,
    /// 訪問数の重みに使う温度（千分率）
    pub random_temperature: u32,
    /// 2 手ごとの温度の減少量（千分率、温度の下限は 0.1）
    pub random_temperature_drop: u32,
    /// 先頭の手から許容する勝率差（千分率）
    pub random_cutoff: u32,
    /// 2 手ごとの許容差の減少量（千分率、許容差の下限は 0）
    pub random_cutoff_drop: u32,
    /// 子の勝敗の上下限を反転して親へ伝え、上下限が一致した局面を確定する。Mover では内部の引き分けを確定しない
    pub outcome_bounds: bool,
    /// 結果が確定した節点と祖先で、過去の訪問の価値を確定値に補正する
    pub correct_proven_values: bool,
    /// 勝ち確定手は短い順、負け確定手は長い順で優先する
    pub prefer_mate_distance: bool,
    /// 根の最終着手の選択方式。
    pub best_move_mode: BestMoveMode,
    /// 通常時の必要訪問割合の指数
    pub best_q_exponent: u32,
    /// 通常時の必要訪問割合の下限（千分率）
    pub best_q_floor_milli: u32,
    /// 少数訪問時の指数
    pub best_q_strict_exponent: u32,
    /// 少数訪問時の割合の下限（千分率）
    pub best_q_strict_floor_milli: u32,
    /// 根の訪問数がこの値未満なら少数訪問用の条件を使う
    pub best_q_strict_below_visits: u32,
    /// 下側信頼限界の幅の取り方
    pub best_lcb_spread: LcbSpread,
    /// 下側信頼限界の幅に掛ける標準偏差の倍数（千分率）
    pub best_lcb_stdevs_milli: u32,
    /// 下側信頼限界で比べる候補に要る、最多訪問手に対する訪問数の割合（千分率）
    pub best_lcb_min_visits_milli: u32,
    /// 読み筋の 2 手目以降も下側信頼限界でたどる
    pub best_lcb_in_variation: bool,
    /// 根の手の訪問数に残り訪問の上限を足しても、最多訪問手の訪問数のこの割合（千分率）に
    /// 届かない手を選ばない。0 で無効
    pub futile_visits_threshold_milli: u32,
    /// 探索で歩・香・角・飛の不成もすべて生成するか。
    pub generate_all_legal_moves: bool,
    /// 評価待ちの予約を勝率の分母に含めるか。
    pub virtual_loss: bool,
    /// 評価待ちの葉に到達した試行を破棄し、仮訪問はバッチ完了まで残す。
    pub discard_pending_leaf_collisions: bool,
    /// batch 収集中にキャッシュが命中した経路を即時反映する。
    pub immediate_cache_hits: bool,
    /// batch 収集中に終局・確定値・深さ上限の経路を即時反映する。
    pub immediate_known_leaves: bool,
    /// 引き分けの価値の方式。
    pub draw_value_mode: DrawValueMode,
    /// 着手した側の引き分けの価値（先手、後手の順）。
    pub mover_draw_values: [f32; 2],
    /// 根の手番から見た引き分けの価値（先手、後手の順）。
    pub root_draw_values: [f32; 2],
    /// 同一盤面で持駒に優劣がある葉の扱い。
    pub hand_repetition: HandRepetitionMode,
    /// 木の中で同一局面が再出現したときに確定するか。
    pub twofold_repetition: bool,
    /// 非根の葉で対局履歴を含む4〜16手前を2手刻みで調べ、最初の反復・持駒の優劣を採用する。
    pub history_window_repetition: bool,
    /// PUCT の事前確率に掛ける係数。
    pub cpuct: f32,
    /// 未訪問手の価値の方式。
    pub fpu_mode: FpuMode,
    /// 節点の統計にはその節点から着手した結果を数え、FPU・Q の平均には仮訪問を含める。
    pub outgoing_visit_stats: bool,
    /// 内部節点の FPU 引き下げ係数（0〜1）。
    pub fpu_reduction: f32,
    /// 根の FPU 引き下げ係数（0〜1）。
    pub root_fpu_reduction: f32,
    /// 探索係数の対数項。
    pub cpuct_log: CpuctLog,
    /// 根専用の探索係数を使うか。
    pub root_has_own_cpuct: bool,
    /// 根専用の初期係数（0.001〜100）。
    pub root_cpuct: f32,
    /// 根専用の対数項。
    pub root_cpuct_log: CpuctLog,
    /// 標準偏差による探索係数の補正割合（0〜1）。
    pub stdev_scale: f32,
    /// 勝率尺度での標準偏差の事前値（0.001〜1）。
    pub stdev_prior: f32,
    /// 分散の事前値に与える訪問重み（0.001〜100）。
    pub stdev_prior_weight: f32,
    /// 合法手の softmax temperature。
    pub temperature: f32,
    /// 子を選択候補に加える時機を、事前確率に比例する席の配分で決める。
    /// 配分が次の手に席を回した訪問ではその手へ降り、それ以外は候補に加えた手だけで PUCT を比べる。
    pub staged_expansion: bool,
    /// 根の事前確率を `prior^(w + (1 - w) / T)` にする温度 T（w は根の勝率）。1 で無効。
    /// `staged_expansion` では席の配分の重みにだけ使い、それ以外では正規化し直して PUCT に使う。
    pub root_expansion_temperature: f32,
    /// 木の上限 MiB。0 は直列で 4096 MiB、共有で取得できるメモリ上限の半分。
    pub tree_memory_mb: usize,
    /// 持ち越す節点数の上限。0 では節点数による制限を追加しない。
    pub reuse_subtree_max_nodes: usize,
    /// 履歴に沿う部分木の再利用を優先し、千日手の印だけでは拒まない。直列では arena の全容量を使う。
    pub move_path_subtree_reuse: bool,
    /// 同期推論へまとめる葉の上限。1 は従来の scalar 探索。
    pub batch_size: usize,
    /// 穴埋めを除く推論 1 回の行数上限。先読みを含む。0 で無効。
    pub max_batch_rows: usize,
    /// 木のノード数に対する収集幅の上限（百分率、0 で無効）。
    pub batch_tree_percent: u8,
    /// 各 batch で先読みに取っておく行数。0 で無効。
    /// 葉はこの行数を除いた幅まで集め、空いた行を選択の点数が高い未評価の局面で埋める。
    /// 先読みの結果は NN キャッシュにだけ書き、木の訪問・統計は変えない。共有木でだけ使える。
    pub prefetch_rows: usize,
    /// 一回の simulation の最大深さ。
    pub max_depth: usize,
    /// 開始局面以前を含む総手数の引き分け上限。
    pub max_game_ply: i32,
    /// 未展開の葉で使う df-pn のノード数上限。0 で無効。
    pub leaf_dfpn_nodes_limit: u32,
    /// 根以外の未展開の葉で調べる詰みの手数上限。0 で無効、ほかは 1・3・5。
    pub leaf_mate_plies: u8,
    /// 根から訪問数最大の手をたどり、未調査の局面を別スレッドの df-pn で調べるスレッド数。0 で無効。
    pub pv_mate_threads: usize,
    /// 読み筋上の局面 1 つあたりの df-pn のノード数上限。
    pub pv_mate_nodes: u64,
    /// 根の子を訪問数の多い順に別スレッドの df-pn で調べるスレッド数。0 で無効。
    pub root_child_mate_threads: usize,
    /// 根の子 1 つあたりの df-pn のノード数上限。
    pub root_child_mate_nodes: u64,
    /// 入玉宣言のルール。
    pub entering_king_rule: EnteringKingRule,
    /// 手順前後で同じ局面になる子を 1 つの節点にまとめ、節点の価値を辺の訪問数で重み付けした子の価値から
    /// 計算し直す。直列の木だけで使える。
    pub graph_search: bool,
    /// 新しく作る子の局面が既に木にある割合と、その部分木を通った訪問の割合を数える。探索は変えない。
    pub transposition_stats: bool,
}

impl Config {
    /// 並列探索で利用できる設定の組み合わせを検証する。
    pub fn validate_threads(&self) -> Result<()> {
        ensure!((1..=8).contains(&self.threads), "UCT_Threads must be 1..=8");
        ensure!((1..=2).contains(&self.worker_batches), "WorkerBatches must be 1..=2");
        if self.max_batch_rows != 0 {
            ensure!(self.batch_size > 1, "MaxBatchRows requires DNN_Batch_Size > 1");
            ensure!(
                self.max_batch_rows <= self.batch_size,
                "MaxBatchRows must not exceed DNN_Batch_Size"
            );
            ensure!(
                self.prefetch_rows < self.max_batch_rows,
                "PrefetchRows must be less than MaxBatchRows"
            );
        }
        if self.prefetch_rows > 0 {
            ensure!(self.threads > 1, "PrefetchRows requires UCT_Threads > 1");
            // 先読みは候補を選択済みの範囲に絞る席の配分を再現しない。
            ensure!(!self.staged_expansion, "PrefetchRows is incompatible with StagedExpansion");
            ensure!(
                self.prefetch_rows < self.batch_size,
                "PrefetchRows must be less than DNN_Batch_Size"
            );
        }
        if self.threads > 1 {
            ensure!(self.batch_size > 1, "UCT_Threads > 1 requires DNN_Batch_Size > 1");
            ensure!(
                !self.correct_proven_values,
                "UCT_Threads > 1 is incompatible with CorrectProvenValues"
            );
            ensure!(
                self.root_forced_visits_coeff == 0.0
                    && self.root_prior_boost_permille == 0
                    && self.root_dirichlet_weight == 0.0,
                "UCT_Threads > 1 is incompatible with root training exploration"
            );
        }
        Ok(())
    }

    /// 終局判定と詰み証明で共通に使うルールを取り出す。
    pub fn terminal_rules(&self) -> TerminalRules {
        TerminalRules {
            max_game_ply: self.max_game_ply,
            entering_king_rule: self.entering_king_rule,
            hand_repetition: self.hand_repetition,
            twofold_repetition: self.twofold_repetition,
            history_window_repetition: self.history_window_repetition,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            threads: 1,
            worker_batches: 2,
            root_forced_visits_coeff: 0.0,
            root_prior_boost_permille: 0,
            root_dirichlet_weight: 0.0,
            root_dirichlet_total_concentration: 10.83,
            random_ply: 0,
            random_temperature: 10000,
            random_temperature_drop: 1000,
            random_cutoff: 15,
            random_cutoff_drop: 0,
            outcome_bounds: false,
            correct_proven_values: false,
            prefer_mate_distance: false,
            best_move_mode: BestMoveMode::Visits,
            best_q_exponent: 40,
            best_q_floor_milli: 180,
            best_q_strict_exponent: 25,
            best_q_strict_floor_milli: 325,
            best_q_strict_below_visits: 100,
            best_lcb_spread: LcbSpread::Fixed,
            best_lcb_stdevs_milli: 1960,
            best_lcb_min_visits_milli: 150,
            best_lcb_in_variation: false,
            futile_visits_threshold_milli: 0,
            draw_value_mode: DrawValueMode::Fixed,
            generate_all_legal_moves: true,
            virtual_loss: false,
            discard_pending_leaf_collisions: false,
            batch_tree_percent: 0,
            prefetch_rows: 0,
            immediate_cache_hits: false,
            immediate_known_leaves: false,
            mover_draw_values: [0.5; 2],
            root_draw_values: [0.5; 2],
            hand_repetition: HandRepetitionMode::Disabled,
            twofold_repetition: false,
            history_window_repetition: false,
            cpuct: 1.5,
            fpu_mode: FpuMode::Fixed,
            outgoing_visit_stats: false,
            fpu_reduction: 0.27,
            root_fpu_reduction: 0.0,
            cpuct_log: CpuctLog::default(),
            root_has_own_cpuct: false,
            root_cpuct: 1.5,
            root_cpuct_log: CpuctLog::default(),
            stdev_scale: 0.0,
            stdev_prior: 0.2,
            stdev_prior_weight: 2.0,
            temperature: 1.0,
            staged_expansion: false,
            root_expansion_temperature: 1.0,
            tree_memory_mb: 16,
            reuse_subtree_max_nodes: 0,
            move_path_subtree_reuse: false,
            batch_size: 1,
            max_batch_rows: 0,
            max_depth: 128,
            max_game_ply: 512,
            leaf_dfpn_nodes_limit: 0,
            leaf_mate_plies: 0,
            pv_mate_threads: 0,
            pv_mate_nodes: 500_000,
            root_child_mate_threads: 0,
            root_child_mate_nodes: 20_000,
            entering_king_rule: EnteringKingRule::Point27,
            graph_search: false,
            transposition_stats: false,
        }
    }
}

/// 完了した simulation の上限と、探索開始後の時間上限。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 今回完了する simulation の最大回数。0 は推論せず現在の根から応手を返す。
    pub visits: u64,
    /// 探索開始から通常停止までの予算。実行中の推論は中断しない。
    pub time: Option<Duration>,
}

/// 対局時計を伴う探索の訪問数と時間配分。
#[derive(Debug, Clone, Copy)]
pub struct ClockLimits {
    /// 訪問数と通常予算。
    pub limits: Limits,
    /// 対局時計による時間配分。
    pub clock: Option<ClockBudget>,
}

/// 根の分布を比較する時計探索の設定。
#[derive(Debug, Clone, Copy)]
pub struct DistributionClock {
    /// 判定間の完了訪問数。
    pub interval: u64,
    /// 1 訪問当たりの KL 増分の下限。0 で無効。
    pub min_gain: f64,
    /// 方策と訪問分布の KL で通常予算を伸縮する。
    pub scale_time: bool,
}

impl Default for DistributionClock {
    fn default() -> Self {
        Self {
            interval: 100,
            min_gain: 0.0,
            scale_time: false,
        }
    }
}

struct DistributionSample {
    visits: [u64; MAX_MOVES],
    total: u64,
    extended: bool,
}

impl DistributionSample {
    fn update(
        &mut self,
        budget: &mut ClockLimits,
        clock: ClockBudget,
        edges: &[Edge],
        elapsed: Duration,
    ) -> bool {
        let settings = clock.distribution;
        let total: u64 = edges.iter().map(|edge| edge.visits).sum();
        let delta = total - self.total;
        if delta < settings.interval.max(1) {
            return false;
        }
        let mut gain = 0.0;
        let mut policy_kl = 0.0;
        for (previous, edge) in self.visits.iter_mut().zip(edges) {
            let prob = edge.visits as f64 / total as f64;
            if settings.min_gain > 0.0 && *previous > 0 {
                let old = *previous as f64 / self.total as f64;
                gain += old * (old / prob).ln();
            }
            if settings.scale_time && prob > 0.0 {
                policy_kl += prob * (prob / f64::from(edge.prior)).ln();
            }
            *previous = edge.visits;
        }
        let stop = self.total > 0
            && elapsed >= clock.minimum
            && gain / (delta as f64) < settings.min_gain
            && settings.min_gain > 0.0;
        self.total = total;
        if settings.scale_time && !self.extended {
            let factor = (4.0 * policy_kl).clamp(0.5, 4.0);
            budget.limits.time = Some(
                Duration::try_from_secs_f64(clock.base_time.as_secs_f64() * factor)
                    .unwrap_or(Duration::MAX)
                    .clamp(clock.minimum, clock.maximum.min(clock.deadline)),
            );
        }
        stop
    }
}

/// 各時間は探索開始からの経過時間で表す。
#[derive(Debug, Clone, Copy)]
pub struct ClockBudget {
    /// 実績補正前の通常予算。方策 KL の倍率の基準。
    pub base_time: Duration,
    /// 秒読みを除いた手番の残り持ち時間。
    pub remaining: Duration,
    /// 訪問差で打ち切れる最小時間。
    pub minimum: Duration,
    /// 配分式が許す最大時間。
    pub maximum: Duration,
    /// 残り時計から通信の余裕を引いた絶対期限。
    pub deadline: Duration,
    /// 完了訪問の差から早期終了を判定する。
    pub early_stop: bool,
    /// 首位と次点の読み筋が合流したら三番手と比較する。
    pub compare_converging_lines: bool,
    /// 残り訪問の見積もりを他の手がすべて得ても、下側信頼限界による根の着手が変わらなければ終了する。
    pub lcb_early_stop: bool,
    /// 訪問分布による停止・通常予算の補正。
    pub distribution: DistributionClock,
    /// 僅差なら一度だけ通常予算を延長できる。
    pub extend: bool,
}

impl ClockBudget {
    fn can_extend(self, time: Duration) -> bool {
        self.extend && time > self.minimum && self.remaining > time.saturating_mul(2)
    }
}

impl From<Limits> for ClockLimits {
    fn from(limits: Limits) -> Self {
        Self {
            limits,
            clock: None,
        }
    }
}

/// `search_time` で `visits` 回だった速さのまま `left` の時間に完了できる訪問数（切り上げ）。
fn projected_visits(visits: u64, left: Duration, search_time: Duration) -> u64 {
    (visits as f64 * left.as_secs_f64() / search_time.as_secs_f64()).ceil() as u64
}

/// 根の手が残り訪問 `left` をすべて得ても、最多訪問数 `max_visits` の割合に届かないか。
fn futile_visits(visits: u64, max_visits: u64, left: u64, threshold_milli: u32) -> bool {
    u128::from(visits.saturating_add(left)) * 1000
        < u128::from(threshold_milli) * u128::from(max_visits)
}

fn search_elapsed(start: Instant) -> Duration {
    #[cfg(test)]
    if let Some(elapsed) = tests::ELAPSED.get() {
        return elapsed;
    }
    start.elapsed()
}

impl ClockLimits {
    fn polling_limit(&self) -> Option<Duration> {
        let time = self.limits.time?;
        Some(match self.clock {
            Some(clock) => {
                let budget = if clock.can_extend(time) {
                    time.saturating_mul(2)
                } else {
                    time
                };
                budget.min(clock.maximum).min(clock.deadline)
            }
            None => time,
        })
    }

    fn expired(&mut self, search: &mut Search, position: &mut Position, start: Instant) -> bool {
        let Some(clock) = self.clock else {
            let Some(time) = self.limits.time else {
                return false;
            };
            let elapsed = search_elapsed(start);
            search.update_futile_time_visits(self, elapsed);
            return elapsed >= time;
        };
        let root = &search.nodes[0];
        let edges = &search.edges[root.first_edge..root.first_edge + root.edge_count];
        let elapsed = search_elapsed(start);

        if elapsed >= clock.deadline.min(clock.maximum) {
            return true;
        }
        if let Some(sample) = &mut search.distribution_sample
            && root
                .visits
                .saturating_sub(u64::from(!search.config.outgoing_visit_stats))
                .saturating_sub(sample.total)
                >= clock.distribution.interval.max(1)
            && sample.update(self, clock, edges, elapsed)
        {
            return true;
        }
        let work = (
            root.visits - search.inherited_visits,
            elapsed.saturating_sub(search.search_delay),
        );
        let expired = self.clock_expired_ranked(
            elapsed,
            edges,
            |_, edge| edge.outcome_rank(&search.nodes),
            (search.inherited_visits > 0 || !search.search_delay.is_zero()).then_some(work),
            |a, b| search.lines_converge(position, root.first_edge + a, root.first_edge + b),
            |left| search.view().lcb_choice_settled(left),
        );
        search.update_futile_time_visits(self, elapsed);
        if clock.extend
            && self.clock.is_some_and(|c| !c.extend)
            && let Some(sample) = &mut search.distribution_sample
        {
            sample.extended = true;
        }
        expired
    }

    #[cfg(test)]
    fn clock_expired(
        &mut self,
        elapsed: Duration,
        edges: &[Edge],
        nodes: &[Node],
        work: Option<(u64, Duration)>,
        converge: impl FnOnce(usize, usize) -> bool,
    ) -> bool {
        self.clock_expired_ranked(
            elapsed,
            edges,
            |_, edge| edge.outcome_rank(nodes),
            work,
            converge,
            |_| false,
        )
    }

    /// 延長を含めて届き得る予算の残りで完了できる訪問数を、これまでの訪問の速さから見積もる。
    /// 通常予算の 1/10 までは速さが定まらないので上限を設けない。
    fn visits_left_by_time(
        &self,
        elapsed: Duration,
        (visits, search_time): (u64, Duration),
    ) -> u64 {
        let (Some(time), Some(limit)) = (self.limits.time, self.polling_limit()) else {
            return u64::MAX;
        };
        if elapsed < time / 10 || visits == 0 || search_time.is_zero() {
            return u64::MAX;
        }
        projected_visits(visits, limit.saturating_sub(elapsed), search_time)
    }

    fn clock_expired_ranked(
        &mut self,
        elapsed: Duration,
        edges: &[Edge],
        rank: impl Fn(usize, &Edge) -> u8,
        work: Option<(u64, Duration)>,
        converge: impl FnOnce(usize, usize) -> bool,
        lcb_settled: impl FnOnce(u64) -> bool,
    ) -> bool {
        let Some(time) = self.limits.time else {
            return false;
        };
        let Some(clock) = self.clock else {
            return elapsed >= time;
        };
        let cap = clock.maximum.min(clock.deadline);
        if elapsed >= cap {
            return true;
        }
        let due = elapsed >= time;
        if clock.lcb_early_stop
            && !due
            && elapsed >= clock.minimum
            && (edges.len() == 1 || elapsed >= time / 10)
        {
            if edges.len() == 1 {
                return true;
            }
            let (visits, search_time) =
                work.unwrap_or_else(|| (edges.iter().map(|edge| edge.visits).sum(), elapsed));
            if visits > 0
                && !search_time.is_zero()
                && lcb_settled(projected_visits(visits, time - elapsed, search_time))
            {
                return true;
            }
        }
        let check_lead = clock.early_stop
            && elapsed >= clock.minimum
            && (edges.len() == 1 || elapsed >= time / 10);
        if !(due && clock.can_extend(time) || check_lead) {
            return due;
        }
        if edges.len() == 1 {
            return true;
        }
        let mut leaders: [Option<usize>; 3] = [None; 3];
        let mut best_rank = 0;
        let mut visits = 0;
        for (i, edge) in edges.iter().enumerate() {
            visits += edge.visits;
            let rank = rank(i, edge);
            if rank < best_rank {
                continue;
            }
            if rank > best_rank {
                best_rank = rank;
                leaders = [None; 3];
            }
            if let Some(slot) = leaders.iter().position(|entry| {
                entry.is_none_or(|j| (edge.visits, edge.prior) > (edges[j].visits, edges[j].prior))
            }) {
                leaders[slot..].rotate_right(1);
                leaders[slot] = Some(i);
            }
        }
        let [Some(first), second, third] = leaders else {
            return due;
        };
        let Some(mut second) = second else {
            return true;
        };
        if clock.compare_converging_lines
            && check_lead
            && let Some(third) = third
            && edges[second].visits > 0
            && elapsed >= time / 8
            && converge(first, second)
        {
            second = third;
        }
        let first = &edges[first];
        let second = &edges[second];
        let (visits, search_time) = work.unwrap_or((visits, elapsed));
        if !due
            && (search_time.is_zero()
                || (first.visits - second.visits) as f64 * search_time.as_secs_f64()
                    <= visits as f64 * (time - elapsed).as_secs_f64())
        {
            return false;
        }
        if clock.can_extend(time)
            && second.visits > 0
            && (first.visits as f64 / (second.visits as f64) < 1.5
                || first.value_sum / (first.visits as f64)
                    < second.value_sum / (second.visits as f64))
        {
            let extended = time.saturating_mul(2).min(cap);
            self.limits.time = Some(extended);
            self.clock = Some(ClockBudget {
                extend: false,
                ..clock
            });
            return elapsed >= extended;
        }
        true
    }
}

/// 完了した推論 batch の各区間の累計。
#[cfg(feature = "inference-diagnostics")]
#[derive(Clone, Copy, Debug, Default)]
pub struct ParallelBatchTimings {
    /// 反映まで計測できた batch 数。
    pub batches: u64,
    /// 推論に渡した行数。
    pub rows: u64,
    /// 収集開始から投入まで。
    pub collect: Duration,
    /// 投入から推論担当の受信まで。
    pub queue: Duration,
    /// 受信から推論完了まで。
    pub inference: Duration,
    /// 推論完了から木への反映完了まで。
    pub apply: Duration,
}

#[cfg(feature = "inference-diagnostics")]
impl std::ops::AddAssign for ParallelBatchTimings {
    fn add_assign(&mut self, other: Self) {
        self.batches += other.batches;
        self.rows += other.rows;
        self.collect += other.collect;
        self.queue += other.queue;
        self.inference += other.inference;
        self.apply += other.apply;
    }
}

/// 共有木探索の診断値。
#[derive(Clone, Copy, Debug, Default)]
pub struct ParallelStats {
    /// 評価権を取得済みの葉に到達した回数。
    pub collisions: u64,
    /// 節点ロックの取得が待たされた回数。
    pub lock_waits: u64,
    /// 全探索ワーカーの節点ロック待ち時間の合計。
    pub lock_wait: Duration,
    /// 推論への投入を待った時間の合計。`WorkerBatches=1` では空きスロットの取得待ちと投入前のキャッシュ記録。
    pub queue_delay: Duration,
    /// 推論完了から回収するまでの時間の合計。
    pub completion_delay: Duration,
    /// 推論スロットに送ったバッチ数（担当経由とワーカーの直接投入の合計）。
    pub batches: u64,
    /// 推論を必要とする未反映の葉の最大数。計測無効時は 0。
    pub max_pending_leaves: u64,
    /// 推論に加えた先読みの行数。
    pub prefetched_rows: u64,
    /// 収集から反映までの計測値。
    #[cfg(feature = "inference-diagnostics")]
    pub batch_timings: ParallelBatchTimings,
}

/// 根の候補手の完了訪問に基づく統計。
#[derive(Clone, Copy, Debug)]
pub struct RootMoveStats {
    /// 根の着手。
    pub mv: Move,
    /// 完了訪問数。
    pub visits: u64,
    /// 方策の事前確率。
    pub prior: f32,
    /// 今回の探索で追加した訪問数。
    pub new_visits: u64,
    /// 根の手番視点の勝率。勝敗確定時は 1 または 0、その他は訪問の平均（未訪問なら None）。
    pub value: Option<f32>,
}

/// 一回の探索の結果。depth は PV 長であり αβ の反復深さではない。
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// 最善手。合法手なしは NONE、宣言勝ちは WIN。内部の引き分けでは合法な fallback を返す。
    pub best_move: Move,
    /// 根の手番側の平均勝率。
    pub value: f32,
    /// 根の手番視点の最善手の勝率。勝敗確定時は 1 または 0、その他は訪問の平均（未訪問なら None）。
    pub best_move_value: Option<f32>,
    /// 完了した simulation 数。
    pub visits: u64,
    /// evaluator に渡した局面数。batch も局面ごとに数え、backend の呼び出し数とは区別する。
    pub evaluations: u64,
    /// 根の確定結果。
    pub outcome: Option<Outcome>,
    /// 訪問数を優先した合法な読み筋。
    pub pv: Vec<Move>,
    /// 複数の読み筋を要求したときの上位候補。
    pub variations: Vec<(RootMoveStats, Vec<Move>)>,
    /// arena の使用割合（千分率）。
    pub hashfull: u32,
    /// arena が満杯で打ち切ったか。
    pub memory_full: bool,
    /// 共有木のバイト上限により新規展開を止めたか。
    pub shared_memory_limit: bool,
}

#[derive(Clone, Copy)]
struct Node {
    terminal_scope: TerminalScope,
    first_edge: usize,
    edge_count: usize,
    touched_end: u16,
    expanded: bool,
    visits: u64,
    value_sum: f64,
    static_value: f32,
    outcome: Option<Outcome>,
    declaration_move: Move,
}

impl Node {
    fn touch(&mut self, edge: usize) {
        self.touched_end = self.touched_end.max((edge - self.first_edge + 1) as u16);
    }

    fn new() -> Self {
        Self {
            terminal_scope: TerminalScope::Position,
            first_edge: 0,
            edge_count: 0,
            touched_end: 0,
            expanded: false,
            visits: 0,
            value_sum: 0.0,
            static_value: 0.5,
            outcome: None,
            declaration_move: Move::NONE,
        }
    }
}

#[derive(Clone, Copy)]
struct Edge {
    mv: Move,
    prior: f32,
    child: Option<usize>,
    visits: u64,
    value_sum: f64,
}

const _: () = assert!(MAX_MOVES <= u16::MAX as usize);

fn stable_prior_order(order: &mut [u16], prior: impl Fn(usize) -> f32) {
    for (index, slot) in order.iter_mut().enumerate() {
        *slot = index as u16;
    }
    order.sort_unstable_by(|&a, &b| {
        prior(usize::from(b)).total_cmp(&prior(usize::from(a))).then_with(|| a.cmp(&b))
    });
}

// 合法手は数百あり、分母を f32 で順に足すと丸めで prior の和が 1 から 1e-6 ほどずれる。
fn legal_softmax(priors: &mut [f32], temperature: f32) {
    let max = priors.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0f64;
    for prior in &mut *priors {
        *prior = ((*prior - max) / temperature).exp();
        sum += f64::from(*prior);
    }
    for prior in priors {
        *prior = (f64::from(*prior) / sum) as f32;
    }
}

fn puct_scan_len(count: usize, touched_end: u16) -> usize {
    // 後続の辺は未訪問・未予約で子もなく、共通の FPU と prior だけで順位が決まる。
    count.min(usize::from(touched_end) + 1)
}

/// 事前確率の降順に並んだ辺で、次に候補へ加える辺が席を得る時機を数える。
///
/// 各手の重み `prior^power` を「得た席の数 + 1」で割った値が最大の手へ、親の訪問ごとに 1 席を配る。
/// 次の手が最初の席を得るのは、前の手 i がそれぞれ `floor(w_i / w_next)` 席を得た直後になる。
/// 重みが等しいときは前の手が先に席を得る。
struct StagedSeats {
    next_prior: f64,
    power: f64,
    seats_before: f64,
}

impl StagedSeats {
    fn new(next_prior: f32, power: f32) -> Self {
        Self {
            next_prior: f64::from(next_prior),
            power: f64::from(power),
            seats_before: if next_prior > 0.0 { 0.0 } else { f64::INFINITY },
        }
    }

    fn add(&mut self, prior: f32) {
        if self.seats_before.is_finite() {
            let ratio = f64::from(prior) / self.next_prior;
            let ratio = if self.power == 1.0 {
                ratio
            } else {
                ratio.powf(self.power)
            };
            self.seats_before += ratio.floor();
        }
    }

    /// 親からの選択がこれまでに `selections` 回あったとき、今回の席が次の手に回るか。
    fn due(&self, selections: u64) -> bool {
        selections as f64 >= self.seats_before
    }
}

/// 根の PUCT に使う、指数を掛けて正規化し直した事前確率。指数 1 では元の値をそのまま返す。
struct TemperedPriors {
    power: f32,
    total: f32,
}

impl TemperedPriors {
    fn new(enabled: bool, power: f32, priors: impl Iterator<Item = f32>) -> Self {
        let power = if enabled { power } else { 1.0 };
        let total = if power == 1.0 {
            1.0
        } else {
            priors.map(|prior| f64::from(prior).powf(f64::from(power))).sum::<f64>() as f32
        };
        Self { power, total }
    }

    fn prior(&self, prior: f32) -> f32 {
        if self.power == 1.0 || self.total <= 0.0 {
            prior
        } else {
            (f64::from(prior).powf(f64::from(self.power)) / f64::from(self.total)) as f32
        }
    }
}

fn opening_draw() -> f64 {
    #[cfg(test)]
    if let Some(draw) = tests::OPENING_DRAW.get() {
        return draw;
    }
    rand::random()
}

impl Edge {
    fn outcome_rank(&self, nodes: &[Node]) -> u8 {
        Self::rank(self.child.and_then(|child| nodes[child].outcome))
    }

    fn rank(outcome: Option<Outcome>) -> u8 {
        match outcome {
            Some(Outcome::Loss) => 2,
            None | Some(Outcome::Draw) => 1,
            Some(Outcome::Win) => 0,
        }
    }

    fn stats_for(&self, outcome: Option<Outcome>) -> RootMoveStats {
        RootMoveStats {
            mv: self.mv,
            visits: self.visits,
            prior: self.prior,
            new_visits: self.visits,
            value: match outcome {
                Some(Outcome::Loss) => Some(1.0),
                Some(Outcome::Win) => Some(0.0),
                _ => (self.visits > 0).then_some((self.value_sum / self.visits as f64) as f32),
            },
        }
    }
}

/// 選択式に効く、batch 内の仮訪問。
trait Reservations {
    /// 節点の仮訪問数。
    fn node(&self, node: usize) -> u32;
    /// 辺の仮訪問数。
    fn edge(&self, edge: usize) -> u32;
    /// 配下に降りられる葉が残っていない節点か。
    fn blocked(&self, node: usize) -> bool;
}

struct NoReservations;

impl Reservations for NoReservations {
    fn node(&self, _: usize) -> u32 {
        0
    }

    fn edge(&self, _: usize) -> u32 {
        0
    }

    fn blocked(&self, _: usize) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
struct Proof {
    lower: i8,
    upper: i8,
    distance: u16,
}

impl Proof {
    const UNKNOWN: Self = Self {
        lower: -1,
        upper: 1,
        distance: 0,
    };

    fn at_node(mut self, outcome: Option<Outcome>) -> Self {
        if let Some(outcome) = outcome {
            self.lower = match outcome {
                Outcome::Win => 1,
                Outcome::Draw => 0,
                Outcome::Loss => -1,
            };
            self.upper = self.lower;
        }
        self
    }
}

#[derive(Default)]
struct ValueCorrection {
    sum: f64,
    squares: f64,
    /// グラフ探索で、直前に逆伝播した節点の価値の和へ訪問の値とは別に足した量。
    graph: f64,
}

struct RootPriorBoost {
    rng: ChaCha8Rng,
    changed_choice: bool,
    extra_visits: [u64; MAX_MOVES],
}

/// arena と推論用バッファを保持する探索器。
pub struct Search {
    root_prior_boost: Option<Box<RootPriorBoost>>,
    root_exploration_enabled: bool,
    root_dirichlet_rng: Option<Box<ChaCha8Rng>>,
    next_generation: Option<u64>,
    next_root_visit_limit: Option<u64>,
    next_start: Option<Instant>,
    next_turn_start: Option<Arc<TurnStart>>,
    ponder_deadline: Option<Arc<OnceLock<Option<Instant>>>>,
    continue_ponder: bool,
    previous_root: Option<(u64, History)>,
    inherited_visits: u64,
    inherited_edge_visits: Vec<u64>,
    search_delay: Duration,
    /// 時計の予算から見積もった残り訪問数。根の手の除外に使う。
    futile_time_visits: u64,
    /// 根の訪問数の上限（引き継いだ訪問を含む）。根の手の除外に使う。
    futile_visit_limit: u64,
    reuse_counts: reuse::Counts,
    root_side: Color,
    distribution_sample: Option<Box<DistributionSample>>,
    config: Config,
    variation_count: usize,
    nodes: Vec<Node>,
    proofs: Option<Vec<Proof>>,
    leaf_mate: Option<LeafMateSearch>,
    background_mate: Option<mate::BackgroundMate>,
    selected_prior: Option<Vec<f32>>,
    centered_squares: Option<Vec<f64>>,
    edges: Vec<Edge>,
    node_limit: usize,
    edge_limit: usize,
    path: Vec<usize>,
    logits: Vec<f32>,
    evaluations: u64,
    batch: Option<batch::Workspace>,
    overlap: Option<Box<batch::OverlapWorkspace>>,
    shared_tree: Option<parallel::Tree>,
    graph: Option<Box<graph::Graph>>,
    unallocated_root_terminal: Option<Terminal>,
    parallel_stats: ParallelStats,
    track_pending_leaves: bool,
    #[cfg(test)]
    panic_search_worker: bool,
    parallel_workspace: Option<parallel::Workspace>,
}

#[derive(Debug, PartialEq)]
enum Simulation {
    Visited,
    MemoryFull,
    Interrupted,
}

impl Search {
    /// 設定を検証し、探索ループで使うメモリを確保する。
    pub fn new(config: Config) -> Result<Self> {
        Self::new_with_shared_tree_memory(config, SharedTreeMemory::default())
    }

    /// ランタイムを作り直しても退役中の木を同じ上限に含める。
    pub fn new_with_shared_tree_memory(config: Config, memory: SharedTreeMemory) -> Result<Self> {
        config.validate_threads()?;
        ensure!(
            config.root_forced_visits_coeff.is_finite() && config.root_forced_visits_coeff >= 0.0,
            "invalid root forced visits coefficient"
        );
        ensure!(
            config.root_prior_boost_permille <= 1000,
            "root prior boost must be 0..=1000 per mille"
        );
        ensure!(
            (0.0..=1.0).contains(&config.root_dirichlet_weight),
            "root Dirichlet weight must be 0..=1"
        );
        ensure!(
            (0.001..=10000.0).contains(&config.root_dirichlet_total_concentration),
            "root Dirichlet total concentration must be 0.001..=10000"
        );
        ensure!(
            config.root_dirichlet_weight == 0.0 || config.root_prior_boost_permille == 0,
            "root Dirichlet noise and root prior boost cannot both be enabled"
        );
        ensure!(config.cpuct.is_finite() && config.cpuct > 0.0, "cpuct must be positive");
        ensure!(
            config.temperature.is_finite() && config.temperature > 0.0,
            "temperature must be positive"
        );
        ensure!(
            (0.01..=100.0).contains(&config.root_expansion_temperature),
            "root expansion temperature must be 0.01..=100"
        );
        if config.staged_expansion {
            // 席の配分は事前確率の降順に並んだ辺を前提にする。
            ensure!(
                config.fpu_mode != FpuMode::Visited,
                "staged expansion is incompatible with FpuMode::Visited"
            );
            // 根の並べ直しで、接頭区間に子の無い手が混じる。
            ensure!(
                config.root_forced_visits_coeff == 0.0
                    && config.root_prior_boost_permille == 0
                    && config.root_dirichlet_weight == 0.0,
                "staged expansion is incompatible with root training exploration"
            );
        }
        ensure!(
            (0..=65536).contains(&config.tree_memory_mb),
            "tree memory must be 0..=65536 MiB"
        );
        ensure!((1..=512).contains(&config.max_depth), "depth must be 1..=512");
        ensure!(config.batch_tree_percent <= 100, "batch tree percent must be 0..=100");
        ensure!((1..=1024).contains(&config.batch_size), "batch size must be 1..=1024");
        ensure!(config.max_game_ply > 0, "max game ply must be positive");
        ensure!(
            (0.0..=1.0).contains(&config.fpu_reduction)
                && (0.0..=1.0).contains(&config.root_fpu_reduction),
            "invalid FPU reduction"
        );
        ensure!((0.001..=100.0).contains(&config.root_cpuct), "invalid root cpuct");
        for log in [config.cpuct_log, config.root_cpuct_log] {
            ensure!(
                (1..=1_000_000).contains(&log.base) && (0.0..=100.0).contains(&log.factor),
                "invalid cpuct log parameters"
            );
        }
        ensure!(
            (0.0..=1.0).contains(&config.stdev_scale)
                && (0.001..=1.0).contains(&config.stdev_prior)
                && (0.001..=100.0).contains(&config.stdev_prior_weight),
            "invalid cpuct standard deviation parameters"
        );
        ensure!(
            config
                .mover_draw_values
                .iter()
                .chain(&config.root_draw_values)
                .all(|v| (0.0..=1.0).contains(v)),
            "invalid draw value"
        );
        ensure!(
            (1..=1000).contains(&config.best_q_exponent)
                && (1..=1000).contains(&config.best_q_strict_exponent)
                && config.best_q_floor_milli <= 1000
                && config.best_q_strict_floor_milli <= 1000,
            "invalid best Q visit threshold"
        );
        ensure!(
            config.best_lcb_stdevs_milli <= 20_000 && config.best_lcb_min_visits_milli <= 1000,
            "invalid lower confidence bound parameters"
        );
        ensure!(config.futile_visits_threshold_milli <= 1000, "invalid futile visits threshold");
        let bytes = if config.tree_memory_mb == 0 && config.threads > 1 {
            parallel::automatic_tree_memory_bytes()
        } else {
            let mb = if config.tree_memory_mb == 0 {
                4096
            } else {
                config.tree_memory_mb
            };
            mb.checked_mul(1024 * 1024)
                .ok_or_else(|| anyhow::anyhow!("tree memory size overflow"))?
        };
        let shared_tree = (config.threads > 1)
            .then(|| parallel::Tree::new(memory, bytes, config.batch_tree_percent != 0));
        if config.graph_search || config.transposition_stats {
            ensure!(
                shared_tree.is_none(),
                "GraphSearch and TranspositionStats require UCT_Threads = 1"
            );
        }
        if config.graph_search {
            // 確定値への補正は経路に沿って和を書き換え、別スレッドの詰み探索は経路を持たずに節点へ書く。
            ensure!(
                !config.correct_proven_values
                    && config.pv_mate_threads == 0
                    && config.root_child_mate_threads == 0,
                "GraphSearch is incompatible with CorrectProvenValues and background mate searches"
            );
        }
        // 数えるだけのときは木の大きさを変えないよう、鍵と表は上限の外に置く。
        let node_bytes = size_of::<Node>()
            + if config.graph_search {
                graph::node_bytes(config.transposition_stats)
            } else {
                0
            };
        let (node_limit, edge_limit) = if shared_tree.is_some() {
            (0, 0)
        } else {
            let nodes = bytes / 4 / node_bytes;
            (nodes, (bytes - nodes * node_bytes) / size_of::<Edge>())
        };
        let (serial_nodes, serial_edges) = (node_limit, edge_limit);
        let graph =
            graph::Graph::new(config.graph_search, config.transposition_stats, serial_nodes)?;
        let mut inherited_edge_visits = Vec::new();
        if shared_tree.is_some() {
            inherited_edge_visits.try_reserve_exact(MAX_MOVES)?;
        }
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(serial_nodes)?;
        let mut edges = Vec::new();
        edges.try_reserve_exact(serial_edges)?;
        let mut path = Vec::new();
        path.try_reserve_exact(config.max_depth)?;
        let mut selected_prior = (config.fpu_mode == FpuMode::Cumulative).then(Vec::new);
        if let Some(priors) = &mut selected_prior {
            priors.try_reserve_exact(serial_nodes)?;
        }
        let mut centered_squares = config.tracks_value_squares().then(Vec::new);
        if let Some(squares) = &mut centered_squares {
            squares.try_reserve_exact(serial_nodes)?;
        }
        let mut proofs = (config.outcome_bounds || config.prefer_mate_distance).then(Vec::new);
        if let Some(proofs) = &mut proofs {
            proofs.try_reserve_exact(serial_nodes)?;
        }
        let background_mate = mate::BackgroundMate::new(&config)?;
        let background = background_mate.is_some();
        Ok(Self {
            background_mate,
            root_exploration_enabled: true,
            root_dirichlet_rng: (config.root_dirichlet_weight > 0.0)
                .then(|| Box::new(ChaCha8Rng::seed_from_u64(0))),
            root_prior_boost: (config.root_prior_boost_permille > 0).then(|| {
                Box::new(RootPriorBoost {
                    rng: ChaCha8Rng::seed_from_u64(0),
                    changed_choice: false,
                    extra_visits: [0; MAX_MOVES],
                })
            }),
            proofs,
            leaf_mate: if shared_tree.is_none() {
                match LeafMateSearch::new(
                    config.leaf_dfpn_nodes_limit,
                    config.leaf_mate_plies,
                    serial_nodes,
                )? {
                    None if background => Some(LeafMateSearch::records_only(serial_nodes)?),
                    leaf => leaf,
                }
            } else {
                ensure!(matches!(config.leaf_mate_plies, 0 | 1 | 3 | 5), "invalid leaf mate plies");
                None
            },
            next_generation: None,
            next_root_visit_limit: None,
            next_start: None,
            next_turn_start: None,
            ponder_deadline: None,
            continue_ponder: false,
            previous_root: None,
            inherited_visits: 0,
            inherited_edge_visits,
            search_delay: Duration::ZERO,
            futile_time_visits: u64::MAX,
            futile_visit_limit: u64::MAX,
            reuse_counts: Default::default(),
            root_side: Color::Black,
            selected_prior,
            centered_squares,
            config,
            variation_count: 1,
            nodes,
            edges,
            node_limit,
            edge_limit,
            path,
            logits: vec![0.0; MAX_MOVE_LABEL_NUM],
            evaluations: 0,
            distribution_sample: None,
            batch: None,
            overlap: None,
            shared_tree,
            graph,
            unallocated_root_terminal: None,
            parallel_stats: ParallelStats::default(),
            track_pending_leaves: false,
            #[cfg(test)]
            panic_search_worker: false,
            parallel_workspace: None,
        })
    }

    /// 直近の共有木探索の待ち時間と葉の衝突に関する診断値。
    pub fn parallel_stats(&self) -> ParallelStats {
        self.parallel_stats
    }

    /// 共有木で推論を待つ葉の最大数を計測する。
    pub fn set_track_pending_leaves(&mut self, enabled: bool) {
        self.track_pending_leaves = enabled;
    }

    /// batch 推論用に別途確保した buffer と予約 metadata の bytes。tree arena は含まない。
    pub fn batch_workspace_bytes(&self) -> usize {
        self.parallel_workspace.as_ref().map_or(0, parallel::Workspace::allocated_bytes)
            + self.batch.as_ref().map_or(0, batch::Workspace::allocated_bytes)
            + self.overlap.as_deref().map_or(0, batch::OverlapWorkspace::allocated_bytes)
    }

    /// `transposition_stats` が有効なら、直近の探索で数えた合流の数。
    pub fn transposition_stats(&self) -> Option<TranspositionStats> {
        self.graph.as_deref().and_then(graph::Graph::stats)
    }

    /// 2 以上なら途中経過と最終結果に複数の読み筋を含める。
    pub fn set_variation_count(&mut self, count: usize) {
        self.variation_count = count;
    }

    /// 根の全候補の統計を、未訪問手も含めて返す。
    pub fn root_move_stats(&self) -> impl Iterator<Item = RootMoveStats> + '_ {
        let view = self.view();
        view.edge_ids(view.root()).map(move |i| view.root_stats(i))
    }

    /// 根を展開したときに評価器が返した手番側の勝率。
    pub fn root_static_value(&self) -> Option<f32> {
        let view = self.view();
        view.node_opt(view.root())
            .filter(|root| root.expanded)
            .map(|root| root.static_value)
    }

    /// 根の全候補について着手、事前確率、実訪問数、手番側の平均値を返す。
    pub fn root_move_diagnostics(
        &self,
    ) -> impl Iterator<Item = (Move, f32, u64, Option<f64>)> + '_ {
        let view = self.view();
        view.edge_ids(view.root()).map(move |i| {
            let edge = view.edge(i);
            (
                edge.mv,
                edge.prior,
                edge.visits,
                (edge.visits > 0).then_some(edge.value_sum / edge.visits as f64),
            )
        })
    }

    /// 現在の根で実際に訪問した候補手と完了訪問数を返す。
    pub fn root_move_visits(&self) -> impl Iterator<Item = (Move, u64)> + '_ {
        self.root_move_diagnostics()
            .filter_map(|(mv, _, visits, _)| (visits > 0).then_some((mv, visits)))
    }

    /// 根の Dirichlet 雑音に使う乱数列を対局の先頭に戻す。
    pub fn seed_root_dirichlet_noise(&mut self, seed: u64) {
        if let Some(rng) = &mut self.root_dirichlet_rng {
            **rng = ChaCha8Rng::seed_from_u64(seed);
        }
    }

    /// 教師生成で、次に読む手の強制探索・事前確率の持ち上げ・雑音をまとめて切り替える。
    pub fn set_root_exploration_enabled(&mut self, enabled: bool) {
        self.root_exploration_enabled = enabled;
    }

    fn sort_edges_by_prior(&mut self, index: usize) {
        // Visited は加算順で f32 の結果が変わるため、全走査と生成順を維持する。
        if self.config.fpu_mode == FpuMode::Visited {
            return;
        }
        let node = &mut self.nodes[index];
        let edges = &mut self.edges[node.first_edge..node.first_edge + node.edge_count];
        let mut order = [0; MAX_MOVES];
        let order = &mut order[..edges.len()];
        stable_prior_order(order, |i| edges[i].prior);
        if node.touched_end != 0 {
            // 予約を取り消しても子は残るため、根を並べ直した後の範囲を子から復元できる。
            node.touched_end = order
                .iter()
                .rposition(|&from| edges[usize::from(from)].child.is_some())
                .map_or(0, |i| (i + 1) as u16);
        }
        for start in 0..edges.len() {
            if usize::from(order[start]) == start {
                continue;
            }
            let mut dest = start;
            let saved = edges[start];
            loop {
                let source = usize::from(order[dest]);
                order[dest] = dest as u16;
                if source == start {
                    edges[dest] = saved;
                    break;
                }
                edges[dest] = edges[source];
                dest = source;
            }
        }
    }

    fn mix_root_dirichlet_noise(&mut self) {
        if !self.root_exploration_enabled {
            return;
        }
        let Some(rng) = &mut self.root_dirichlet_rng else {
            return;
        };
        let root = &self.nodes[0];
        let edges = &mut self.edges[root.first_edge..root.first_edge + root.edge_count];
        if edges.len() < 2 {
            return;
        }
        let mut noise = [0.0; MAX_MOVES];
        let noise = &mut noise[..edges.len()];
        let uniform = 1.0 / edges.len() as f64;
        for (slot, edge) in noise.iter_mut().zip(edges.iter()) {
            *slot = (f64::from(edge.prior).min(0.01) + 1e-20).ln();
        }
        let mean = noise.iter().sum::<f64>() * uniform;
        for slot in &mut *noise {
            *slot = (*slot - mean).max(0.0);
        }
        let surplus = noise.iter().sum::<f64>();
        for slot in &mut *noise {
            let proportion = if surplus > 0.0 {
                0.5 * (uniform + *slot / surplus)
            } else {
                uniform
            };
            let alpha = self.config.root_dirichlet_total_concentration * proportion;
            // 小さい集中度でも全候補が 0 に丸まらないよう、Gamma(α+1) × U^(1/α) を対数で正規化する。
            let gamma = rand_distr::Gamma::new(alpha + 1.0, 1.0).expect("positive concentration");
            let u: f64 = rng.sample(rand::distr::Open01);
            *slot = rng.sample(gamma).ln() + u.ln() / alpha;
        }
        let max = noise.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for slot in &mut *noise {
            *slot = (*slot - max).exp();
        }
        let total = noise.iter().sum::<f64>();
        let weight = self.config.root_dirichlet_weight;
        for (edge, sample) in edges.iter_mut().zip(noise) {
            edge.prior = ((1.0 - weight) * f64::from(edge.prior) + weight * *sample / total) as f32;
        }
    }

    /// 根の候補の持ち上げに使う乱数列を対局の先頭に戻す。
    pub fn seed_root_prior_boost(&mut self, seed: u64) {
        if let Some(boost) = &mut self.root_prior_boost {
            boost.rng = ChaCha8Rng::seed_from_u64(seed);
        }
    }

    /// 強制探索と事前確率の持ち上げを反映した、自己対局の方策教師用の票数。
    pub fn root_policy_visits(&self) -> Vec<(Move, u64)> {
        if self.shared_tree.is_some() {
            return self.root_move_visits().collect();
        }
        let Some(root) = self.nodes.first() else {
            return Vec::new();
        };
        if !self.root_exploration_enabled {
            return self.root_move_visits().collect();
        }
        let range = root.first_edge..root.first_edge + root.edge_count;
        let best = range.clone().rev().max_by_key(|&i| self.edges[i].visits);
        let scale = f64::from(self.exploration_scale(0, root.visits));
        let best_score =
            best.filter(|_| self.config.root_forced_visits_coeff > 0.0).and_then(|i| {
                let edge = &self.edges[i];
                (edge.visits > 0).then(|| {
                    edge.value_sum / edge.visits as f64
                        + scale * f64::from(edge.prior) / (1.0 + edge.visits as f64)
                })
            });
        let policy: Vec<_> = range
            .filter_map(|i| {
                let edge = &self.edges[i];
                if edge.visits == 0 {
                    return None;
                }
                let mut visits = edge.visits;
                if let Some(boost) = &self.root_prior_boost {
                    visits = visits.saturating_sub(boost.extra_visits[i - root.first_edge]);
                }
                if let Some(score) = best_score.filter(|_| best != Some(i)) {
                    let gap = score - edge.value_sum / edge.visits as f64;
                    if gap > 0.0 {
                        let needed = (scale * f64::from(edge.prior) / gap - 1.0).ceil() as u64;
                        visits = visits.min(needed);
                    }
                }
                (visits > 0).then_some((edge.mv, visits))
            })
            .collect();
        if policy.is_empty() && self.root_prior_boost.is_some() {
            self.root_move_visits().collect()
        } else {
            policy
        }
    }

    fn generate_moves(&self, position: &Position, legal: &mut MoveList) {
        if self.config.generate_all_legal_moves {
            generate_legal_all(position, legal);
        } else {
            generate_legal(position, legal);
        }
    }

    /// 履歴を維持して探索し、失敗や中断でも入力局面と履歴を復元する。
    pub fn run(
        &mut self,
        position: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        limits: impl Into<ClockLimits>,
        stop: &AtomicBool,
    ) -> Result<SearchResult> {
        self.run_with_progress(position, history, evaluator, limits, stop, (Duration::ZERO, |_| {}))
    }

    /// 次の探索に含める時間の起点を指定する。
    pub fn start_next_run_at(&mut self, start: Instant) {
        self.next_start = Some(start);
    }

    /// 次の探索一回の手番開始時刻を記録する。
    pub fn trace_next_turn_start(&mut self, trace: Arc<TurnStart>) {
        self.next_turn_start = Some(trace);
    }

    /// 次回だけ、継承分と今回分を合わせた根の完了訪問数を制限する。
    /// 継承分がすでに上限以上なら、根を保持したまま追加訪問を行わない。
    pub fn set_next_run_root_visit_limit(&mut self, limit: u64) {
        self.next_root_visit_limit = Some(limit);
    }

    /// ponderhit 後に共有探索を止める期限を受け取る。
    pub fn set_ponder_deadline(&mut self, deadline: Arc<OnceLock<Option<Instant>>>) {
        self.ponder_deadline = Some(deadline);
    }

    /// 同一局面で ponder を通常探索へ切り替える。根が変わる場合は通常の持ち越し条件を使う。
    pub fn continue_ponder_at_root(&mut self, generation: u64) {
        self.reuse_for_next_run(generation);
        self.continue_ponder = true;
    }

    /// 完了した訪問から指定間隔で途中結果を通知する。間隔 0 は通知を止める。
    pub fn run_with_progress(
        &mut self,
        position: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        limits: impl Into<ClockLimits>,
        stop: &AtomicBool,
        (interval, mut report): (Duration, impl FnMut(&SearchResult)),
    ) -> Result<SearchResult> {
        let root_visit_limit = self.next_root_visit_limit.take();
        let turn_start = self.next_turn_start.take();
        self.parallel_stats = ParallelStats::default();
        let effective_batch_size = if self.shared_tree.is_some() {
            evaluator
                .inference_slots()
                .ok_or_else(|| anyhow::anyhow!("UCT_Threads > 1 requires InferenceSlots > 1"))?
                .layout()
                .2
                .min(self.config.batch_size)
        } else {
            0
        };
        let start = self.next_start.take();
        let ponder_deadline = self.ponder_deadline.take();
        let continuing = std::mem::take(&mut self.continue_ponder);
        let mut budget = limits.into();
        let generation = self.next_generation.take();
        ensure!(history.matches(position), "history does not end at the root position");
        if let Some(clock) = budget.clock {
            ensure!(
                !(clock.early_stop && self.config.best_move_mode != BestMoveMode::Visits),
                "{:?} best move selection is incompatible with VisitLeadEarlyStop",
                self.config.best_move_mode
            );
            ensure!(
                !(clock.lcb_early_stop
                    && self.config.best_move_mode != BestMoveMode::LowerConfidenceBound),
                "{:?} best move selection is incompatible with LcbLeadEarlyStop",
                self.config.best_move_mode
            );
            ensure!(
                budget.limits.time.is_some_and(
                    |time| clock.minimum <= time && time <= clock.maximum.min(clock.deadline)
                ),
                "clock requires minimum <= time <= maximum and deadline"
            );
        }
        let depth = self.config.max_depth
            + if self.config.leaf_dfpn_nodes_limit != 0 {
                rshogi_core::mate::dfpn::GameMateSolver::MAX_LINE_PLY
            } else {
                usize::from(self.config.leaf_mate_plies)
            };
        position.try_reserve_move_history(depth)?;
        history.reserve(depth)?;
        if let Some(boost) = &mut self.root_prior_boost {
            boost.changed_choice = false;
        }
        self.root_side = position.side_to_move();
        self.distribution_sample = budget
            .clock
            .filter(|c| c.distribution.min_gain > 0.0 || c.distribution.scale_time)
            .map(|_| {
                Box::new(DistributionSample {
                    visits: [0; MAX_MOVES],
                    total: 0,
                    extended: false,
                })
            });
        let reuse_start = start.or_else(|| generation.map(|_| Instant::now()));
        let deadline = budget
            .limits
            .time
            .map(|time| budget.clock.map_or(time / 2, |clock| clock.minimum.min(time / 2)));
        self.inherited_edge_visits.clear();
        let interrupt_reuse = || {
            if stop.load(Ordering::Relaxed) {
                return Err(reuse::Discard::Stop);
            }
            if deadline.zip(reuse_start).is_some_and(|(t, s)| search_elapsed(s) >= t)
                || ponder_deadline
                    .as_ref()
                    .and_then(|d| d.get())
                    .copied()
                    .flatten()
                    .is_some_and(|d| Instant::now() >= d)
            {
                Err(reuse::Discard::Time)
            } else {
                Ok(())
            }
        };
        if let Some(trace) = &turn_start {
            let _ = trace.preparing.set(Instant::now());
        }
        let previous = self.previous_root.take();
        let shared = self.shared_tree.is_some();
        // 複数の親を持つ節点は、根からの部分木を詰め直す持ち越しに乗らない。
        let compactable = !self.graph.as_deref().is_some_and(graph::Graph::shares);
        let retained = generation.is_some_and(|id| {
            if continuing
                && previous.as_ref().is_some_and(|(old, h)| {
                    *old == id && h.len() == history.len() && history.continues(h)
                })
            {
                return true;
            }
            compactable
                && previous.as_ref().is_some_and(|old| {
                    self.restore_root(old, id, history, effective_batch_size, interrupt_reuse)
                        .inspect_err(|&reason| self.count_reuse_discard(reason))
                        .is_ok()
                })
        });
        // 非根の規則で閉じた葉は実局面の根として再判定する。
        let retained = retained
            && self
                .view()
                .node_opt(self.view().root())
                .is_some_and(|root| root.terminal_scope != TerminalScope::NonRoot)
            && self.remember_edge_visits();
        if !retained {
            if let Some(tree) = &mut self.shared_tree {
                tree.retire();
            } else {
                if let Some(boost) = &mut self.root_prior_boost {
                    boost.extra_visits.fill(0);
                }
                self.nodes.clear();
                if let Some(mate) = &mut self.leaf_mate {
                    mate.records.clear();
                }
                if let Some(proofs) = &mut self.proofs {
                    proofs.clear();
                }
                if let Some(priors) = &mut self.selected_prior {
                    priors.clear();
                }
                if let Some(squares) = &mut self.centered_squares {
                    squares.clear();
                }
                self.edges.clear();
                if let Some(graph) = &mut self.graph {
                    graph.clear();
                }
                self.push_node();
            }
        }
        if let Some(graph) = &mut self.graph {
            graph.begin(position, !retained);
        }
        self.unallocated_root_terminal = None;
        let transition_time =
            turn_start.as_ref().filter(|_| shared).map_or(Duration::ZERO, |trace| {
                trace.preparing.get().expect("root preparation started").elapsed()
            });
        let root = self.view().root_node();
        self.inherited_visits = root.visits;
        if let Some(limit) = root_visit_limit {
            budget.limits.visits =
                budget.limits.visits.min(limit.saturating_sub(self.inherited_visits));
        }
        budget.limits.visits = budget.limits.visits.saturating_add(self.inherited_visits);
        self.futile_visit_limit = budget.limits.visits;
        self.futile_time_visits = u64::MAX;
        self.path.clear();
        self.evaluations = 0;
        let mut legal = MoveList::new();
        self.generate_moves(position, &mut legal);
        if root.outcome.is_none() {
            if let Some(tree) = &mut self.shared_tree {
                let terminal = terminal_outcome(
                    self.config.terminal_rules(),
                    position,
                    history,
                    0,
                    legal.is_empty(),
                    &|| false,
                )
                .expect("no interruption");
                if tree.ensure_root() {
                    tree.set_terminal(terminal);
                } else {
                    self.unallocated_root_terminal = Some(terminal);
                }
            } else {
                self.set_terminal(0, position, history, legal.is_empty());
            }
        }
        if shared && self.unallocated_root_terminal.is_none() {
            self.previous_root = generation.map(|id| (id, history.clone()));
        }
        if retained && let Some(sample) = &mut self.distribution_sample {
            for (slot, &visits) in sample.visits.iter_mut().zip(&self.inherited_edge_visits) {
                *slot = visits;
                sample.total += visits;
            }
        }
        if let Some(trace) = &turn_start {
            let _ = trace.root.set((Instant::now(), transition_time, self.inherited_visits));
        }
        if let Some(mate) = &mut self.background_mate {
            mate.begin(position, history, &self.config);
        }
        let _background_cancel =
            self.background_mate.as_ref().map(mate::BackgroundMate::cancel_on_drop);
        let fallback = legal.as_slice().first().copied().unwrap_or(Move::NONE);
        let initial_history_len = history.len();
        let start = reuse_start.unwrap_or_else(Instant::now);
        self.search_delay = reuse_start.map_or(Duration::ZERO, |received| received.elapsed());
        let mut last_report = start;
        let mut progress = |search: &Search| {
            if !interval.is_zero() && last_report.elapsed() >= interval {
                report(&search.snapshot(fallback, false));
                last_report = Instant::now();
            }
        };
        let mut memory_full = self.unallocated_root_terminal.is_some();
        let can_batch = !memory_full
            && self.config.batch_size > 1
            && budget.limits.visits > self.inherited_visits
            && self.view().root_node().outcome.is_none()
            && !stop.load(Ordering::Relaxed)
            && !budget.polling_limit().is_some_and(|time| search_elapsed(start) >= time);
        let overlap = can_batch
            .then(|| evaluator.inference_slots().map(|slots| slots.layout()))
            .flatten();
        let batch = (can_batch && overlap.is_none())
            .then(|| evaluator.encoded_batch_capacity().zip(evaluator.input_format()))
            .flatten()
            .filter(|(capacity, _)| *capacity > 1);
        let control = batch::Control {
            budget,
            stop,
            start,
            history_len: initial_history_len,
            turn_start: turn_start.as_deref(),
            // 行数制限で細分化した束の再収集前に ponderhit の期限を確認し、無効時の停止位置は保つ。
            ponder_deadline: ponder_deadline.as_deref().filter(|_| self.config.max_batch_rows != 0),
        };
        if can_batch && self.shared_tree.is_some() {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                parallel::run(
                    self,
                    position,
                    history,
                    evaluator,
                    control,
                    ponder_deadline.as_deref(),
                    (interval, &mut report, fallback),
                )
            }));
            memory_full = match result {
                Ok(result) => result?,
                Err(panic) => {
                    self.clear_shared_tree();
                    std::panic::resume_unwind(panic);
                }
            };
        } else if let Some((slots, format, capacity)) = overlap {
            let capacity = capacity.min(self.config.batch_size);
            self.batch = None;
            let mut workspace = match self.overlap.take() {
                Some(workspace) if workspace.matches(slots, format, capacity) => workspace,
                _ => Box::new(batch::OverlapWorkspace::new(slots, format, capacity, self)?),
            };
            memory_full =
                workspace.run(self, position, history, evaluator, control, &mut progress)?;
            self.overlap = Some(workspace);
        } else if let Some((capacity, format)) = batch {
            self.overlap = None;
            let capacity = capacity.min(self.config.batch_size);
            let mut workspace = match self.batch.take() {
                Some(workspace) if workspace.matches(format, capacity) => workspace,
                _ => batch::Workspace::new(format, capacity, self)?,
            };
            let result = batch::run(
                self,
                position,
                history,
                evaluator,
                &mut workspace,
                control,
                &mut progress,
            );
            self.batch = Some(workspace);
            memory_full = result?;
        } else if self.shared_tree.is_none() {
            memory_full = if turn_start.is_some() {
                self.run_scalar::<true>(position, history, evaluator, control, &mut progress)?
            } else {
                self.run_scalar::<false>(position, history, evaluator, control, &mut progress)?
            };
        }
        if let Some(mut mate) = self.background_mate.take() {
            let proven = mate.finish();
            self.write_background_mates(&proven);
            self.background_mate = Some(mate);
        }
        if !shared && (!memory_full || !self.config.move_path_subtree_reuse) {
            self.previous_root = generation.map(|id| (id, history.clone()));
        }
        let view = self.view();
        let best = view.final_edge(view.root(), position.game_ply());
        Ok(view.snapshot_with_best(fallback, memory_full, best, self.evaluations))
    }

    fn run_scalar<const TRACE: bool>(
        &mut self,
        position: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        control: batch::Control<'_>,
        progress: &mut impl FnMut(&Search),
    ) -> Result<bool> {
        let batch::Control {
            mut budget,
            stop,
            start,
            turn_start,
            ..
        } = control;
        let mut first_leaf = turn_start;
        while self.nodes[0].visits < budget.limits.visits
            && self.nodes[0].outcome.is_none()
            && !stop.load(Ordering::Relaxed)
            && !budget.expired(self, position, start)
        {
            if TRACE && let Some(trace) = first_leaf.take() {
                trace.selecting();
            }
            let simulation = self.simulate::<TRACE>(
                position,
                history,
                evaluator,
                Some(mate::ProbeControl {
                    cancel: None,
                    interrupt: None,
                    stop,
                    clock: Some((start, &budget)),
                }),
                turn_start,
            );
            match simulation? {
                Simulation::Visited => (),
                Simulation::Interrupted => continue,
                Simulation::MemoryFull => {
                    return Ok(true);
                }
            }
            self.poll_background_mate();
            progress(self);
        }
        Ok(false)
    }

    /// 根で指定手を指した後の読み筋を返す。未探索の応手なら空になる。
    pub fn reply_variation(&self, mv: Move) -> Vec<Move> {
        let view = self.view();
        let Some(child) = view.child_after(view.root(), mv) else {
            return Vec::new();
        };
        if let Some(first) = view.mate_move(child) {
            return vec![first];
        }
        let declaration = view.node(child).declaration_move;
        if declaration != Move::NONE {
            return vec![declaration];
        }
        view.variation(view.best_edge(child), 1)
    }

    /// 予想手の子での最善応手、その勝率、読み筋を実局面の終局判定と合わせて返す。
    pub fn reply_after(
        &self,
        mv: Move,
        position: &Position,
        history: &History,
    ) -> (Move, Option<f32>, Vec<Move>) {
        let mut legal = MoveList::new();
        self.generate_moves(position, &mut legal);
        let (outcome, declaration) = position_outcome(
            self.config.terminal_rules(),
            position,
            history.outcome(),
            legal.is_empty(),
        );
        if outcome == Some(Outcome::Win) && declaration != Move::NONE {
            return (declaration, None, Vec::new());
        }
        let fallback = legal.as_slice().first().copied().unwrap_or(Move::NONE);
        if let Some(outcome) = outcome {
            return (
                if outcome == Outcome::Loss {
                    Move::NONE
                } else {
                    fallback
                },
                None,
                Vec::new(),
            );
        }
        let view = self.view();
        if let Some(first) = view.child_after(view.root(), mv).and_then(|i| view.mate_move(i)) {
            return (first, Some(1.0), vec![first]);
        }
        let best = view
            .child_after(view.root(), mv)
            .and_then(|child| view.final_edge(child, position.game_ply()));
        let pv = view.variation(best, 1);
        (
            pv.first().copied().unwrap_or(fallback),
            best.and_then(|i| view.edge_stats(i).value),
            pv,
        )
    }

    fn child_after(&self, index: usize, mv: Move) -> Option<usize> {
        let view = View::serial(self);
        match view.child_after(NodeRef::Serial(index), mv)? {
            NodeRef::Serial(child) => Some(child),
            NodeRef::Shared(_) => unreachable!("serial child"),
        }
    }

    fn view(&self) -> View<'_> {
        self.shared_tree
            .as_ref()
            .map_or_else(|| View::serial(self), |tree| View::shared(self, tree))
    }

    fn snapshot(&self, fallback: Move, memory_full: bool) -> SearchResult {
        self.view().snapshot(fallback, memory_full, self.evaluations)
    }

    fn outcome_value(&self, outcome: Outcome, depth: usize) -> f32 {
        outcome_value(&self.config, self.root_side, outcome, depth)
    }
}

fn outcome_value(config: &Config, root_side: Color, outcome: Outcome, depth: usize) -> f32 {
    let side = if depth.is_multiple_of(2) {
        root_side
    } else {
        !root_side
    };
    match outcome {
        Outcome::Win => 1.0,
        Outcome::Loss => 0.0,
        Outcome::Draw => match config.draw_value_mode {
            DrawValueMode::Fixed => 0.5,
            DrawValueMode::Mover if depth == 0 => config.mover_draw_values[side.index()],
            DrawValueMode::Mover => 1.0 - config.mover_draw_values[(!side).index()],
            DrawValueMode::Root => {
                let value = config.root_draw_values[root_side.index()];
                if side == root_side {
                    value
                } else {
                    1.0 - value
                }
            }
        },
    }
}

impl Search {
    fn set_terminal(
        &mut self,
        index: usize,
        pos: &Position,
        history: &History,
        no_moves: bool,
    ) -> Option<f32> {
        let depth = self.path.len();
        let terminal =
            terminal_outcome(self.config.terminal_rules(), pos, history, depth, no_moves, &|| {
                false
            })
            .expect("no interruption");
        if depth != 0
            && matches!(terminal.scope, TerminalScope::NonRoot | TerminalScope::GameRepetition)
            && let Some(graph) = &mut self.graph
        {
            graph.record_path_result(
                pos,
                self.path.iter().map(|&edge| self.edges[edge].child.expect("path has a child")),
            );
        }
        let node = &mut self.nodes[index];
        node.terminal_scope = terminal.scope;
        if !terminal.leaf_value_only {
            node.outcome = terminal.outcome;
            node.declaration_move = terminal.declaration_move;
        }
        terminal.outcome.map(|o| self.outcome_value(o, depth))
    }

    fn simulate<const TRACE: bool>(
        &mut self,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        control: Option<mate::ProbeControl<'_>>,
        trace: Option<&TurnStart>,
    ) -> Result<Simulation> {
        let history_len = history.len();
        self.path.clear();
        let result = self.descend(pos, history, evaluator, control);
        if TRACE
            && matches!(result, Ok(Simulation::Visited))
            && let Some(trace) = trace
        {
            trace.applied();
        }
        for &edge in self.path.iter().rev() {
            pos.undo_move(self.edges[edge].mv);
        }
        history.truncate(history_len);
        result
    }

    fn descend(
        &mut self,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        control: Option<mate::ProbeControl<'_>>,
    ) -> Result<Simulation> {
        let mut index = 0;
        let value = loop {
            if let Some(outcome) = self.nodes[index].outcome {
                break self.outcome_value(outcome, self.path.len());
            }
            if !self.nodes[index].expanded {
                let mut legal = MoveList::new();
                self.generate_moves(pos, &mut legal);
                let leaf = match control {
                    Some(control) => {
                        self.leaf_value(index, pos, history, legal.is_empty(), control)
                    }
                    None => Ok(self.set_terminal(index, pos, history, legal.is_empty())),
                };
                match leaf {
                    Ok(Some(value)) => break value,
                    Ok(None) => (),
                    Err(_) => return Ok(Simulation::Interrupted),
                }
                if self.edges.len() + legal.len() > self.edge_limit {
                    return Ok(Simulation::MemoryFull);
                }
                let mut labels = [0usize; MAX_MOVES];
                let labels = &mut labels[..legal.len()];
                for (label, mv) in labels.iter_mut().zip(legal.iter()) {
                    *label = make_move_label(*mv, pos.side_to_move());
                }
                if index != 0
                    && self.leaf_mate.is_some()
                    && control.is_some_and(|c| c.time_ms().is_err())
                {
                    return Ok(Simulation::Interrupted);
                }
                let value = evaluator.evaluate_legal(pos, labels, &mut self.logits)?;
                ensure!(
                    value.is_finite() && (0.0..=1.0).contains(&value),
                    "invalid value probability"
                );
                self.evaluations += 1;
                let mut priors = [0.0f32; MAX_MOVES];
                let priors = &mut priors[..legal.len()];
                for (prior, &label) in priors.iter_mut().zip(labels.iter()) {
                    *prior = self.logits[label];
                    ensure!(prior.is_finite(), "non-finite legal policy logit");
                }
                legal_softmax(priors, self.config.temperature);
                let first_edge = self.edges.len();
                for (&mv, &prior) in legal.iter().zip(priors.iter()) {
                    self.edges.push(Edge {
                        mv,
                        prior,
                        child: None,
                        visits: 0,
                        value_sum: 0.0,
                    });
                }
                let node = &mut self.nodes[index];
                node.first_edge = first_edge;
                node.edge_count = legal.len();
                node.static_value = value;
                node.expanded = true;
                if index == 0 {
                    self.mix_root_dirichlet_noise();
                }
                self.sort_edges_by_prior(index);
                break value;
            }
            if self.path.len() == self.config.max_depth {
                break self.nodes[index].static_value;
            }
            let edge_index = self.select(index);
            if self.edges[edge_index].child.is_none() {
                if self.nodes.len() == self.node_limit {
                    return Ok(Simulation::MemoryFull);
                }
                if self.graph.is_none() {
                    self.edges[edge_index].child = Some(self.nodes.len());
                    self.push_node();
                }
            }
            self.nodes[index].touch(edge_index);
            let mv = self.edges[edge_index].mv;
            pos.do_move(mv, pos.gives_check(mv));
            history.push(pos);
            self.path.push(edge_index);
            if self.edges[edge_index].child.is_none() {
                self.link_child(index, edge_index, pos);
            }
            index = self.edges[edge_index].child.expect("child was initialized");
        };
        if let Some(boost) = &mut self.root_prior_boost
            && boost.changed_choice
            && let Some(&edge) = self.path.first()
        {
            boost.extra_visits[edge - self.nodes[0].first_edge] += 1;
        }
        if let Some(graph) = &mut self.graph {
            graph.record_playout(self.path.iter().map(|&edge| self.edges[edge].child.unwrap_or(0)));
        }
        self.record_leaf_value(index, value);
        let mut correction = ValueCorrection::default();
        let mut value = value;
        for path_index in (0..self.path.len()).rev() {
            value = 1.0 - value;
            let edge_index = self.path[path_index];
            let incoming = path_index.checked_sub(1).map(|i| self.path[i]);
            self.back_up_edge(incoming, edge_index, path_index, value, &mut correction);
        }
        Ok(Simulation::Visited)
    }

    fn back_up_edge(
        &mut self,
        incoming: Option<usize>,
        edge: usize,
        depth: usize,
        value: f32,
        correction: &mut ValueCorrection,
    ) {
        let parent = incoming.map_or(0, |i| self.edges[i].child.expect("path has a child"));
        self.edges[edge].visits += 1;
        self.edges[edge].value_sum += f64::from(value);
        self.record_value(parent, value);
        if self.graph.as_deref().is_some_and(graph::Graph::shares) {
            self.adjust_graph_value(parent, edge, depth, correction);
        }
        let was_proven = self.nodes[parent].outcome.is_some();
        // 証明範囲は狭まるだけなので、この子が上下限とも未確定なら親の証明も変化しない。
        let child = self.edges[edge].child.expect("path has a child");
        if self.nodes[child].outcome.is_some()
            || self.proofs.as_ref().is_some_and(|proofs| {
                let proof = proofs[child];
                proof.lower != Proof::UNKNOWN.lower || proof.upper != Proof::UNKNOWN.upper
            })
        {
            self.propagate_outcome(parent);
        }
        if !self.config.correct_proven_values {
            return;
        }
        // 手番が変わると勝率の差分は反転し、0.5 を中心とした二乗の差分は同符号になる。
        correction.sum = -correction.sum;
        self.edges[edge].value_sum += correction.sum;
        let exact = self.nodes[parent].outcome.map(|o| f64::from(self.outcome_value(o, depth)));
        let node = &mut self.nodes[parent];
        node.value_sum += correction.sum;
        if let Some(exact) = exact {
            let target = exact * node.visits as f64;
            correction.sum += target - node.value_sum;
            node.value_sum = target;
        }
        if let Some(squares) = &mut self.centered_squares {
            squares[parent] += correction.squares;
            if let Some(exact) = exact {
                let target = (exact - 0.5).powi(2) * node.visits as f64;
                correction.squares += target - squares[parent];
                squares[parent] = target;
            }
        }
        if self.config.outgoing_visit_stats
            && let Some(exact) = exact
            && let Some(incoming) = incoming
        {
            // 節点自身で終わった評価は、着手元の辺だけが数えている。
            let incoming = &self.edges[incoming];
            let visits = incoming.visits + 1;
            let previous_sum = incoming.value_sum + f64::from(1.0 - value);
            correction.sum = previous_sum - (1.0 - exact) * visits as f64;
            if !was_proven && self.centered_squares.is_some() {
                let omitted = (visits - node.visits) as f64;
                let static_value = f64::from(1.0 - node.static_value);
                correction.squares +=
                    ((exact - 0.5).powi(2) - (static_value - 0.5).powi(2)) * omitted;
            }
        }
    }

    fn shares_nodes(&self) -> bool {
        self.graph.as_deref().is_some_and(graph::Graph::shares)
    }

    /// 局面 `pos` へ進めた辺 `edge` に子を付ける。同じ鍵の節点があればそれを指す。
    /// 呼ぶ前に節点の上限に達していないことを確かめておく。
    fn link_child(&mut self, parent: usize, edge: usize, pos: &Position) {
        debug_assert!(self.nodes.len() < self.node_limit);
        let depth = self.path.len();
        let graph = self.graph.as_mut().expect("only graph search links children after the move");
        let child = match graph.find(parent, pos, depth) {
            graph::FindResult::Existing(node) => node,
            graph::FindResult::New(keys) => {
                let node = self.nodes.len();
                self.push_node();
                self.graph.as_mut().expect("graph").record_new(node, keys);
                node
            }
        };
        self.edges[edge].child = Some(child);
    }

    /// 複数の辺から指される子へ向かう辺の価値を、子の今の価値と辺の訪問数から置き直す。
    /// 1 本の辺だけから指される子は、その子に足した差を辺と親にもそのまま伝える。
    /// どちらの場合も親の価値の和は、自身の評価と辺の価値の和に保たれる。
    fn adjust_graph_value(
        &mut self,
        parent: usize,
        edge: usize,
        depth: usize,
        correction: &mut ValueCorrection,
    ) {
        let child = self.edges[edge].child.expect("path has a child");
        // 未展開で結果も無い葉は、今回の訪問の値しか持たないので置き直さない。
        let replace = self.graph.as_deref().expect("graph").is_shared(child)
            && (self.nodes[child].expanded || self.nodes[child].outcome.is_some());
        let adjust = if replace {
            let child = &self.nodes[child];
            let value = if let Some(outcome) = child.outcome {
                f64::from(self.outcome_value(outcome, depth + 1))
            } else if self.config.outgoing_visit_stats {
                // 節点の和は着手の結果だけなので、自身の評価を 1 訪問分として加える。
                (f64::from(child.static_value) + child.value_sum) / (child.visits + 1) as f64
            } else {
                child.value_sum / child.visits as f64
            };
            let edge = &self.edges[edge];
            edge.visits as f64 * (1.0 - value) - edge.value_sum
        } else {
            -correction.graph
        };
        if adjust != 0.0 {
            self.edges[edge].value_sum += adjust;
            self.nodes[parent].value_sum += adjust;
        }
        correction.graph = adjust;
    }

    fn push_node(&mut self) {
        self.nodes.push(Node::new());
        if let Some(graph) = &mut self.graph {
            graph.push_node();
        }
        if let Some(mate) = &mut self.leaf_mate {
            mate.records.push(mate::Record::Unsearched);
        }
        if let Some(proofs) = &mut self.proofs {
            proofs.push(Proof::UNKNOWN);
        }
        if let Some(priors) = &mut self.selected_prior {
            priors.push(0.0);
        }
        if let Some(squares) = &mut self.centered_squares {
            squares.push(0.0);
        }
    }

    fn record_value(&mut self, index: usize, value: f32) {
        let node = &mut self.nodes[index];
        node.visits += 1;
        node.value_sum += f64::from(value);
        if let Some(squares) = &mut self.centered_squares {
            squares[index] += (f64::from(value) - 0.5).powi(2);
        }
    }

    fn record_leaf_value(&mut self, index: usize, value: f32) {
        if !self.config.outgoing_visit_stats {
            self.record_value(index, value);
        }
    }

    fn unvisited_value(&self, index: usize, parent_visits: u64) -> f32 {
        let node = &self.nodes[index];
        let mass = match self.config.fpu_mode {
            FpuMode::Fixed => 0.0,
            FpuMode::Cumulative => self.selected_prior.as_ref().expect("cumulative FPU")[index],
            FpuMode::Visited => self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .filter(|edge| edge.visits > 0)
                .map(|edge| edge.prior)
                .sum(),
        };
        self.config.fpu_value(
            index,
            node.visits,
            parent_visits,
            node.value_sum,
            node.static_value,
            mass,
        )
    }

    fn exploration_scale(&self, index: usize, parent_visits: u64) -> f32 {
        let node = &self.nodes[index];
        self.config.puct_scale(
            index,
            parent_visits,
            node.visits,
            node.value_sum,
            self.centered_squares
                .as_ref()
                .filter(|_| self.config.stdev_scale > 0.0)
                .map(|squares| squares[index]),
        )
    }

    /// 直列の探索で、時計の予算から見積もった残り訪問数を根の手の除外のために更新する。
    fn update_futile_time_visits(&mut self, budget: &ClockLimits, elapsed: Duration) {
        if self.config.futile_visits_threshold_milli == 0 {
            return;
        }
        let work = (
            self.nodes[0].visits - self.inherited_visits,
            elapsed.saturating_sub(self.search_delay),
        );
        self.futile_time_visits = budget.visits_left_by_time(elapsed, work);
    }

    fn select(&mut self, index: usize) -> usize {
        self.select_edge(index, &NoReservations).unwrap_or(self.nodes[index].first_edge)
    }

    /// PUCT の値が最大の辺を返す。全ての子が勝ち確定か予約で降りられないときは `None`。
    fn select_edge(&mut self, index: usize, reservations: &impl Reservations) -> Option<usize> {
        if index == 0
            && (self.config.root_forced_visits_coeff > 0.0 || self.root_prior_boost.is_some())
            && self.root_exploration_enabled
        {
            self.select_puct::<true>(index, reservations)
        } else {
            self.select_puct::<false>(index, reservations)
        }
    }

    fn select_puct<const TRAINING_ROOT: bool>(
        &mut self,
        index: usize,
        reservations: &impl Reservations,
    ) -> Option<usize> {
        let node = &self.nodes[index];
        debug_assert!(
            self.config.fpu_mode == FpuMode::Visited
                || self.edges[node.first_edge..node.first_edge + node.edge_count]
                    .windows(2)
                    .all(|pair| pair[0].prior.total_cmp(&pair[1].prior).is_ge()),
            "PUCT requires descending priors"
        );
        let parent_visits = node.visits + u64::from(reservations.node(index));
        let scale = self.exploration_scale(index, parent_visits);
        let unvisited = self.unvisited_value(index, parent_visits);
        let virtual_loss = self.config.uses_virtual_loss();
        let mut selected = None;
        let mut maximum = f32::NEG_INFINITY;
        let mut forced = None;
        let mut boosted = None;
        let mut boosted_max = f32::NEG_INFINITY;
        if TRAINING_ROOT && let Some(boost) = &mut self.root_prior_boost {
            boost.changed_choice = false;
        }
        let total_children = if TRAINING_ROOT && self.config.root_forced_visits_coeff > 0.0 {
            self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .map(|e| e.visits)
                .sum::<u64>()
                + u64::from(reservations.node(index))
        } else {
            0
        };
        let staged = !TRAINING_ROOT && self.config.staged_expansion;
        let scan = if staged {
            node.edge_count.min(usize::from(node.touched_end))
        } else if TRAINING_ROOT || self.config.fpu_mode == FpuMode::Visited || !scale.is_finite() {
            node.edge_count
        } else {
            puct_scan_len(node.edge_count, node.touched_end)
        };
        let power = self.config.root_policy_power(index == 0, || {
            if node.visits > 0 {
                (node.value_sum / node.visits as f64) as f32
            } else {
                node.static_value
            }
        });
        let mut seats = staged.then(|| {
            let next = self.edges.get(node.first_edge + scan).map_or(0.0, |edge| edge.prior);
            StagedSeats::new(next, power)
        });
        let tempered = TemperedPriors::new(
            !staged,
            power,
            self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .map(|e| e.prior),
        );
        let futile = (!TRAINING_ROOT
            && index == 0
            && self.config.futile_visits_threshold_milli > 0)
            .then(|| {
                let left = self
                    .futile_time_visits
                    .min(self.futile_visit_limit.saturating_sub(node.visits));
                let max_visits = self.edges[node.first_edge..node.first_edge + node.edge_count]
                    .iter()
                    .map(|edge| edge.visits)
                    .max()
                    .unwrap_or(0);
                (left, max_visits, self.config.futile_visits_threshold_milli)
            });
        let mut pruned = None;
        let mut pruned_max = f32::NEG_INFINITY;
        let mut selections = 0;
        let mut waiting = false;
        for (offset, edge) in self.edges[node.first_edge..node.first_edge + scan].iter().enumerate()
        {
            let edge_index = node.first_edge + offset;
            let inflight = reservations.edge(edge_index);
            if let Some(seats) = &mut seats {
                seats.add(edge.prior);
                selections += edge.visits + u64::from(inflight);
            }
            if let Some(child) = edge.child {
                let child_node = &self.nodes[child];
                if !self.config.discard_pending_leaf_collisions
                    && (reservations.blocked(child)
                        || (!child_node.expanded
                            && child_node.outcome.is_none()
                            && if self.config.outgoing_visit_stats && !self.shares_nodes() {
                                inflight > 0
                            } else {
                                reservations.node(child) > 0
                            }))
                {
                    waiting = true;
                    continue;
                }
                if child_node.outcome == Some(Outcome::Loss) {
                    return Some(edge_index);
                }
                if child_node.outcome == Some(Outcome::Win) {
                    continue;
                }
            }
            let q = edge_value(edge.visits, edge.value_sum, inflight, virtual_loss, unvisited);
            let score = puct_score(q, scale, tempered.prior(edge.prior), edge.visits, inflight);
            if TRAINING_ROOT {
                if forced.is_none()
                    && (edge.visits > 0 || inflight > 0)
                    && ((edge.visits + u64::from(inflight)) as f64)
                        < (f64::from(edge.prior)
                            * total_children as f64
                            * self.config.root_forced_visits_coeff)
                            .sqrt()
                {
                    forced = Some(edge_index);
                }
                if let Some(boost) = &mut self.root_prior_boost {
                    let boosted_score = if boost.rng.random_range(0..1000u16)
                        < self.config.root_prior_boost_permille
                    {
                        puct_score(q, scale, (edge.prior + 1.0) / 2.0, edge.visits, inflight)
                    } else {
                        score
                    };
                    if boosted_score > boosted_max {
                        boosted_max = boosted_score;
                        boosted = Some(edge_index);
                    }
                }
            }
            if let Some((left, max_visits, threshold)) = futile
                && futile_visits(edge.visits, max_visits, left, threshold)
            {
                if score > pruned_max {
                    pruned_max = score;
                    pruned = Some(edge_index);
                }
                continue;
            }
            if score > maximum {
                maximum = score;
                selected = Some(edge_index);
            }
        }
        let unvisited_futile = futile.is_some_and(|(left, max_visits, threshold)| {
            futile_visits(0, max_visits, left, threshold)
        });
        if let Some(seats) = &seats
            && scan < node.edge_count
            && ((seats.due(selections) && !unvisited_futile)
                || (selected.is_none() && pruned.is_none() && !waiting))
        {
            selected = Some(node.first_edge + scan);
        }
        if selected.is_none() {
            selected = pruned;
        }
        if TRAINING_ROOT {
            if let Some(edge) = forced {
                selected = Some(edge);
            } else if let Some(boost) = &mut self.root_prior_boost {
                boost.changed_choice = boosted != selected;
                selected = boosted;
            }
        }
        if let (Some(priors), Some(edge)) = (&mut self.selected_prior, selected) {
            priors[index] += self.edges[edge].prior;
        }
        selected
    }

    fn propagate_outcome(&mut self, index: usize) {
        let node = &self.nodes[index];
        // 詰みを証明した節点は、子からの数え直しで証明の手数を上書きしない。
        if !node.expanded || node.edge_count == 0 || self.mate_move(index).is_some() {
            return;
        }
        let children =
            self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .map(|edge| {
                    edge.child.map_or((None, Proof::UNKNOWN), |child| {
                        (
                            self.nodes[child].outcome,
                            self.proofs.as_ref().map_or(Proof::UNKNOWN, |proofs| proofs[child]),
                        )
                    })
                });
        let (proof, outcome) = propagated_outcome(&self.config, self.proofs.is_some(), children);
        if let Some(proofs) = &mut self.proofs {
            proofs[index] = proof;
        }
        if let Some(outcome) = outcome {
            self.nodes[index].outcome = outcome;
        }
    }

    fn lines_converge(&self, position: &mut Position, first: usize, second: usize) -> bool {
        View::serial(self).lines_converge(position, EdgeRef::Serial(first), EdgeRef::Serial(second))
    }

    #[cfg(test)]
    fn best_edge(&self, index: usize) -> Option<usize> {
        View::serial(self).best_edge(NodeRef::Serial(index)).map(EdgeRef::serial)
    }

    #[cfg(test)]
    fn random_edge(&self, index: usize, ply: i32, draw: impl FnOnce() -> f64) -> Option<usize> {
        View::serial(self)
            .random_edge(NodeRef::Serial(index), ply, draw)
            .map(EdgeRef::serial)
    }
}

impl Config {
    fn uses_virtual_loss(&self) -> bool {
        self.virtual_loss || self.outgoing_visit_stats || self.discard_pending_leaf_collisions
    }

    /// 根の事前確率に掛ける指数。勝率が低い根ほど温度の効きが強い。
    fn root_policy_power(&self, root: bool, win_rate: impl FnOnce() -> f32) -> f32 {
        if !root || self.root_expansion_temperature == 1.0 {
            return 1.0;
        }
        let w = win_rate().clamp(0.0, 1.0);
        w + (1.0 - w) / self.root_expansion_temperature
    }

    fn tracks_value_squares(&self) -> bool {
        self.stdev_scale > 0.0
            || (self.best_move_mode == BestMoveMode::LowerConfidenceBound
                && self.best_lcb_spread == LcbSpread::Measured)
    }

    fn fpu_value(
        &self,
        index: usize,
        visits: u64,
        parent_visits: u64,
        sum: f64,
        static_value: f32,
        mass: f32,
    ) -> f32 {
        if self.fpu_mode == FpuMode::Fixed {
            return 0.5;
        }
        let visits = if self.outgoing_visit_stats {
            parent_visits
        } else {
            visits
        };
        let mean = if visits > 0 {
            (sum / visits as f64) as f32
        } else if self.outgoing_visit_stats {
            0.0
        } else {
            static_value
        };
        let reduction = if index == 0 {
            self.root_fpu_reduction
        } else {
            self.fpu_reduction
        };
        let value = mean - reduction * mass.sqrt();
        if self.fpu_mode == FpuMode::Cumulative {
            value.max(0.0)
        } else {
            value
        }
    }

    fn puct_scale(
        &self,
        index: usize,
        parent_visits: u64,
        visits: u64,
        sum: f64,
        squares: Option<f64>,
    ) -> f32 {
        let coefficient = if index == 0 && self.root_has_own_cpuct {
            self.root_cpuct_log.coefficient(self.root_cpuct, parent_visits)
        } else {
            self.cpuct_log.coefficient(self.cpuct, parent_visits)
        };
        let scale = coefficient * (parent_visits.max(1) as f64).sqrt() as f32;
        let Some(squares) = squares.filter(|_| visits > 1) else {
            return scale;
        };
        let n = visits as f64;
        // 効用ゼロは勝率 0.5。事前重みを含む分母の自由度補正にもこの原点を使う。
        let mean_sq = (sum / n - 0.5).powi(2);
        let prior = f64::from(self.stdev_prior);
        let weight = f64::from(self.stdev_prior_weight);
        let variance = ((mean_sq + prior.powi(2)) * weight + squares.max(mean_sq * n))
            / (weight + n - 1.0)
            - mean_sq;
        scale
            * (1.0 + f64::from(self.stdev_scale) * (variance.max(0.0).sqrt() / prior - 1.0)) as f32
    }
}

fn edge_value(visits: u64, sum: f64, pending: u32, virtual_loss: bool, fpu: f32) -> f32 {
    let count = visits as f64
        + if virtual_loss {
            f64::from(pending)
        } else {
            0.0
        };
    if count == 0.0 {
        fpu
    } else {
        (sum / count) as f32
    }
}

fn puct_score(q: f32, scale: f32, prior: f32, visits: u64, pending: u32) -> f32 {
    q + scale * prior / (1.0 + visits as f32 + pending as f32)
}

fn propagated_outcome(
    config: &Config,
    track_proofs: bool,
    children: impl Iterator<Item = (Option<Outcome>, Proof)>,
) -> (Proof, Option<Option<Outcome>>) {
    let mut proof = Proof {
        lower: -1,
        upper: -1,
        distance: 0,
    };
    let mut shortest_win = u16::MAX;
    let mut longest_loss = 0;
    let mut direct = -1;
    let mut all_known = true;
    for (outcome, child) in children {
        if !config.outcome_bounds {
            match outcome {
                Some(Outcome::Loss) if !track_proofs => {
                    return (Proof::UNKNOWN, Some(Some(Outcome::Win)));
                }
                Some(Outcome::Loss) => direct = 1,
                Some(Outcome::Draw) => direct = direct.max(0),
                Some(Outcome::Win) => (),
                None => all_known = false,
            }
        }
        if track_proofs {
            let child = child.at_node(outcome);
            proof.lower = proof.lower.max(-child.upper);
            proof.upper = proof.upper.max(-child.lower);
            if child.upper == -1 {
                shortest_win = shortest_win.min(child.distance + 1);
            }
            if child.lower == 1 {
                longest_loss = longest_loss.max(child.distance + 1);
            }
        }
    }
    if track_proofs {
        proof.distance = if proof.lower == 1 {
            shortest_win
        } else {
            longest_loss
        };
    } else {
        proof = Proof::UNKNOWN;
    }
    let exact = if config.outcome_bounds {
        (proof.lower == proof.upper).then_some(proof.lower)
    } else {
        (direct == 1 || all_known)
            .then_some(direct)
            .filter(|&exact| exact != 0 || config.draw_value_mode != DrawValueMode::Mover)
    };
    let outcome = exact.map(|exact| match exact {
        1 => Some(Outcome::Win),
        -1 => Some(Outcome::Loss),
        _ if config.draw_value_mode != DrawValueMode::Mover => Some(Outcome::Draw),
        _ => None,
    });
    (proof, outcome)
}

#[cfg(test)]
mod tests;
