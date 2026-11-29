//! 単一 worker の policy/value Monte Carlo 木探索。

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rshogi_core::movegen::{MAX_MOVES, MoveList, generate_legal, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, EnteringKingRule, Move, RepetitionState};
use rshogi_dl::Evaluator;
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};

mod batch;
mod history;
pub use history::History;

/// 現在の手番から見た、ルールまたは木全体から確定した結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Draw,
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

/// 探索前に固定する設定。
#[derive(Debug, Clone)]
pub struct Config {
    /// 探索で歩・香・角・飛の不成もすべて生成するか。
    pub generate_all_legal_moves: bool,
    /// 評価待ちの予約を勝率の分母に含めるか。
    pub virtual_loss: bool,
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
    /// PUCT の事前確率に掛ける係数。
    pub cpuct: f32,
    /// 未訪問手の価値の方式。
    pub fpu_mode: FpuMode,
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
    /// 同期推論へまとめる葉の上限。1 は従来の scalar 探索。
    pub batch_size: usize,
    /// 一回の simulation の最大深さ。
    pub max_depth: usize,
    /// 開始局面以前を含む総手数の引き分け上限。
    pub max_game_ply: i32,
    /// 入玉宣言のルール。
    pub entering_king_rule: EnteringKingRule,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            draw_value_mode: DrawValueMode::Fixed,
            generate_all_legal_moves: true,
            virtual_loss: false,
            mover_draw_values: [0.5; 2],
            root_draw_values: [0.5; 2],
            hand_repetition: HandRepetitionMode::Disabled,
            twofold_repetition: false,
            cpuct: 1.5,
            fpu_mode: FpuMode::Fixed,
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
            batch_size: 1,
            max_depth: 128,
            max_game_ply: 512,
            entering_king_rule: EnteringKingRule::Point27,
        }
    }
}

/// 完了した simulation の上限と、探索開始後の時間上限。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 完了した simulation の最大回数。0 は推論せず合法手を返す。
    pub visits: u64,
    /// 推論の実行時間も含む wall clock 上限。実行中の forward は強制中断しない。
    pub time: Option<Duration>,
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

struct Node {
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

struct Edge {
    mv: Move,
    prior: f32,
    child: Option<usize>,
    visits: u64,
    value_sum: f64,
}

impl Edge {
    fn stats(&self, nodes: &[Node]) -> RootMoveStats {
        RootMoveStats {
            mv: self.mv,
            visits: self.visits,
            prior: self.prior,
            value: match self.child.and_then(|i| nodes[i].outcome) {
                Some(Outcome::Loss) => Some(1.0),
                Some(Outcome::Win) => Some(0.0),
                _ => (self.visits > 0).then(|| (self.value_sum / self.visits as f64) as f32),
            },
        }
    }
}

/// 選択式に効く、評価待ちの葉が押さえている訪問。
trait Reservations {
    /// 節点を通る評価待ちの訪問数。
    fn node(&self, node: usize) -> u32;
    /// 辺を通る評価待ちの訪問数。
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

/// arena と推論用バッファを保持する探索器。各 go では木を再構築する。
pub struct Search {
    root_side: Color,
    config: Config,
    variation_count: usize,
    nodes: Vec<Node>,
    selected_prior: Option<Vec<f32>>,
    centered_squares: Option<Vec<f64>>,
    edges: Vec<Edge>,
    node_limit: usize,
    edge_limit: usize,
    path: Vec<usize>,
    logits: Vec<f32>,
    evaluations: u64,
    batch: Option<batch::Workspace>,
}

impl Search {
    /// 設定を検証し、探索ループで使うメモリを確保する。
    pub fn new(config: Config) -> Result<Self> {
        ensure!(config.cpuct.is_finite() && config.cpuct > 0.0, "cpuct must be positive");
        ensure!(
            config.temperature.is_finite() && config.temperature > 0.0,
            "temperature must be positive"
        );
        ensure!((1..=1024).contains(&config.tree_memory_mb), "tree memory must be 1..=1024 MiB");
        ensure!((1..=512).contains(&config.max_depth), "depth must be 1..=512");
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
        Ok(Self {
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
            batch: None,
        })
    }

    /// batch 推論用に別途確保した buffer と予約 metadata の bytes。tree arena は含まない。
    pub fn batch_workspace_bytes(&self) -> usize {
        self.batch.as_ref().map_or(0, batch::Workspace::allocated_bytes)
    }

    /// 2 以上なら途中経過と最終結果に複数の読み筋を含める。
    pub fn set_variation_count(&mut self, count: usize) {
        self.variation_count = count;
    }

    /// 根の全候補の統計を、未訪問手も含めて返す。
    pub fn root_move_stats(&self) -> impl Iterator<Item = RootMoveStats> + '_ {
        self.nodes.first().into_iter().flat_map(|root| {
            self.edges[root.first_edge..root.first_edge + root.edge_count]
                .iter()
                .map(|edge| edge.stats(&self.nodes))
        })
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
        limits: Limits,
        stop: &AtomicBool,
    ) -> Result<SearchResult> {
        self.run_with_progress(position, history, evaluator, limits, stop, (Duration::ZERO, |_| {}))
    }

    /// 完了した訪問から指定間隔で途中結果を通知する。間隔 0 は通知を止める。
    pub fn run_with_progress(
        &mut self,
        position: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
        limits: Limits,
        stop: &AtomicBool,
        (interval, mut report): (Duration, impl FnMut(&SearchResult)),
    ) -> Result<SearchResult> {
        ensure!(history.matches(position), "history does not end at the root position");
        position.try_reserve_move_history(self.config.max_depth)?;
        history.reserve(self.config.max_depth)?;
        self.root_side = position.side_to_move();
        self.nodes.clear();
        if let Some(priors) = &mut self.selected_prior {
            priors.clear();
        }
        if let Some(squares) = &mut self.centered_squares {
            squares.clear();
        }
        self.edges.clear();
        self.path.clear();
        self.evaluations = 0;
        self.push_node();
        let mut legal = MoveList::new();
        self.generate_moves(position, &mut legal);
        self.set_terminal(0, position, history, legal.is_empty());
        let fallback = legal.as_slice().first().copied().unwrap_or(Move::NONE);
        let initial_history_len = history.len();
        let start = Instant::now();
        let mut last_report = start;
        let mut progress = |search: &Search| {
            if !interval.is_zero() && last_report.elapsed() >= interval {
                report(&search.snapshot(fallback, false));
                last_report = Instant::now();
            }
        };
        let mut memory_full = false;
        let batch = (self.config.batch_size > 1
            && limits.visits > 0
            && self.nodes[0].outcome.is_none()
            && !stop.load(Ordering::Relaxed)
            && !limits.time.is_some_and(|time| start.elapsed() >= time))
        .then(|| evaluator.encoded_batch_capacity().zip(evaluator.input_format()))
        .flatten()
        .filter(|(capacity, _)| *capacity > 1);
        if let Some((capacity, format)) = batch {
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
                    limits,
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
            while self.nodes[0].visits < limits.visits
                && self.nodes[0].outcome.is_none()
                && !stop.load(Ordering::Relaxed)
                && !limits.time.is_some_and(|t| start.elapsed() >= t)
            {
                self.path.clear();
                let simulation = self.simulate(position, history, evaluator);
                for &edge in self.path.iter().rev() {
                    position.undo_move(self.edges[edge].mv);
                }
                history.truncate(initial_history_len);
                if !simulation? {
                    memory_full = true;
                    break;
                }
                progress(self);
            }
        }
        Ok(self.snapshot(fallback, memory_full))
    }

    fn variation(&self, mut next: Option<usize>) -> Vec<Move> {
        let mut pv = Vec::new();
        for _ in 0..self.config.max_depth {
            let Some(edge) = next else {
                break;
            };
            let edge = &self.edges[edge];
            pv.push(edge.mv);
            next = edge.child.and_then(|child| self.best_edge(child));
        }
        pv
    }

    fn snapshot(&self, fallback: Move, memory_full: bool) -> SearchResult {
        let root = &self.nodes[0];
        let best = self.best_edge(0);
        let best_move_value = best
            .filter(|_| root.declaration_move == Move::NONE)
            .and_then(|i| self.edges[i].stats(&self.nodes).value);
        let pv = self.variation(best);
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
                    .map(|i| (self.edges[i].stats(&self.nodes), self.variation(Some(i))))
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
            visits: root.visits,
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
        let declaration_move = pos.declaration_win(self.config.entering_king_rule);
        let mut outcome = history.outcome().or_else(|| {
            if declaration_move != Move::NONE {
                Some(Outcome::Win)
            } else if no_moves {
                Some(Outcome::Loss)
            } else if pos.game_ply() > self.config.max_game_ply {
                Some(Outcome::Draw)
            } else {
                None
            }
        });
        if index != 0 && outcome.is_none() {
            if self.config.twofold_repetition {
                outcome = history.tree_repetition(self.path.len());
            }
            if outcome.is_none() && self.config.hand_repetition != HandRepetitionMode::Disabled {
                // repetition_state は距離を厳密な不等号で比較する。
                outcome = match pos.repetition_state(17) {
                    RepetitionState::Superior => Some(Outcome::Win),
                    RepetitionState::Inferior => Some(Outcome::Loss),
                    _ => None,
                };
                if self.config.hand_repetition == HandRepetitionMode::LeafValue {
                    return outcome.map(|o| self.outcome_value(o, self.path.len()));
                }
            }
        }
        self.nodes[index].outcome = outcome;
        self.nodes[index].declaration_move = if outcome == Some(Outcome::Win) {
            declaration_move
        } else {
            Move::NONE
        };
        outcome.map(|o| self.outcome_value(o, self.path.len()))
    }

    fn simulate(
        &mut self,
        pos: &mut Position,
        history: &mut History,
        evaluator: &mut impl Evaluator,
    ) -> Result<bool> {
        let mut index = 0;
        let value = loop {
            if let Some(outcome) = self.nodes[index].outcome {
                break self.outcome_value(outcome, self.path.len());
            }
            if !self.nodes[index].expanded {
                let mut legal = MoveList::new();
                self.generate_moves(pos, &mut legal);
                if let Some(value) = self.set_terminal(index, pos, history, legal.is_empty()) {
                    break value;
                }
                if self.edges.len() + legal.len() > self.edge_limit {
                    return Ok(false);
                }
                let mut labels = [0usize; MAX_MOVES];
                let labels = &mut labels[..legal.len()];
                for (label, mv) in labels.iter_mut().zip(legal.iter()) {
                    *label = make_move_label(*mv, pos.side_to_move());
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
                break value;
            }
            if self.path.len() == self.config.max_depth {
                break self.nodes[index].static_value;
            }
            let edge_index = self.select(index);
            if self.edges[edge_index].child.is_none() {
                if self.nodes.len() == self.node_limit {
                    return Ok(false);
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
        self.record_value(index, value);
        let mut value = value;
        for path_index in (0..self.path.len()).rev() {
            value = 1.0 - value;
            let edge_index = self.path[path_index];
            self.edges[edge_index].visits += 1;
            self.edges[edge_index].value_sum += f64::from(value);
            let parent = if path_index == 0 {
                0
            } else {
                self.edges[self.path[path_index - 1]].child.expect("path has a child")
            };
            self.record_value(parent, value);
            self.propagate_outcome(parent);
        }
        Ok(true)
    }

    fn push_node(&mut self) {
        self.nodes.push(Node::new());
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

    fn unvisited_value(&self, index: usize) -> f32 {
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
        let mean = if node.visits > 0 {
            (node.value_sum / node.visits as f64) as f32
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
        let node = &self.nodes[index];
        let scale =
            self.exploration_scale(index, node.visits + u64::from(reservations.node(index)));
        let unvisited = self.unvisited_value(index);
        let mut selected = None;
        let mut maximum = f32::NEG_INFINITY;
        for edge_index in node.first_edge..node.first_edge + node.edge_count {
            let edge = &self.edges[edge_index];
            if let Some(child) = edge.child {
                let child_node = &self.nodes[child];
                if reservations.blocked(child)
                    || (!child_node.expanded
                        && child_node.outcome.is_none()
                        && reservations.node(child) > 0)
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
            let inflight = reservations.edge(edge_index);
            let q_visits = edge.visits as f64
                + if self.config.virtual_loss {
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
            if score > maximum {
                maximum = score;
                selected = Some(edge_index);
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

    fn edge_key(&self, index: usize) -> (u8, u64, f32) {
        let edge = &self.edges[index];
        let rank = match edge.child.and_then(|c| self.nodes[c].outcome) {
            Some(Outcome::Loss) => 3,
            Some(Outcome::Win) => 0,
            Some(Outcome::Draw) => 1,
            None => 1,
        };
        (rank, edge.visits, edge.prior)
    }

    fn best_edge(&self, index: usize) -> Option<usize> {
        let node = &self.nodes[index];
        let mut best = None;
        let mut key = (0, 0, f32::NEG_INFINITY);
        for i in node.first_edge..node.first_edge + node.edge_count {
            let candidate = self.edge_key(i);
            if best.is_none() || candidate > key {
                best = Some(i);
                key = candidate;
            }
        }
        best
    }

    fn compare_edges(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let (rank_a, visits_a, prior_a) = self.edge_key(a);
        let (rank_b, visits_b, prior_b) = self.edge_key(b);
        rank_a
            .cmp(&rank_b)
            .then(visits_a.cmp(&visits_b))
            .then_with(|| prior_a.total_cmp(&prior_b))
    }
}

#[cfg(test)]
mod tests;
