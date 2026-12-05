//! 単一 worker の policy/value Monte Carlo 木探索。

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
mod history;
mod mate;
use mate::LeafMateSearch;
pub use mate::{
    RootMateSearch, mate_line_valid_for_game, mate_line_valid_until, short_mate_for_game,
};
mod reuse;
pub use history::History;

/// 現在の手番から見た、ルールまたは木全体から確定した結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Draw,
}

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
    dlshogi_repetition: bool,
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
    if rules.dlshogi_repetition {
        if depth != 0 {
            let outcome = if pos.game_ply() > rules.max_game_ply {
                Some(Outcome::Draw)
            } else {
                history.dlshogi_repetition(pos)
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
    Ceres,
}

/// 探索前に固定する設定。
#[derive(Debug, Clone)]
pub struct Config {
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
    /// 非根の葉で dlshogi と同じ範囲と順序で反復・持駒の優劣を判定する。
    pub dlshogi_repetition: bool,
    /// PUCT の事前確率に掛ける係数。
    pub cpuct: f32,
    /// 未訪問手の価値の方式。
    pub fpu_mode: FpuMode,
    /// 親統計に自身の評価を含めず、FPU の平均には仮訪問を含める。
    pub dlshogi_parent_stats: bool,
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
    /// Node / edge arena に確保する上限 MiB。
    pub tree_memory_mb: usize,
    /// 持ち越す節点数の上限。0 は木の容量まで。
    pub reuse_subtree_max_nodes: usize,
    /// 開始局面のキーと着手列で照合し、arena の半分を超える部分木も持ち越す。
    pub dlshogi_subtree_reuse: bool,
    /// 同期推論へまとめる葉の上限。1 は従来の scalar 探索。
    pub batch_size: usize,
    /// 木のノード数に対する収集幅の上限（百分率、0 で無効）。
    pub batch_tree_percent: u8,
    /// 一回の simulation の最大深さ。
    pub max_depth: usize,
    /// 開始局面以前を含む総手数の引き分け上限。
    pub max_game_ply: i32,
    /// 未展開の葉で使う df-pn のノード数上限。0 で無効。
    pub leaf_dfpn_nodes_limit: u32,
    /// 根以外の未展開の葉で調べる詰みの手数上限。0 で無効、ほかは 1・3・5。
    pub leaf_mate_plies: u8,
    /// 入玉宣言のルール。
    pub entering_king_rule: EnteringKingRule,
}

impl Config {
    /// 終局判定と詰み証明で共通に使うルールを取り出す。
    pub fn terminal_rules(&self) -> TerminalRules {
        TerminalRules {
            max_game_ply: self.max_game_ply,
            entering_king_rule: self.entering_king_rule,
            hand_repetition: self.hand_repetition,
            twofold_repetition: self.twofold_repetition,
            dlshogi_repetition: self.dlshogi_repetition,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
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
            draw_value_mode: DrawValueMode::Fixed,
            generate_all_legal_moves: true,
            virtual_loss: false,
            discard_pending_leaf_collisions: false,
            batch_tree_percent: 0,
            immediate_cache_hits: false,
            immediate_known_leaves: false,
            mover_draw_values: [0.5; 2],
            root_draw_values: [0.5; 2],
            hand_repetition: HandRepetitionMode::Disabled,
            twofold_repetition: false,
            dlshogi_repetition: false,
            cpuct: 1.5,
            fpu_mode: FpuMode::Fixed,
            dlshogi_parent_stats: false,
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
            tree_memory_mb: 16,
            reuse_subtree_max_nodes: 0,
            dlshogi_subtree_reuse: false,
            batch_size: 1,
            max_depth: 128,
            max_game_ply: 512,
            leaf_dfpn_nodes_limit: 0,
            leaf_mate_plies: 0,
            entering_king_rule: EnteringKingRule::Point27,
        }
    }
}

/// 完了した simulation の上限と、探索開始後の時間上限。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 完了した simulation の最大回数。0 は推論せず合法手を返す。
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
            return self.limits.time.is_some_and(|time| search_elapsed(start) >= time);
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
                .saturating_sub(u64::from(!search.config.dlshogi_parent_stats))
                .saturating_sub(sample.total)
                >= clock.distribution.interval.max(1)
            && sample.update(self, clock, edges, elapsed)
        {
            return true;
        }
        let expired = self.clock_expired(
            elapsed,
            edges,
            &search.nodes,
            (search.inherited_visits > 0 || !search.search_delay.is_zero()).then_some((
                root.visits - search.inherited_visits,
                elapsed.saturating_sub(search.search_delay),
            )),
            |a, b| search.lines_converge(position, root.first_edge + a, root.first_edge + b),
        );
        if clock.extend
            && self.clock.is_some_and(|c| !c.extend)
            && let Some(sample) = &mut search.distribution_sample
        {
            sample.extended = true;
        }
        expired
    }

    fn clock_expired(
        &mut self,
        elapsed: Duration,
        edges: &[Edge],
        nodes: &[Node],
        work: Option<(u64, Duration)>,
        converge: impl FnOnce(usize, usize) -> bool,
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
            let rank = edge.outcome_rank(nodes);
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
}

#[derive(Clone, Copy)]
struct Node {
    terminal_scope: TerminalScope,
    first_edge: usize,
    edge_count: usize,
    expanded: bool,
    visits: u64,
    value_sum: f64,
    static_value: f32,
    outcome: Option<Outcome>,
    declaration_move: Move,
}

impl Node {
    fn new() -> Self {
        Self {
            terminal_scope: TerminalScope::Position,
            first_edge: 0,
            edge_count: 0,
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

fn opening_draw() -> f64 {
    #[cfg(test)]
    if let Some(draw) = tests::OPENING_DRAW.get() {
        return draw;
    }
    rand::random()
}

impl Edge {
    fn outcome_rank(&self, nodes: &[Node]) -> u8 {
        match self.child.and_then(|child| nodes[child].outcome) {
            Some(Outcome::Loss) => 2,
            None | Some(Outcome::Draw) => 1,
            Some(Outcome::Win) => 0,
        }
    }

    fn stats(&self, nodes: &[Node]) -> RootMoveStats {
        RootMoveStats {
            mv: self.mv,
            visits: self.visits,
            prior: self.prior,
            new_visits: self.visits,
            value: match self.child.and_then(|i| nodes[i].outcome) {
                Some(Outcome::Loss) => Some(1.0),
                Some(Outcome::Win) => Some(0.0),
                _ => (self.visits > 0).then(|| (self.value_sum / self.visits as f64) as f32),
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
    next_start: Option<Instant>,
    ponder_deadline: Option<Arc<OnceLock<Option<Instant>>>>,
    continue_ponder: bool,
    previous_root: Option<(u64, History)>,
    inherited_visits: u64,
    inherited_edge_visits: Vec<u64>,
    search_delay: Duration,
    reuse_counts: reuse::Counts,
    root_side: Color,
    distribution_sample: Option<Box<DistributionSample>>,
    config: Config,
    variation_count: usize,
    nodes: Vec<Node>,
    proofs: Option<Vec<Proof>>,
    leaf_mate: Option<LeafMateSearch>,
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
            (1..=65536).contains(&config.tree_memory_mb),
            "tree memory must be 1..=65536 MiB"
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
        let bytes = config.tree_memory_mb * 1024 * 1024;
        let node_limit = bytes / 4 / size_of::<Node>();
        let edge_limit = (bytes - node_limit * size_of::<Node>()) / size_of::<Edge>();
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(node_limit)?;
        let mut edges = Vec::new();
        edges.try_reserve_exact(edge_limit)?;
        let mut path = Vec::new();
        path.try_reserve_exact(config.max_depth)?;
        let mut selected_prior = (config.fpu_mode == FpuMode::Cumulative).then(Vec::new);
        if let Some(priors) = &mut selected_prior {
            priors.try_reserve_exact(node_limit)?;
        }
        let mut centered_squares = (config.stdev_scale > 0.0).then(Vec::new);
        if let Some(squares) = &mut centered_squares {
            squares.try_reserve_exact(node_limit)?;
        }
        let mut proofs = (config.outcome_bounds || config.prefer_mate_distance).then(Vec::new);
        if let Some(proofs) = &mut proofs {
            proofs.try_reserve_exact(node_limit)?;
        }
        Ok(Self {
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
            leaf_mate: LeafMateSearch::new(
                config.leaf_dfpn_nodes_limit,
                config.leaf_mate_plies,
                node_limit,
            )?,
            next_generation: None,
            next_start: None,
            ponder_deadline: None,
            continue_ponder: false,
            previous_root: None,
            inherited_visits: 0,
            inherited_edge_visits: Vec::new(),
            search_delay: Duration::ZERO,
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
        })
    }

    /// batch 推論用に別途確保した buffer と予約 metadata の bytes。tree arena は含まない。
    pub fn batch_workspace_bytes(&self) -> usize {
        self.batch.as_ref().map_or(0, batch::Workspace::allocated_bytes)
            + self.overlap.as_deref().map_or(0, batch::OverlapWorkspace::allocated_bytes)
    }

    /// 2 以上なら途中経過と最終結果に複数の読み筋を含める。
    pub fn set_variation_count(&mut self, count: usize) {
        self.variation_count = count;
    }

    /// 根の全候補の統計を、未訪問手も含めて返す。
    pub fn root_move_stats(&self) -> impl Iterator<Item = RootMoveStats> + '_ {
        self.nodes.first().into_iter().flat_map(|root| {
            (root.first_edge..root.first_edge + root.edge_count).map(|i| self.root_stats(i))
        })
    }

    /// 根を展開したときに評価器が返した手番側の勝率。
    pub fn root_static_value(&self) -> Option<f32> {
        self.nodes.first().filter(|root| root.expanded).map(|root| root.static_value)
    }

    /// 根の全候補について着手、事前確率、実訪問数、手番側の平均値を返す。
    pub fn root_move_diagnostics(
        &self,
    ) -> impl Iterator<Item = (Move, f32, u64, Option<f64>)> + '_ {
        self.nodes.first().into_iter().flat_map(|root| {
            self.edges[root.first_edge..root.first_edge + root.edge_count]
                .iter()
                .map(|edge| {
                    (
                        edge.mv,
                        edge.prior,
                        edge.visits,
                        (edge.visits > 0).then(|| edge.value_sum / edge.visits as f64),
                    )
                })
        })
    }

    fn root_stats(&self, index: usize) -> RootMoveStats {
        let mut stats = self.edges[index].stats(&self.nodes);
        stats.new_visits -= self
            .inherited_edge_visits
            .get(index - self.nodes[0].first_edge)
            .copied()
            .unwrap_or(0);
        stats
    }

    /// 現在の根で実際に訪問した候補手と完了訪問数を返す。
    pub fn root_move_visits(&self) -> impl Iterator<Item = (Move, u64)> + '_ {
        self.nodes.first().into_iter().flat_map(|root| {
            self.edges[root.first_edge..root.first_edge + root.edge_count]
                .iter()
                .filter(|edge| edge.visits > 0)
                .map(|edge| (edge.mv, edge.visits))
        })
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

    /// 次の部分木の詰め直し中に ponderhit が届いた場合、その期限までに打ち切る。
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
        let start = self.next_start.take();
        let ponder_deadline = self.ponder_deadline.take();
        let continuing = std::mem::take(&mut self.continue_ponder);
        let mut budget = limits.into();
        let generation = self.next_generation.take();
        let previous = self.previous_root.take();
        ensure!(history.matches(position), "history does not end at the root position");
        if let Some(clock) = budget.clock {
            ensure!(
                !(clock.early_stop && self.config.best_move_mode == BestMoveMode::Ceres),
                "Ceres best move selection is incompatible with VisitLeadEarlyStop"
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
        let retained = generation.is_some_and(|id| {
            if continuing
                && previous.as_ref().is_some_and(|(old, h)| {
                    *old == id && h.len() == history.len() && history.continues(h)
                })
            {
                return true;
            }
            self.restore_root(previous, id, history, || {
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
            })
        });
        // 非根の規則で閉じた葉が根になったら、確定値と訪問統計を捨てて終局判定をやり直す。
        let retained = retained
            && self.nodes[0].terminal_scope != TerminalScope::NonRoot
            && self.remember_edge_visits();
        if !retained {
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
            self.push_node();
        }
        self.inherited_visits = self.nodes[0].visits;
        budget.limits.visits = budget.limits.visits.saturating_add(self.inherited_visits);
        self.path.clear();
        self.evaluations = 0;
        let mut legal = MoveList::new();
        self.generate_moves(position, &mut legal);
        if self.nodes[0].outcome.is_none() {
            self.set_terminal(0, position, history, legal.is_empty());
        }
        if retained && let Some(sample) = &mut self.distribution_sample {
            let root = &self.nodes[0];
            for (slot, edge) in sample
                .visits
                .iter_mut()
                .zip(&self.edges[root.first_edge..root.first_edge + root.edge_count])
            {
                *slot = edge.visits;
                sample.total += edge.visits;
            }
        }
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
        let mut memory_full = false;
        let can_batch = self.config.batch_size > 1
            && budget.limits.visits > self.inherited_visits
            && self.nodes[0].outcome.is_none()
            && !stop.load(Ordering::Relaxed)
            && !budget.polling_limit().is_some_and(|time| search_elapsed(start) >= time);
        let overlap = can_batch
            .then(|| evaluator.inference_slots().map(|slots| slots.layout()))
            .flatten();
        let batch = (can_batch && overlap.is_none())
            .then(|| evaluator.encoded_batch_capacity().zip(evaluator.input_format()))
            .flatten()
            .filter(|(capacity, _)| *capacity > 1);
        if let Some((slots, format, capacity)) = overlap {
            let capacity = capacity.min(self.config.batch_size);
            self.batch = None;
            let mut workspace = match self.overlap.take() {
                Some(workspace) if workspace.matches(slots, format, capacity) => workspace,
                _ => Box::new(batch::OverlapWorkspace::new(slots, format, capacity, self)?),
            };
            memory_full = workspace.run(
                self,
                position,
                history,
                evaluator,
                batch::Control {
                    budget,
                    stop,
                    start,
                    history_len: initial_history_len,
                },
                &mut progress,
            )?;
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
                batch::Control {
                    budget,
                    stop,
                    start,
                    history_len: initial_history_len,
                },
                &mut progress,
            );
            #[cfg(not(feature = "lazy-batch-metadata"))]
            {
                self.batch = Some(workspace);
            }
            // 部分確保で capacity と bytes が未同期になった workspace を公開しない。
            #[cfg(feature = "lazy-batch-metadata")]
            if result.is_ok() {
                self.batch = Some(workspace);
            }
            memory_full = result?;
        } else {
            while self.nodes[0].visits < budget.limits.visits
                && self.nodes[0].outcome.is_none()
                && !stop.load(Ordering::Relaxed)
                && !budget.expired(self, position, start)
            {
                let simulation = self.simulate(
                    position,
                    history,
                    evaluator,
                    Some(mate::ProbeControl {
                        stop,
                        clock: Some((start, &budget)),
                    }),
                );
                match simulation? {
                    Simulation::Visited => (),
                    Simulation::Interrupted => continue,
                    Simulation::MemoryFull => {
                        memory_full = true;
                        break;
                    }
                }
                progress(self);
            }
        }
        if !memory_full || !self.config.dlshogi_subtree_reuse {
            self.previous_root = generation.map(|id| (id, history.clone()));
        }
        let best = self.final_edge(0, position.game_ply());
        Ok(self.snapshot_with_best(fallback, memory_full, best))
    }

    /// 根で指定手を指した後の読み筋を返す。未探索の応手なら空になる。
    pub fn reply_variation(&self, mv: Move) -> Vec<Move> {
        let Some(child) = self.child_after(0, mv) else {
            return Vec::new();
        };
        if let Some(first) = self.mate_move(child) {
            return vec![first];
        }
        let declaration = self.nodes[child].declaration_move;
        if declaration != Move::NONE {
            return vec![declaration];
        }
        self.variation(self.best_edge(child))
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
        if let Some(first) = self.child_after(0, mv).and_then(|i| self.mate_move(i)) {
            return (first, Some(1.0), vec![first]);
        }
        let best = self
            .child_after(0, mv)
            .and_then(|child| self.final_edge(child, position.game_ply()));
        let pv = self.variation(best);
        (
            pv.first().copied().unwrap_or(fallback),
            best.and_then(|i| self.edges[i].stats(&self.nodes).value),
            pv,
        )
    }

    fn child_after(&self, index: usize, mv: Move) -> Option<usize> {
        let node = self.nodes.get(index)?;
        self.edges[node.first_edge..node.first_edge + node.edge_count]
            .iter()
            .find(|edge| edge.mv == mv)?
            .child
    }

    fn variation(&self, mut next: Option<usize>) -> Vec<Move> {
        let mut pv = Vec::new();
        for _ in 0..self.config.max_depth {
            let Some(edge) = next else {
                break;
            };
            let edge = &self.edges[edge];
            pv.push(edge.mv);
            if let Some(first) = edge.child.and_then(|i| self.mate_move(i)) {
                pv.push(first);
                break;
            }
            next = edge.child.and_then(|child| self.best_edge(child));
        }
        pv
    }

    fn snapshot(&self, fallback: Move, memory_full: bool) -> SearchResult {
        self.snapshot_with_best(fallback, memory_full, self.best_edge(0))
    }

    fn snapshot_with_best(
        &self,
        fallback: Move,
        memory_full: bool,
        best: Option<usize>,
    ) -> SearchResult {
        let root = &self.nodes[0];
        let best_move_value = best
            .filter(|_| root.declaration_move == Move::NONE)
            .and_then(|i| self.edges[i].stats(&self.nodes).value);
        let pv = self.mate_move(0).map_or_else(|| self.variation(best), |first| vec![first]);
        let best_move = if root.declaration_move != Move::NONE {
            root.declaration_move
        } else if root.outcome == Some(Outcome::Loss) && root.edge_count == 0 {
            Move::NONE
        } else {
            pv.first().copied().unwrap_or(fallback)
        };
        SearchResult {
            variations: if self.variation_count > 1 && root.declaration_move == Move::NONE {
                let mut indices: Vec<_> = (root.first_edge..root.first_edge + root.edge_count)
                    .filter(|&i| Some(i) != best)
                    .collect();
                indices.sort_by(|&a, &b| self.compare_edges(b, a));
                best.into_iter()
                    .chain(indices)
                    .take(self.variation_count)
                    .map(|i| (self.root_stats(i), self.variation(Some(i))))
                    .collect()
            } else {
                Vec::new()
            },
            best_move_value,
            best_move,
            value: root.outcome.map(|outcome| self.outcome_value(outcome, 0)).unwrap_or_else(
                || {
                    if root.visits == 0 {
                        0.5
                    } else {
                        (root.value_sum / root.visits as f64) as f32
                    }
                },
            ),
            visits: root.visits - self.inherited_visits,
            evaluations: self.evaluations,
            outcome: root.outcome,
            pv,
            hashfull: ((self.edges.len() * 1000 / self.edge_limit)
                .max(self.nodes.len() * 1000 / self.node_limit)) as u32,
            memory_full,
        }
    }

    fn outcome_value(&self, outcome: Outcome, depth: usize) -> f32 {
        let side = if depth.is_multiple_of(2) {
            self.root_side
        } else {
            !self.root_side
        };
        match outcome {
            Outcome::Win => 1.0,
            Outcome::Loss => 0.0,
            Outcome::Draw => match self.config.draw_value_mode {
                DrawValueMode::Fixed => 0.5,
                DrawValueMode::Mover if depth == 0 => self.config.mover_draw_values[side.index()],
                DrawValueMode::Mover => 1.0 - self.config.mover_draw_values[(!side).index()],
                DrawValueMode::Root => {
                    let value = self.config.root_draw_values[self.root_side.index()];
                    if side == self.root_side {
                        value
                    } else {
                        1.0 - value
                    }
                }
            },
        }
    }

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
        let node = &mut self.nodes[index];
        node.terminal_scope = terminal.scope;
        if !terminal.leaf_value_only {
            node.outcome = terminal.outcome;
            node.declaration_move = terminal.declaration_move;
        }
        terminal.outcome.map(|o| self.outcome_value(o, depth))
    }

    fn simulate(
        &mut self,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        control: Option<mate::ProbeControl<'_>>,
    ) -> Result<Simulation> {
        let history_len = history.len();
        self.path.clear();
        let result = self.descend(pos, history, evaluator, control);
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
                let max = priors.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let mut sum = 0.0;
                for p in priors.iter_mut() {
                    *p = ((*p - max) / self.config.temperature).exp();
                    sum += *p;
                }
                let first_edge = self.edges.len();
                for (&mv, &prior) in legal.iter().zip(priors.iter()) {
                    self.edges.push(Edge {
                        mv,
                        prior: prior / sum,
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
                self.edges[edge_index].child = Some(self.nodes.len());
                self.push_node();
            }
            let mv = self.edges[edge_index].mv;
            pos.do_move(mv, pos.gives_check(mv));
            history.push(pos);
            self.path.push(edge_index);
            index = self.edges[edge_index].child.expect("child was initialized");
        };
        if let Some(boost) = &mut self.root_prior_boost
            && boost.changed_choice
            && let Some(&edge) = self.path.first()
        {
            boost.extra_visits[edge - self.nodes[0].first_edge] += 1;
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
        if self.config.dlshogi_parent_stats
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

    fn push_node(&mut self) {
        self.nodes.push(Node::new());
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
        if !self.config.dlshogi_parent_stats {
            self.record_value(index, value);
        }
    }

    fn unvisited_value(&self, index: usize, parent_visits: u64) -> f32 {
        let node = &self.nodes[index];
        let mass = match self.config.fpu_mode {
            FpuMode::Fixed => return 0.5,
            FpuMode::Cumulative => self.selected_prior.as_ref().expect("cumulative FPU")[index],
            FpuMode::Visited => self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .filter(|e| e.visits > 0)
                .map(|e| e.prior)
                .sum(),
        };
        let visits = if self.config.dlshogi_parent_stats {
            parent_visits
        } else {
            node.visits
        };
        let mean = if visits > 0 {
            (node.value_sum / visits as f64) as f32
        } else if self.config.dlshogi_parent_stats {
            0.0
        } else {
            node.static_value
        };
        let reduction = if index == 0 {
            self.config.root_fpu_reduction
        } else {
            self.config.fpu_reduction
        };
        let value = mean - reduction * mass.sqrt();
        if self.config.fpu_mode == FpuMode::Cumulative {
            value.max(0.0)
        } else {
            value
        }
    }

    fn exploration_scale(&self, index: usize, visits: u64) -> f32 {
        let c = &self.config;
        let coefficient = if index == 0 && c.root_has_own_cpuct {
            c.root_cpuct_log.coefficient(c.root_cpuct, visits)
        } else {
            c.cpuct_log.coefficient(c.cpuct, visits)
        };
        let scale = coefficient * (visits.max(1) as f64).sqrt() as f32;
        let Some(squares) = &self.centered_squares else {
            return scale;
        };
        let node = &self.nodes[index];
        if node.visits <= 1 {
            return scale;
        }
        let n = node.visits as f64;
        // 効用ゼロは勝率 0.5。事前重みを含む分母の自由度補正にもこの原点を使う。
        let mean_sq = (node.value_sum / n - 0.5).powi(2);
        let prior = f64::from(c.stdev_prior);
        let weight = f64::from(c.stdev_prior_weight);
        let variance = ((mean_sq + prior.powi(2)) * weight + squares[index].max(mean_sq * n))
            / (weight + n - 1.0)
            - mean_sq;
        scale * (1.0 + f64::from(c.stdev_scale) * (variance.max(0.0).sqrt() / prior - 1.0)) as f32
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
        let parent_visits = node.visits + u64::from(reservations.node(index));
        let scale = self.exploration_scale(index, parent_visits);
        let unvisited = self.unvisited_value(index, parent_visits);
        let virtual_loss = self.config.virtual_loss
            || self.config.dlshogi_parent_stats
            || self.config.discard_pending_leaf_collisions;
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
        for edge_index in node.first_edge..node.first_edge + node.edge_count {
            let edge = &self.edges[edge_index];
            let inflight = reservations.edge(edge_index);
            if let Some(child) = edge.child {
                let child_node = &self.nodes[child];
                if !self.config.discard_pending_leaf_collisions
                    && (reservations.blocked(child)
                        || (!child_node.expanded
                            && child_node.outcome.is_none()
                            && if self.config.dlshogi_parent_stats {
                                inflight > 0
                            } else {
                                reservations.node(child) > 0
                            }))
                {
                    continue;
                }
                if child_node.outcome == Some(Outcome::Loss) {
                    return Some(edge_index);
                }
                if child_node.outcome == Some(Outcome::Win) {
                    continue;
                }
            }
            let q_visits = edge.visits as f64
                + if virtual_loss {
                    f64::from(inflight)
                } else {
                    0.0
                };
            let q = if q_visits == 0.0 {
                unvisited
            } else {
                (edge.value_sum / q_visits) as f32
            };
            let score = q + scale * edge.prior / (1.0 + edge.visits as f32 + inflight as f32);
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
                        q + scale * ((edge.prior + 1.0) / 2.0)
                            / (1.0 + edge.visits as f32 + inflight as f32)
                    } else {
                        score
                    };
                    if boosted_score > boosted_max {
                        boosted_max = boosted_score;
                        boosted = Some(edge_index);
                    }
                }
            }
            if score > maximum {
                maximum = score;
                selected = Some(edge_index);
            }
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
        if !node.expanded || node.edge_count == 0 {
            return;
        }
        if let Some(proofs) = &mut self.proofs {
            let mut lower = -1;
            let mut upper = -1;
            let mut shortest_win = u16::MAX;
            let mut longest_loss = 0;
            for edge in &self.edges[node.first_edge..node.first_edge + node.edge_count] {
                let child =
                    edge.child.map_or(Proof::UNKNOWN, |i| proofs[i].at_node(self.nodes[i].outcome));
                lower = lower.max(-child.upper);
                upper = upper.max(-child.lower);
                if child.upper == -1 {
                    shortest_win = shortest_win.min(child.distance + 1);
                }
                if child.lower == 1 {
                    longest_loss = longest_loss.max(child.distance + 1);
                }
            }
            proofs[index] = Proof {
                lower,
                upper,
                distance: if lower == 1 {
                    shortest_win
                } else {
                    longest_loss
                },
            };
            if self.config.outcome_bounds {
                if lower == upper {
                    self.nodes[index].outcome = match lower {
                        1 => Some(Outcome::Win),
                        -1 => Some(Outcome::Loss),
                        _ if self.config.draw_value_mode != DrawValueMode::Mover => {
                            Some(Outcome::Draw)
                        }
                        _ => None,
                    };
                }
                return;
            }
        }
        let mut all_known = true;
        let mut has_draw = false;
        for edge in &self.edges[node.first_edge..node.first_edge + node.edge_count] {
            match edge.child.and_then(|c| self.nodes[c].outcome) {
                Some(Outcome::Loss) => {
                    self.nodes[index].outcome = Some(Outcome::Win);
                    return;
                }
                Some(Outcome::Draw) => has_draw = true,
                Some(Outcome::Win) => {}
                None => all_known = false,
            }
        }
        if all_known && !(has_draw && self.config.draw_value_mode == DrawValueMode::Mover) {
            self.nodes[index].outcome = Some(if has_draw {
                Outcome::Draw
            } else {
                Outcome::Loss
            });
        }
    }

    fn lines_converge(&self, position: &mut Position, first: usize, second: usize) -> bool {
        let keys = |position: &mut Position, mut edge: usize| {
            let mut keys = [None; 2];
            let mut moves = [Move::NONE; 4];
            let mut count = 0;
            for (depth, slot) in moves.iter_mut().enumerate() {
                let current = &self.edges[edge];
                if current.visits == 0 {
                    break;
                }
                *slot = current.mv;
                position.do_move(*slot, position.gives_check(*slot));
                count += 1;
                if depth % 2 == 1 {
                    keys[depth / 2] = Some(position.key());
                }
                let Some(next) = current.child.and_then(|child| self.best_edge(child)) else {
                    break;
                };
                edge = next;
            }
            for &mv in moves[..count].iter().rev() {
                position.undo_move(mv);
            }
            keys
        };
        keys(position, first)
            .into_iter()
            .zip(keys(position, second))
            .any(|(a, b)| a.is_some() && a == b)
    }

    fn edge_key(&self, index: usize) -> (u8, i32, u64, f32) {
        let edge = &self.edges[index];
        let rank = edge.outcome_rank(&self.nodes);
        let distance = if self.config.prefer_mate_distance {
            edge.child
                .zip(self.proofs.as_ref())
                .map_or(0, |(i, proofs)| (1 - i32::from(rank)) * i32::from(proofs[i].distance))
        } else {
            0
        };
        (rank, distance, edge.visits, edge.prior)
    }

    fn final_edge(&self, index: usize, ply: i32) -> Option<usize> {
        if ply > 0
            && ply as u32 <= self.config.random_ply
            && let Some(edge) = self.random_edge(index, ply, opening_draw)
        {
            return Some(edge);
        }
        self.choose_edge(index, true)
    }

    fn random_edge(&self, index: usize, ply: i32, draw: impl FnOnce() -> f64) -> Option<usize> {
        let root = &self.nodes[index];
        let range = root.first_edge..root.first_edge + root.edge_count;
        if root.outcome.is_some()
            || range.clone().any(|i| self.edges[i].outcome_rank(&self.nodes) == 2)
        {
            return self.choose_edge(index, true);
        }
        let mut indices: Vec<_> =
            range.filter(|&i| self.edges[i].outcome_rank(&self.nodes) == 1).collect();
        indices.sort_by(|&a, &b| {
            let a = &self.edges[a];
            let b = &self.edges[b];
            b.visits.cmp(&a.visits).then_with(|| b.prior.total_cmp(&a.prior))
        });
        let first = &self.edges[*indices.first()?];
        if first.visits == 0 {
            return None;
        }
        let step = ((ply - 1) / 2) as u32;
        let reduced = |initial: u32, drop: u32| {
            (initial as f32 / 1000.0 - drop as f32 / 1000.0 * step as f32).max(0.0)
        };
        let threshold = (first.value_sum / first.visits as f64) as f32
            - reduced(self.config.random_cutoff, self.config.random_cutoff_drop);
        let temperature =
            reduced(self.config.random_temperature, self.config.random_temperature_drop).max(0.1);
        let weights = indices.iter().copied().map_while(|i| {
            let edge = &self.edges[i];
            (edge.visits > 0 && (edge.value_sum / edge.visits as f64) as f32 >= threshold)
                .then(|| (i, (edge.visits as f64).powf(f64::from(temperature.recip()))))
        });
        let mut target = draw() * weights.clone().map(|(_, w)| w).sum::<f64>();
        let mut last = None;
        for (i, weight) in weights {
            last = Some(i);
            if target < weight {
                break;
            }
            target -= weight;
        }
        last
    }

    fn best_edge(&self, index: usize) -> Option<usize> {
        self.choose_edge(index, index == 0)
    }

    fn choose_edge(&self, index: usize, final_move: bool) -> Option<usize> {
        let node = &self.nodes[index];
        let ceres = final_move
            && self.config.best_move_mode == BestMoveMode::Ceres
            && node.outcome.is_none();
        let root_q = |edge: &Edge| {
            if edge.child.is_some_and(|child| self.nodes[child].outcome == Some(Outcome::Draw)) {
                if index != 0 && self.config.draw_value_mode == DrawValueMode::Mover {
                    self.config.mover_draw_values[(!self.root_side).index()]
                } else {
                    self.outcome_value(Outcome::Draw, usize::from(index != 0))
                }
            } else {
                (edge.value_sum / edge.visits as f64) as f32
            }
        };
        let mut best = None;
        let mut key = (0, 0, 0, 0.0, f32::NEG_INFINITY);
        for i in node.first_edge..node.first_edge + node.edge_count {
            if self.config.outcome_bounds
                && node.outcome == Some(Outcome::Draw)
                && !self.edges[i].child.is_some_and(|child| {
                    self.proofs
                        .as_ref()
                        .is_some_and(|p| p[child].at_node(self.nodes[child].outcome).upper <= 0)
                })
            {
                continue;
            }
            let (rank, distance, visits, prior) = self.edge_key(i);
            let q = if ceres && rank == 1 && visits > 0 {
                root_q(&self.edges[i])
            } else {
                0.0
            };
            let candidate = (rank, distance, visits, q, prior);
            if best.is_none() || candidate > key {
                best = Some(i);
                key = candidate;
            }
        }
        let leader = best?;
        if !ceres || key.0 != 1 || key.2 == 0 {
            return Some(leader);
        }
        let base = &self.edges[leader];
        let base_q = key.3;
        let mut chosen = leader;
        let (power, floor) = if node.visits < u64::from(self.config.best_q_strict_below_visits) {
            (self.config.best_q_strict_exponent, self.config.best_q_strict_floor_milli)
        } else {
            (self.config.best_q_exponent, self.config.best_q_floor_milli)
        };
        let mut highest_q = base_q;
        for i in node.first_edge..node.first_edge + node.edge_count {
            let edge = &self.edges[i];
            if edge.visits == 0 || edge.outcome_rank(&self.nodes) != key.0 {
                continue;
            }
            let q = root_q(edge);
            if q <= base_q || q < highest_q {
                continue;
            }
            let delta = (2.0 * (q - base_q)).clamp(0.0, 1.0);
            let fraction = (1.0 - delta).powf(power as f32).max(floor as f32 / 1000.0);
            if edge.visits > (base.visits as f32 * fraction) as u64
                && (q > highest_q || self.compare_edges(i, chosen).is_gt())
            {
                highest_q = q;
                chosen = i;
            }
        }
        Some(chosen)
    }

    fn compare_edges(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let (rank_a, distance_a, visits_a, prior_a) = self.edge_key(a);
        let (rank_b, distance_b, visits_b, prior_b) = self.edge_key(b);
        rank_a
            .cmp(&rank_b)
            .then(distance_a.cmp(&distance_b))
            .then(visits_a.cmp(&visits_b))
            .then_with(|| prior_a.total_cmp(&prior_b))
    }
}

#[cfg(test)]
mod tests;
