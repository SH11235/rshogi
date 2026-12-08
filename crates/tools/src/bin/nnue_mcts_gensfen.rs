use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rayon::prelude::*;
use rshogi_core::movegen::{MAX_MOVES, MoveList, generate_legal_all};
use rshogi_core::nnue::{get_network, init_nnue, set_fv_scale_override};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, EnteringKingRule, Move, Piece, Square, Value};
use rshogi_dl::Evaluator;
use rshogi_dl::features::make_move_label;
use rshogi_mcts::{Config, History, Limits, Outcome, RootMateSearch, Search};
use tempfile::NamedTempFile;
use tools::nnue_routing::{
    NativeRouting, ProgressCoefficients, parse_native_layer_stack_bucket_mode,
};
use tools::packed_sfen::{move_to_hcpe_move16, pack_position_hcp};
use tools::qsearch_pv::{Evaluator as StaticEvaluator, NnueEvaluator, NnueStacks, qsearch_nnue};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Prior {
    Uniform,
    Static,
    Qsearch,
}

/// NNUE または ONNX モデルで MCTS 自己対局を行い、HCPE3 教師を作る。
#[derive(Parser)]
struct Cli {
    #[arg(long)]
    eval_file: PathBuf,
    /// --eval-file の ONNX モデルで方策と価値を CPU 推論する。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, conflicts_with_all = ["prior", "prior_temperature", "fv_scale", "ls_bucket_mode", "ls_progress_buckets", "ls_progress_coeff"])]
    onnx: bool,
    /// 同じ対局の探索でまとめて推論する最大局面数。
    #[cfg(feature = "dlshogi-onnx")]
    #[arg(long, requires = "onnx", default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=1024))]
    onnx_batch_size: u16,
    #[arg(long)]
    output: PathBuf,
    /// 各手の根の評価と候補の統計を書く JSON Lines ファイル。
    #[arg(long)]
    diagnostics: Option<PathBuf>,
    /// MCTS の葉ごとの df-pn ノード上限（0 で無効）。
    #[arg(long, default_value_t = 0)]
    leaf_dfpn_nodes_limit: u32,
    /// 各手の根の df-pn ノード上限（0 で無効）。
    #[arg(long, default_value_t = 0)]
    root_dfpn_nodes_limit: u64,
    /// 根の強制探索の係数。正の値で方策教師の刈り込みも有効にする。
    #[arg(long, default_value_t = 0.0)]
    root_forced_visits_coeff: f64,
    /// 根の候補ごとに事前確率を持ち上げる確率（千分率）。
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=1000))]
    root_prior_boost_permille: u16,
    /// 根の事前確率に混ぜる Dirichlet 雑音の割合（0〜1）。
    #[arg(long, default_value_t = 0.0)]
    root_dirichlet_weight: f64,
    /// Dirichlet 雑音の総集中度。
    #[arg(long, default_value_t = Config::default().root_dirichlet_total_concentration)]
    root_dirichlet_total_concentration: f64,
    /// 開始局面を抽選する HCP ファイル（1 局面 32 byte）。
    #[arg(long)]
    startpos_file: Option<PathBuf>,
    /// 同じ側の勝率がこの値を超え続けたら投了とする。
    #[arg(long, value_parser = parse_win_threshold)]
    resign_threshold: Option<f64>,
    #[arg(long, requires = "resign_threshold", default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    resign_consecutive: u16,
    #[arg(long, requires = "resign_threshold", default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    resign_min_ply: u16,
    /// 投了を見送って終局まで指す対局の割合。
    #[arg(long, requires = "resign_threshold", default_value_t = 0.0, value_parser = parse_probability)]
    resign_playthrough: f64,
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..))]
    games: u32,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    workers: u32,
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u64).range(2..=65535))]
    visits: u64,
    /// worker ごとの探索木のメモリ上限（MiB）。
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..=1024))]
    tree_memory_mb: u32,
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(i32).range(1..=512))]
    max_moves: i32,
    /// 序盤のこの手数まで、訪問数に比例して着手をサンプルする。
    #[arg(long, default_value_t = 24)]
    sample_plies: u16,
    /// 浅い手の simulation 数の上限。浅い手は対局を進めるためだけに探索し、候補手を保存しない。
    #[arg(long, requires = "cheap_probability", value_parser = clap::value_parser!(u64).range(2..=65535))]
    cheap_visits: Option<u64>,
    /// 各手を浅い手にする確率（0.0〜1.0）。
    #[arg(long, requires = "cheap_visits", value_parser = parse_probability)]
    cheap_probability: Option<f64>,
    /// 一方の勝率が直近の手でこの値を超えて偏り続けたら、深い手の simulation 数を減らし始める。
    #[arg(long, requires = "reduced_visits", value_parser = parse_win_threshold)]
    reduce_visits_threshold: Option<f64>,
    /// 勝率の偏りを見る直近の手数。
    #[arg(long, requires = "reduce_visits_threshold", default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    reduce_visits_lookback: u16,
    /// 減らした simulation 数の下限。偏りが 1.0 に達するとこの値になる。
    #[arg(long, requires = "reduce_visits_threshold", value_parser = clap::value_parser!(u64).range(2..=65535))]
    reduced_visits: Option<u64>,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// NNUE スコアを期待得点に変換する sigmoid の尺度。
    #[arg(long, default_value_t = 600.0)]
    value_scale: f64,
    /// 合法手の事前確率を求める方法。
    #[arg(long, value_enum, default_value = "uniform")]
    prior: Prior,
    /// 子局面の評価を事前確率へ変換する softmax の温度（cp）。
    #[arg(long, default_value_t = 100.0, value_parser = parse_prior_temperature)]
    prior_temperature: f64,
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i32).range(0..))]
    fv_scale: i32,
    #[arg(long)]
    ls_bucket_mode: Option<String>,
    #[arg(long)]
    ls_progress_buckets: Option<usize>,
    #[arg(long)]
    ls_progress_coeff: Option<PathBuf>,
}

impl Cli {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.cheap_visits.is_none_or(|visits| visits <= self.visits),
            "--cheap-visits must not exceed --visits"
        );
        ensure!(
            self.reduced_visits.is_none_or(|visits| visits <= self.visits),
            "--reduced-visits must not exceed --visits"
        );
        Ok(())
    }
}

fn parse_win_threshold(text: &str) -> Result<f64> {
    let value: f64 = text.parse()?;
    ensure!((0.5..1.0).contains(&value), "threshold must be within 0.5..1.0");
    Ok(value)
}

/// 直近の勝率（先手視点）がすべて同じ側に `threshold` を超えて偏っているとき、偏りの最小値が
/// 1.0 へ近づくほど simulation 数を `minimum` へ二乗で寄せる。
fn reduced_visit_limit(visits: u64, minimum: u64, threshold: f64, recent: &[f64]) -> u64 {
    let lowest = recent.iter().copied().fold(f64::INFINITY, f64::min);
    let highest = recent.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let one_sided = lowest.max(1.0 - highest);
    if one_sided <= threshold {
        return visits;
    }
    let proportion = ((one_sided - threshold) / (1.0 - threshold)).min(1.0);
    let span = visits as f64 - minimum as f64;
    (visits as f64 - proportion * proportion * span).round().max(minimum as f64) as u64
}

fn parse_prior_temperature(text: &str) -> Result<f64> {
    let value: f64 = text.parse()?;
    ensure!(value.is_finite() && value > 0.0, "temperature must be positive and finite");
    Ok(value)
}

fn parse_probability(text: &str) -> Result<f64> {
    let value: f64 = text.parse()?;
    ensure!((0.0..=1.0).contains(&value), "probability must be within 0.0..=1.0");
    Ok(value)
}

const PRIOR_QSEARCH_PLIES: i32 = 8;

struct LeafEvaluator {
    nnue: NnueEvaluator,
    scale: f64,
    prior: Option<ValuePrior>,
}

impl LeafEvaluator {
    fn new(cli: &Cli, config: &Config) -> Result<Self> {
        let nnue = NnueEvaluator::new().context("NNUE evaluator is unavailable")?;
        let prior = if cli.prior == Prior::Uniform {
            None
        } else {
            let mut scratch = Position::new();
            scratch.try_reserve_move_history((1 + PRIOR_QSEARCH_PLIES) as usize)?;
            Some(ValuePrior {
                scratch,
                stacks: NnueStacks::new(),
                use_qsearch: cli.prior == Prior::Qsearch,
                temperature: cli.prior_temperature,
                max_game_ply: config.max_game_ply,
                entering_king_rule: config.entering_king_rule,
            })
        };
        Ok(Self {
            nnue,
            scale: cli.value_scale,
            prior,
        })
    }
}

impl Evaluator for LeafEvaluator {
    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        logits.fill(0.0);
        let score = f64::from(match &mut self.prior {
            Some(prior) => prior.evaluate(position, logits)?,
            None => self.nnue.evaluate(position),
        });
        Ok((1.0 / (1.0 + (-score / self.scale).exp())) as f32)
    }
}

struct ValuePrior {
    scratch: Position,
    stacks: NnueStacks,
    use_qsearch: bool,
    temperature: f64,
    max_game_ply: i32,
    entering_king_rule: EnteringKingRule,
}

impl ValuePrior {
    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<i32> {
        let side = position.side_to_move();
        let mut board = [Piece::NONE; Square::NUM];
        for sq in position.occupied().iter() {
            board[sq.index()] = position.piece_on(sq);
        }
        // 探索から借りた局面は読み取り専用なので、確保済みの作業領域で子を指す。
        self.scratch.set_from_parts(
            &board,
            &[position.hand(Color::Black), position.hand(Color::White)],
            side,
        )?;
        self.stacks.reset();
        let leaf_score = self.stacks.evaluate(&self.scratch);
        let mut legal = MoveList::new();
        generate_legal_all(position, &mut legal);
        let mut scores = [0; MAX_MOVES];
        let scores = &mut scores[..legal.len()];
        for (&mv, score) in legal.iter().zip(scores.iter_mut()) {
            let dirty = self.scratch.do_move(mv, self.scratch.gives_check(mv));
            self.stacks.push(dirty);
            let outcome =
                child_outcome(position, &self.scratch, self.entering_king_rule, self.max_game_ply);
            *score = prior_score_cp(outcome, || {
                if self.use_qsearch {
                    qsearch_nnue(&mut self.scratch, &mut self.stacks, PRIOR_QSEARCH_PLIES)
                } else {
                    self.stacks.evaluate(&self.scratch)
                }
            });
            self.stacks.pop();
            self.scratch.undo_move(mv);
        }
        // 極小の温度では最大値を引き、評価の異なる手が同じ上限に飽和するのを防ぐ。
        let limit = f64::from(f32::MAX) / 2.0;
        let max_abs = scores.iter().map(|score| score.unsigned_abs()).max().unwrap_or(0);
        let offset = if f64::from(max_abs) / self.temperature > limit {
            f64::from(scores.iter().copied().max().unwrap_or(0))
        } else {
            0.0
        };
        for (&mv, &score) in legal.iter().zip(scores.iter()) {
            let logit = (f64::from(score) - offset) / self.temperature;
            logits[make_move_label(mv, side)] = logit.max(-limit) as f32;
        }
        Ok(leaf_score)
    }
}

fn prior_score_cp(child_outcome: Option<Outcome>, evaluate_child: impl FnOnce() -> i32) -> i32 {
    let mate = Value::MATE.to_cp();
    match child_outcome {
        Some(Outcome::Win) => -mate,
        Some(Outcome::Loss) => mate,
        Some(Outcome::Draw) => 0,
        // 通常評価も cp 変換で詰みの値を超え得るため、変換後に終局値の内側へ収める。
        None => -Value::new(evaluate_child()).to_cp().clamp(1 - mate, mate - 1),
    }
}

fn child_outcome(
    parent: &Position,
    child: &Position,
    entering_king_rule: EnteringKingRule,
    max_game_ply: i32,
) -> Option<Outcome> {
    if let Some(outcome) = child_repetition(parent, child) {
        return Some(outcome);
    }
    if child.declaration_win(entering_king_rule) != Move::NONE {
        return Some(Outcome::Win);
    }
    let mut replies = MoveList::new();
    generate_legal_all(child, &mut replies);
    if replies.is_empty() {
        return Some(Outcome::Loss);
    }
    (parent.game_ply() >= max_game_ply).then_some(Outcome::Draw)
}

fn child_repetition(parent: &Position, child: &Position) -> Option<Outcome> {
    // Position 自体の千日手判定は直近 16 手に限られる。MCTS は対局開始まで遡る。
    let key = child.key();
    let fourth = (0..parent.state_index())
        .rev()
        .step_by(2)
        .filter(|&index| parent.state_at(index).key() == key)
        .nth(2)?;
    let distance = (parent.state_index() + 1 - fourth) as i32;
    let side = child.side_to_move();
    let checks = parent.state().continuous_check;
    if checks[side.index()] >= distance {
        Some(Outcome::Loss)
    } else if child.in_check() && checks[(!side).index()] + 2 >= distance {
        Some(Outcome::Win)
    } else {
        Some(Outcome::Draw)
    }
}

fn load_nnue(cli: &Cli) -> Result<()> {
    ensure!(cli.value_scale.is_finite() && cli.value_scale > 0.0, "invalid --value-scale");
    set_fv_scale_override(cli.fv_scale);
    init_nnue(&cli.eval_file)
        .map_err(anyhow::Error::msg)
        .context("NNUE load failed")?;
    let net = get_network().context("NNUE is unavailable")?;
    let mode = cli
        .ls_bucket_mode
        .as_deref()
        .map(parse_native_layer_stack_bucket_mode)
        .transpose()?;
    if let Some(routing) = NativeRouting::prepare(
        net.layer_stack_num_buckets(),
        net.layer_stack_bucket_spec(),
        mode,
        cli.ls_progress_buckets,
        cli.ls_progress_coeff.is_some(),
    )? {
        routing.apply(|| {
            cli.ls_progress_coeff.as_deref().map(ProgressCoefficients::load).transpose()
        })?;
    }
    Ok(())
}

struct StartingPositions {
    path: PathBuf,
    file: File,
    count: u64,
}

impl StartingPositions {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let len = file.metadata()?.len();
        ensure!(len > 0, "{}: empty HCP file", path.display());
        ensure!(
            len.is_multiple_of(32),
            "{}: incomplete HCP record {}",
            path.display(),
            len / 32 + 1
        );
        Ok(Self {
            file,
            count: len / 32,
            path: path.to_owned(),
        })
    }

    fn sample(&mut self, cli: &Cli, id: u32) -> Result<Position> {
        let index = option_rng(cli, id, START_POSITION_STREAM).random_range(0..self.count);
        self.read_position(index)
            .with_context(|| format!("{}: HCP record {}", self.path.display(), index + 1))
    }

    fn read_position(&mut self, index: u64) -> Result<Position> {
        self.file.seek(SeekFrom::Start(index * 32))?;
        let mut hcp = [0; 32];
        self.file.read_exact(&mut hcp)?;
        let position = tools::hcpe3::start_position(&hcp)?;
        if let Some((kind, reason)) = tools::position_rules::validate_position(&position) {
            anyhow::bail!("{kind}: {reason}");
        }
        Ok(position)
    }
}

struct Game {
    diagnostics: Vec<u8>,
    resigned: bool,
    first_resignation: Option<(i32, u8)>,
    start: [u8; 32],
    moves: Vec<Ply>,
    result: u8,
}

struct Ply {
    played: Move,
    score: i16,
    policy: Vec<(Move, u64)>,
}

impl Game {
    fn write(&self, output: &mut impl Write, max_moves: i32) -> Result<()> {
        let game_info = match max_moves {
            256 => 4,
            320 => 8,
            512 => 12,
            _ => 0,
        };
        output.write_all(&self.start)?;
        output.write_all(&u16::try_from(self.moves.len())?.to_le_bytes())?;
        output.write_all(&[self.result, game_info])?;
        for ply in &self.moves {
            output.write_all(&move_to_hcpe_move16(ply.played).to_le_bytes())?;
            output.write_all(&ply.score.to_le_bytes())?;
            output.write_all(&u16::try_from(ply.policy.len())?.to_le_bytes())?;
            for &(mv, visits) in &ply.policy {
                output.write_all(&move_to_hcpe_move16(mv).to_le_bytes())?;
                output.write_all(&u16::try_from(visits)?.to_le_bytes())?;
            }
        }
        Ok(())
    }
}

fn sample_move(policy: &[(Move, u64)], rng: &mut ChaCha8Rng) -> Option<Move> {
    let total = policy.iter().map(|(_, visits)| visits).sum::<u64>();
    let mut ticket = rng.random_range(0..total);
    for &(mv, visits) in policy {
        if ticket < visits {
            return Some(mv);
        }
        ticket -= visits;
    }
    None
}

// 着手の抽選と同じ seed の別系列にし、オプションの有無で着手の乱数列がずれないようにする。
fn option_rng(cli: &Cli, id: u32, stream: u64) -> ChaCha8Rng {
    let mut rng = ChaCha8Rng::seed_from_u64(cli.seed.wrapping_add(u64::from(id)));
    rng.set_stream(stream);
    rng
}

const ENTERING_KING_RULE: EnteringKingRule = EnteringKingRule::Point27;

const ROOT_PRIOR_STREAM: u64 = 4;
const ROOT_DIRICHLET_STREAM: u64 = 5;
const VISIT_BUDGET_STREAM: u64 = 1;
const START_POSITION_STREAM: u64 = 2;
const RESIGN_PLAYTHROUGH_STREAM: u64 = 3;

fn play(
    search: &mut Search,
    mut root_mate: Option<&mut RootMateSearch>,
    evaluator: &mut impl Evaluator,
    cli: &Cli,
    id: u32,
    start: Option<Position>,
) -> Result<Game> {
    let mut position = match start {
        Some(position) => position,
        None => {
            let mut position = Position::new();
            position.set_hirate();
            position
        }
    };
    if cli.root_prior_boost_permille > 0 {
        search.seed_root_prior_boost(option_rng(cli, id, ROOT_PRIOR_STREAM).random());
    }
    if cli.root_dirichlet_weight > 0.0 {
        search.seed_root_dirichlet_noise(option_rng(cli, id, ROOT_DIRICHLET_STREAM).random());
    }
    let playthrough = cli.resign_threshold.is_some()
        && option_rng(cli, id, RESIGN_PLAYTHROUGH_STREAM).random_bool(cli.resign_playthrough);
    let mut streak = 0;
    let mut leader = 0;
    let mut history = History::new(&position);
    let mut rng = ChaCha8Rng::seed_from_u64(cli.seed.wrapping_add(u64::from(id)));
    let mut budget_rng = option_rng(cli, id, VISIT_BUDGET_STREAM);
    let mut game = Game {
        diagnostics: Vec::new(),
        first_resignation: None,
        resigned: false,
        start: pack_position_hcp(&position),
        moves: Vec::with_capacity(cli.max_moves as usize),
        result: 0,
    };
    let stop = AtomicBool::new(false);
    let lookback = usize::from(cli.reduce_visits_lookback);
    let mut black_values = Vec::new();
    loop {
        if let Some(solver) = &mut root_mate
            && position.game_ply() <= cli.max_moves
            && history.outcome().is_none()
            && position.declaration_win(ENTERING_KING_RULE) == Move::NONE
            && let Some(line) = solver.probe(
                &mut position,
                &mut history,
                0,
                rshogi_core::mate::dfpn::Instant::now(),
                &stop,
            )
        {
            let played = line[0];
            game.result = if position.side_to_move() == Color::Black {
                1
            } else {
                2
            };
            if cli.diagnostics.is_some() {
                serde_json::to_writer(
                    &mut game.diagnostics,
                    &serde_json::json!({
                        "game": id + 1, "ply": game.moves.len() + 1, "played": played.to_usi(),
                        "static_value": null, "search_value": 1.0, "candidates": []
                    }),
                )?;
                game.diagnostics.push(b'\n');
            }
            game.moves.push(Ply {
                played,
                score: 30000,
                policy: Vec::new(),
            });
            return Ok(game);
        }
        let cheap_visits =
            cli.cheap_visits.zip(cli.cheap_probability).and_then(|(visits, probability)| {
                budget_rng.random_bool(probability).then_some(visits)
            });
        search.set_root_exploration_enabled(cheap_visits.is_none());
        let result = search.run(
            &mut position,
            &mut history,
            evaluator,
            Limits {
                visits: cheap_visits.unwrap_or_else(|| {
                    match (cli.reduce_visits_threshold, cli.reduced_visits) {
                        (Some(threshold), Some(minimum)) if black_values.len() >= lookback => {
                            let recent = &black_values[black_values.len() - lookback..];
                            reduced_visit_limit(cli.visits, minimum, threshold, recent)
                        }
                        _ => cli.visits,
                    }
                }),
                time: None,
            },
            &stop,
        )?;
        if let Some(outcome) = result.outcome.filter(|_| result.visits == 0) {
            let stm = position.side_to_move();
            game.result = match outcome {
                Outcome::Win if stm == Color::Black => 1,
                Outcome::Loss if stm == Color::White => 1,
                Outcome::Win | Outcome::Loss => 2,
                Outcome::Draw => 0,
            };
            game.result |= if history.outcome().is_some() {
                4
            } else if result.best_move == Move::WIN {
                8
            } else if outcome == Outcome::Draw {
                16
            } else {
                0
            };
            return Ok(game);
        }
        ensure!(
            !result.memory_full,
            "MCTS tree filled at ply {} before the visit limit. Increase --tree-memory-mb",
            position.game_ply()
        );
        let prune = cheap_visits.is_none() && cli.root_forced_visits_coeff > 0.0;
        let policy = if prune {
            search.root_policy_visits()
        } else {
            search.root_move_visits().collect::<Vec<_>>()
        };
        ensure!(!policy.is_empty(), "MCTS recorded no root move visits");
        let played = if result.outcome.is_none() && game.moves.len() < usize::from(cli.sample_plies)
        {
            sample_move(&policy, &mut rng).context("no move sampled")?
        } else {
            result.best_move
        };
        let value = f64::from(result.value);
        let black_value = if position.side_to_move() == Color::Black {
            value
        } else {
            1.0 - value
        };
        if cli.reduce_visits_threshold.is_some() {
            black_values.push(black_value);
        }
        if let Some(threshold) = cli.resign_threshold.filter(|_| game.first_resignation.is_none()) {
            let winner = if black_value > threshold {
                1
            } else if 1.0 - black_value > threshold {
                2
            } else {
                0
            };
            streak = if winner == leader { streak + 1 } else { 1 };
            leader = winner;
            if winner != 0
                && streak >= cli.resign_consecutive
                && position.game_ply() >= i32::from(cli.resign_min_ply)
            {
                if !playthrough {
                    game.resigned = true;
                    game.result = winner;
                    return Ok(game);
                }
                game.first_resignation = Some((position.game_ply(), winner));
            }
        }
        let score = (cli.value_scale * (value / (1.0 - value)).ln()).clamp(-10000.0, 10000.0);
        if cli.diagnostics.is_some() {
            let candidates: Vec<_> = search.root_move_diagnostics().map(|(mv, prior, visits, mean_value)| {
                serde_json::json!({"move": mv.to_usi(), "prior": prior, "visits": visits, "mean_value": mean_value})
            }).collect();
            serde_json::to_writer(
                &mut game.diagnostics,
                &serde_json::json!({
                    "game": id + 1, "ply": game.moves.len() + 1, "played": played.to_usi(),
                    "static_value": search.root_static_value(), "search_value": result.value, "candidates": candidates
                }),
            )?;
            game.diagnostics.push(b'\n');
        }
        game.moves.push(Ply {
            played,
            score: score.round() as i16,
            policy: if cheap_visits.is_some() {
                Vec::new()
            } else if !prune && cli.root_prior_boost_permille > 0 {
                search.root_policy_visits()
            } else {
                policy
            },
        });
        position.do_move(played, position.gives_check(played));
        history.push(&position);
    }
}

fn main() -> Result<()> {
    run(Cli::parse())
}

fn run(cli: Cli) -> Result<()> {
    ensure!(!cli.output.try_exists()?, "output already exists");
    cli.validate()?;
    #[cfg(feature = "dlshogi-onnx")]
    if cli.onnx {
        use rshogi_dl::onnx::{ModelEvaluator, OnnxConfig};
        ensure!(cli.workers == 1, "--onnx requires --workers 1");
        ensure!(cli.value_scale.is_finite() && cli.value_scale > 0.0, "invalid --value-scale");
        return generate(&cli, usize::from(cli.onnx_batch_size), |config| {
            ModelEvaluator::new(&OnnxConfig {
                model_path: cli.eval_file.clone(),
                gpu_id: -1,
                use_tensorrt: false,
                tensorrt_cache: None,
                batch_size: config.batch_size,
                tensorrt_batch_profiles: Vec::new(),
                tensorrt: Default::default(),
                intra_threads: 1,
                gpu_provider: Default::default(),
            })
        });
    }
    load_nnue(&cli)?;
    generate(&cli, Config::default().batch_size, |config| LeafEvaluator::new(&cli, config))
}

fn output_directory(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn validate_diagnostics_path(output: &Path, diagnostics: &Path) -> Result<()> {
    ensure!(!diagnostics.try_exists()?, "diagnostics file already exists");
    let parent = output_directory(output).canonicalize()?;
    if parent == output_directory(diagnostics).canonicalize()? {
        // 同じディレクトリの名前比較規則で、未作成の出力先も照合する。
        let probe = tempfile::tempdir_in(parent)?;
        std::fs::File::create_new(
            probe.path().join(output.file_name().context("invalid HCPE3 filename")?),
        )?;
        let alias = probe
            .path()
            .join(diagnostics.file_name().context("invalid diagnostics filename")?);
        ensure!(!alias.try_exists()?, "diagnostics and HCPE3 require separate files");
    }
    Ok(())
}

fn generate<E: Evaluator + Send>(
    cli: &Cli,
    batch_size: usize,
    make_evaluator: impl Fn(&Config) -> Result<E>,
) -> Result<()> {
    if let Some(path) = &cli.diagnostics {
        validate_diagnostics_path(&cli.output, path)?;
    }
    let count = cli.games.min(cli.workers) as usize;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(count).build()?;
    let mut workers = (0..count)
        .map(|_| {
            let config = Config {
                entering_king_rule: ENTERING_KING_RULE,
                batch_size,
                leaf_dfpn_nodes_limit: cli.leaf_dfpn_nodes_limit,
                root_forced_visits_coeff: cli.root_forced_visits_coeff,
                root_prior_boost_permille: cli.root_prior_boost_permille,
                root_dirichlet_weight: cli.root_dirichlet_weight,
                root_dirichlet_total_concentration: cli.root_dirichlet_total_concentration,
                max_game_ply: cli.max_moves,
                tree_memory_mb: cli.tree_memory_mb as usize,
                ..Config::default()
            };
            let evaluator = make_evaluator(&config)?;
            let starts = cli.startpos_file.as_deref().map(StartingPositions::open).transpose()?;
            let root_mate = (cli.root_dfpn_nodes_limit != 0)
                .then(|| RootMateSearch::new(&config, cli.root_dfpn_nodes_limit, 16))
                .transpose()?;
            Ok((Search::new(config)?, root_mate, evaluator, starts))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut file = NamedTempFile::new_in(output_directory(&cli.output))?;
    let mut diagnostics = cli
        .diagnostics
        .as_deref()
        .map(|path| NamedTempFile::new_in(output_directory(path)).map(|out| (out, path)))
        .transpose()?;
    let mut rows = 0;
    let mut resigned = 0u32;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        for first in (0..cli.games).step_by(count) {
            let batch_size = (cli.games - first).min(count as u32) as usize;
            let games = pool.install(|| {
                workers[..batch_size]
                    .par_iter_mut()
                    .enumerate()
                    .map(|(offset, (search, root_mate, evaluator, starts))| {
                        let id = first + offset as u32;
                        let start = starts.as_mut().map(|file| file.sample(cli, id)).transpose()?;
                        play(search, root_mate.as_mut(), evaluator, cli, id, start)
                            .with_context(|| format!("self-play game {}", id + 1))
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            for (offset, game) in games.into_iter().enumerate() {
                if let Some((ply, winner)) = game.first_resignation {
                    eprintln!(
                        "resign_audit game={} ply={ply} predicted={winner} result={}",
                        first + offset as u32 + 1,
                        game.result & 3
                    );
                }
                resigned += u32::from(game.resigned);
                if let Some((out, _)) = &mut diagnostics {
                    out.write_all(&game.diagnostics)?;
                }
                game.write(&mut writer, cli.max_moves)?;
                rows += game.moves.len() as u64;
            }
        }
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    if let Some((out, _)) = &diagnostics {
        out.as_file().sync_all()?;
    }
    file.persist_noclobber(&cli.output)?;
    if let Some((out, path)) = diagnostics {
        out.persist_noclobber(path)?;
    }
    if cli.resign_threshold.is_some() {
        eprintln!("games={} positions={rows} resigned={resigned}", cli.games);
    } else {
        eprintln!("games={} positions={rows}", cli.games);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::eval::{MaterialLevel, set_material_level};
    use rshogi_dl::features::MAX_MOVE_LABEL_NUM;
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    use tools::hcpe3::{
        read_candidate, read_game_header, read_move_header, skip_candidates, start_position,
    };

    static EVAL_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(feature = "dlshogi-onnx")]
    #[test]
    #[ignore = "ORT_DYLIB_PATH に CPU 推論可能な ONNX Runtime が必要"]
    fn onnx_game_replays_to_move_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/token-column.onnx");
        let generate_game = |name: &str| -> Result<Vec<u8>> {
            let output = dir.path().join(name);
            let cli = Cli::try_parse_from(
                [
                    "nnue_mcts_gensfen",
                    "--onnx",
                    "--onnx-batch-size",
                    "4",
                    "--visits",
                    "16",
                    "--max-moves",
                    "8",
                    "--games",
                    "1",
                    "--seed",
                    "7",
                    "--eval-file",
                ]
                .map(std::ffi::OsStr::new)
                .into_iter()
                .chain([
                    model.as_os_str(),
                    std::ffi::OsStr::new("--output"),
                    output.as_os_str(),
                ]),
            )?;
            run(cli)?;
            Ok(std::fs::read(output)?)
        };
        let bytes = generate_game("a.hcpe3")?;
        assert_eq!(bytes, generate_game("b.hcpe3")?);
        let games = replay_games(&bytes)?;
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].position.game_ply(), 9);
        assert_eq!(games[0].visit_sums, [15; 8]);
        assert_eq!(bytes[34], 16);
        Ok(())
    }

    struct ConstantEvaluator;

    struct CycleEvaluator([&'static str; 4]);

    impl Evaluator for CycleEvaluator {
        fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
            logits.fill(-100.0);
            let text = self.0[(pos.game_ply() as usize - 1) % 4];
            let mv = Move::from_usi(text).unwrap();
            logits[make_move_label(mv, pos.side_to_move())] = 100.0;
            Ok(0.5)
        }
    }

    #[test]
    fn sampled_starts_are_repeatable_and_require_whole_records() -> Result<()> {
        let cli = static_cli()?;
        let mut file = NamedTempFile::new()?;
        assert!(StartingPositions::open(file.path()).is_err());
        let mut pos = Position::new();
        pos.set_hirate();
        let hirate = pack_position_hcp(&pos);
        pos.set_sfen("4k4/9/9/9/4R4/9/9/9/4K4 w - 1")?;
        let checked = pack_position_hcp(&pos);
        file.write_all(&hirate)?;
        file.write_all(&checked)?;
        let mut starts = StartingPositions::open(file.path())?;
        let sample = |starts: &mut StartingPositions| {
            (0..32)
                .map(|id| starts.sample(&cli, id).map(|pos| pack_position_hcp(&pos)))
                .collect::<Result<Vec<_>>>()
        };
        let first = sample(&mut starts)?;
        assert_eq!(first, sample(&mut starts)?);
        assert!(first.contains(&hirate) && first.contains(&checked));
        pos.set_sfen("4k4/9/9/9/4R4/9/9/9/4K4 b - 1")?;
        for (bad, reason) in [
            (pack_position_hcp(&pos), "enemy_in_check"),
            ([255; 32], "デコード失敗"),
        ] {
            let mut invalid = NamedTempFile::new()?;
            invalid.write_all(&bad)?;
            let mut starts = StartingPositions::open(invalid.path())?;
            let error = starts.sample(&cli, 0).err().context("accepted invalid HCP")?;
            let message = format!("{error:#}");
            assert!(message.contains(&format!("{}: HCP record 1", invalid.path().display())));
            assert!(message.contains(reason), "{message}");
        }
        file.write_all(&[0])?;
        assert!(StartingPositions::open(file.path()).is_err());
        Ok(())
    }

    #[test]
    fn reloaded_start_agrees_on_repetition_perpetual_check_and_move_limit() -> Result<()> {
        let kings = ["5i6i", "5a6a", "6i5i", "6a5a"];
        for (sfen, cycle, limit, end, result, reason) in [
            ("4k4/9/9/9/9/9/9/9/4K4 b - 85", kings, 30, 12, Some(Outcome::Draw), 4),
            (
                "4k4/5R3/9/9/9/9/9/9/K8 b - 85",
                ["4b5b", "5a4a", "5b4b", "4a5a"],
                30,
                12,
                Some(Outcome::Loss),
                6,
            ),
            ("4k4/9/9/9/9/9/9/9/4K4 b - 85", kings, 6, 6, None, 16),
        ] {
            let mut source = Position::new();
            source.set_sfen(sfen)?;
            for text in cycle {
                let mv = source.to_move(Move::from_usi(text).unwrap()).unwrap();
                source.do_move(mv, source.gives_check(mv));
            }
            let hcp = pack_position_hcp(&source);
            let cli = Cli {
                visits: 2,
                max_moves: limit,
                ..static_cli()?
            };
            let mut search = Search::new(Config {
                max_game_ply: limit,
                ..Config::default()
            })?;
            let game = play(
                &mut search,
                None,
                &mut CycleEvaluator(cycle),
                &cli,
                0,
                Some(start_position(&hcp)?),
            )?;
            let mut bytes = Vec::new();
            game.write(&mut bytes, limit)?;
            assert_eq!(bytes[34], reason);
            let mut reader = bytes.as_slice();
            let header = read_game_header(&mut reader)?.unwrap();
            assert_eq!(header.hcp, hcp);
            assert_eq!(header.move_count, end);
            let mut pos = start_position(&header.hcp)?;
            assert_eq!(pos.game_ply(), 1);
            let mut history = History::new(&pos);
            for index in 0..end {
                assert_eq!(history.outcome(), None);
                let ply = read_move_header(&mut reader)?;
                skip_candidates(&mut reader, ply.candidate_count)?;
                let mv =
                    pos.to_move(Move::from_usi(cycle[usize::from(index) % 4]).unwrap()).unwrap();
                assert_eq!(ply.move16, move_to_hcpe_move16(mv));
                pos.do_move(mv, pos.gives_check(mv));
                history.push(&pos);
            }
            assert_eq!(history.outcome(), result);
            assert_eq!(pos.game_ply() > limit, reason == 16);
            assert!(reader.is_empty());
        }
        Ok(())
    }

    #[test]
    fn playthrough_records_first_prediction_and_finishes_the_game() -> Result<()> {
        let mut cli = Cli {
            resign_threshold: Some(0.9),
            resign_min_ply: 4,
            max_moves: 20,
            ..static_cli()?
        };
        let mut search = Search::new(Config {
            max_game_ply: cli.max_moves,
            ..Config::default()
        })?;
        let game = play(&mut search, None, &mut BlackWinsEvaluator, &cli, 0, None)?;
        assert!(game.resigned);
        assert_eq!((game.moves.len(), game.result), (3, 1));
        cli.resign_min_ply = 1;
        let game = play(&mut search, None, &mut BlackWinsEvaluator, &cli, 0, None)?;
        assert_eq!((game.moves.len(), game.result), (2, 1));
        cli.resign_min_ply = 4;
        cli.resign_playthrough = 1.0;
        let audit = play(&mut search, None, &mut BlackWinsEvaluator, &cli, 0, None)?;
        assert!(!audit.resigned);
        assert_eq!(audit.first_resignation, Some((4, 1)));
        assert_eq!((audit.moves.len(), audit.result), (20, 16));
        cli.resign_playthrough = 0.5;
        for id in 0..8 {
            let first = play(&mut search, None, &mut BlackWinsEvaluator, &cli, id, None)?;
            let second = play(&mut search, None, &mut BlackWinsEvaluator, &cli, id, None)?;
            assert_eq!(first.first_resignation, second.first_resignation);
            assert_eq!(first.result, second.result);
        }
        Ok(())
    }

    struct ReferenceEvaluator(usize);

    impl Evaluator for ReferenceEvaluator {
        fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
            Some(rshogi_dl::InputFormat::Basic)
        }
        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(4)
        }
        fn evaluate_encoded_batch(
            &mut self,
            _: rshogi_dl::EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            assert_eq!(self.0, 4);
            values.fill(0.5);
            logits.fill(0.0);
            Ok(())
        }

        fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
            assert_eq!(self.0, 1);
            ConstantEvaluator.evaluate(pos, logits)
        }
    }

    impl Evaluator for ConstantEvaluator {
        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            logits.fill(0.0);
            Ok(0.5)
        }
    }

    #[test]
    fn fixed_seed_writes_repeatable_hcpe3_with_raw_visits() -> Result<()> {
        let cli = Cli::try_parse_from([
            "nnue_mcts_gensfen",
            "--eval-file",
            "nn.bin",
            "--output",
            "games.hcpe3",
            "--visits",
            "40",
            "--max-moves",
            "4",
        ])?;
        assert_eq!(cli.prior, Prior::Uniform);
        let mut search = Search::new(Config {
            max_game_ply: cli.max_moves,
            ..Config::default()
        })?;
        let mut first = Vec::new();
        let mut second = Vec::new();
        play(&mut search, None, &mut ConstantEvaluator, &cli, 0, None)?
            .write(&mut first, cli.max_moves)?;
        play(&mut search, None, &mut ConstantEvaluator, &cli, 0, None)?
            .write(&mut second, cli.max_moves)?;
        assert_eq!(first, second);
        assert_eq!(
            format!("{:x}", Sha256::digest(&first)),
            "b05dc86f900fda7b99982e6d7117a96184ccacbd1336d34eecafc4d822066b05"
        );
        assert_eq!(first[34], 16);
        let mut bytes = first.as_slice();
        let header = read_game_header(&mut bytes)?.context("missing game")?;
        assert_eq!(header.move_count, 4);
        assert_eq!(header.result, 0);
        for index in 0..header.move_count {
            let ply = read_move_header(&mut bytes)?;
            let candidates = (0..ply.candidate_count)
                .map(|_| read_candidate(&mut bytes))
                .collect::<std::io::Result<Vec<_>>>()?;
            assert!(candidates.len() > 1);
            assert!(candidates.iter().any(|&(mv, count)| mv == ply.move16 && count > 0));
            let visits = candidates.iter().map(|&(_, n)| u64::from(n)).sum::<u64>();
            if index + 1 == header.move_count {
                assert!(visits <= 39);
            } else {
                assert_eq!(visits, 39);
            }
        }
        assert!(read_game_header(&mut bytes)?.is_none());
        Ok(())
    }

    fn constant_games(extra: &[&str], ids: &[u32]) -> Result<Vec<u8>> {
        games_with(&mut ConstantEvaluator, extra, ids)
    }

    #[test]
    fn model_policy_and_value_reach_the_hcpe3_record() -> Result<()> {
        struct PawnPush;
        impl Evaluator for PawnPush {
            fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
                logits.fill(0.0);
                if pos.game_ply() == 1 {
                    logits[make_move_label(Move::from_usi("7g7f").unwrap(), Color::Black)] = 32.0;
                }
                Ok(if pos.side_to_move() == Color::Black {
                    0.75
                } else {
                    0.25
                })
            }
        }
        let bytes = games_with(&mut PawnPush, &["--visits", "8", "--max-moves", "16"], &[0])?;
        let mut reader = bytes.as_slice();
        read_game_header(&mut reader)?.context("missing game")?;
        let ply = read_move_header(&mut reader)?;
        let pawn_push = move_to_hcpe_move16(Move::from_usi("7g7f").unwrap());
        assert_eq!(ply.eval, 659);
        assert_eq!(ply.candidate_count, 1);
        assert_eq!(read_candidate(&mut reader)?, (pawn_push, 7));
        Ok(())
    }

    struct BlackWinsEvaluator;

    impl Evaluator for BlackWinsEvaluator {
        fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
            logits.fill(0.0);
            Ok(if position.side_to_move() == Color::Black {
                1.0
            } else {
                0.0
            })
        }
    }

    fn games_with(evaluator: &mut impl Evaluator, extra: &[&str], ids: &[u32]) -> Result<Vec<u8>> {
        let base = [
            "nnue_mcts_gensfen",
            "--eval-file",
            "nn.bin",
            "--output",
            "games.hcpe3",
        ];
        let cli = Cli::try_parse_from(base.iter().chain(extra))?;
        let mut search = Search::new(Config {
            max_game_ply: cli.max_moves,
            ..Config::default()
        })?;
        let mut bytes = Vec::new();
        for &id in ids {
            play(&mut search, None, evaluator, &cli, id, None)?.write(&mut bytes, cli.max_moves)?;
        }
        Ok(bytes)
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn diagnostics_match_hcpe3_plies_without_changing_the_game() -> Result<()> {
        struct FixedValue;
        impl Evaluator for FixedValue {
            fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
                logits.fill(0.0);
                Ok(0.75)
            }
        }
        let dir = tempfile::tempdir()?;
        let mut cli = static_cli()?;
        cli.max_moves = 3;
        cli.visits = 4;
        cli.workers = 2;
        cli.games = 3;
        cli.output = dir.path().join("plain.hcpe3");
        generate(&cli, 1, |_| Ok(FixedValue))?;
        let plain = std::fs::read(&cli.output)?;
        cli.output = dir.path().join("record.hcpe3");
        let path = dir.path().join("roots.jsonl");
        cli.diagnostics = Some(path.clone());
        generate(&cli, 1, |_| Ok(FixedValue))?;
        assert_eq!(std::fs::read(&cli.output)?, plain);
        let json = std::fs::read_to_string(path)?;
        let mut lines = json.lines();
        let mut input = plain.as_slice();
        for game in 1..=cli.games {
            let header = read_game_header(&mut input)?.unwrap();
            for ply in 1..=header.move_count {
                let record = read_move_header(&mut input)?;
                let row: serde_json::Value = serde_json::from_str(lines.next().unwrap())?;
                assert_eq!(row["game"], game);
                assert_eq!(row["ply"], ply);
                assert_eq!(row["static_value"], 0.75);
                let mv = Move::from_usi(row["played"].as_str().unwrap()).unwrap();
                assert_eq!(move_to_hcpe_move16(mv), record.move16);
                let candidates = row["candidates"].as_array().unwrap();
                let priors: f64 = candidates.iter().map(|c| c["prior"].as_f64().unwrap()).sum();
                assert!((priors - 1.0).abs() < 1e-5);
                let mut visited = 0;
                for c in candidates {
                    let visits = c["visits"].as_u64().unwrap();
                    if visits == 0 {
                        assert!(c["mean_value"].is_null());
                    } else {
                        let mv = Move::from_usi(c["move"].as_str().unwrap()).unwrap();
                        assert_eq!(
                            read_candidate(&mut input)?,
                            (move_to_hcpe_move16(mv), visits as u16)
                        );
                        if ply == 1 {
                            assert_eq!(c["mean_value"], 0.25);
                        } else {
                            assert!(c["mean_value"].is_number());
                        }
                        visited += 1;
                    }
                }
                assert_eq!(visited, record.candidate_count);
                if ply == 1 {
                    assert_ne!(row["search_value"], row["static_value"]);
                }
            }
        }
        assert!(lines.next().is_none() && input.is_empty());
        Ok(())
    }

    #[test]
    fn generate_keeps_reference_hcpe3_with_and_without_diagnostics() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for size in [1, 4] {
            let mut cli = Cli::try_parse_from([
                "gen",
                "--eval-file",
                "nn.bin",
                "--output",
                "unused",
                "--games",
                "2",
                "--visits",
                "40",
                "--max-moves",
                "16",
            ])?;
            cli.output = dir.path().join(format!("plain-{size}"));
            generate(&cli, size, |_| Ok(ReferenceEvaluator(size)))?;
            let plain = std::fs::read(&cli.output)?;
            assert_eq!(
                sha256_hex(&plain),
                "2b66aa56d1e91c9c1bdc888579f310ca67d0c500c986ee82a0f55b1c3d652381"
            );
            cli.output = dir.path().join(format!("record-{size}"));
            cli.diagnostics = Some(dir.path().join(format!("diag-{size}")));
            generate(&cli, size, |_| Ok(ReferenceEvaluator(size)))?;
            assert_eq!(plain, std::fs::read(cli.output)?);
        }
        Ok(())
    }

    #[test]
    fn opening_draw_uses_the_pruned_teacher_votes_with_forced_search() -> Result<()> {
        struct PositionValue;
        impl Evaluator for PositionValue {
            fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
                logits.fill(0.0);
                Ok((pos.key() % 101) as f32 / 100.0)
            }
        }
        let mut cli = static_cli()?;
        cli.visits = 128;
        cli.root_forced_visits_coeff = 4.0;
        let mut search = Search::new(Config {
            root_forced_visits_coeff: cli.root_forced_visits_coeff,
            max_game_ply: cli.max_moves,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        search.run(
            &mut pos,
            &mut history,
            &mut PositionValue,
            Limits {
                visits: cli.visits,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        let raw: Vec<_> = search.root_move_visits().collect();
        let pruned = search.root_policy_visits();
        let draw = |policy: &[(Move, u64)], seed| {
            sample_move(policy, &mut ChaCha8Rng::seed_from_u64(seed))
        };
        cli.seed = (0..1000)
            .find(|&seed| draw(&raw, seed) != draw(&pruned, seed))
            .context("no distinct opening draw")?;
        let game = play(&mut search, None, &mut PositionValue, &cli, 0, None)?;
        assert_eq!(game.moves[0].policy, pruned);
        assert_eq!(Some(game.moves[0].played), draw(&pruned, cli.seed));
        Ok(())
    }

    #[test]
    fn cheap_moves_skip_all_root_exploration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for size in [1, 4] {
            let mut expected = None;
            for (i, (forced, boost, noise)) in [
                (0., 0, 0.),
                (4., 0, 0.),
                (0., 500, 0.),
                (0., 0, 1.),
                (4., 500, 0.),
                (4., 0, 1.),
            ]
            .into_iter()
            .enumerate()
            {
                let mut cli = static_cli()?;
                cli.games = 1;
                cli.cheap_visits = Some(16);
                cli.cheap_probability = Some(1.0);
                cli.root_forced_visits_coeff = forced;
                cli.root_prior_boost_permille = boost;
                cli.root_dirichlet_weight = noise;
                cli.output = dir.path().join(format!("game-{size}-{i}"));
                let diag = dir.path().join(format!("diag-{size}-{i}"));
                cli.diagnostics = Some(diag.clone());
                generate(&cli, size, |_| Ok(ReferenceEvaluator(size)))?;
                let actual = (std::fs::read(cli.output)?, std::fs::read(diag)?);
                assert!(replay_games(&actual.0)?[0].candidate_counts.iter().all(|&n| n == 0));
                assert_eq!(expected.get_or_insert_with(|| actual.clone()), &actual);
            }
        }
        Ok(())
    }

    #[test]
    fn diagnostics_alias_is_rejected_before_evaluator_creation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut cli = static_cli()?;
        cli.output = dir.path().join("games");
        let subdir = dir.path().join("sub");
        std::fs::create_dir(&subdir)?;
        let file = dir.path().join("case");
        std::fs::File::create_new(file)?;
        let name = if dir.path().join("CASE").try_exists()? {
            "GAMES"
        } else {
            "games"
        };
        cli.diagnostics = Some(subdir.join("..").join(name));
        let err =
            generate::<ConstantEvaluator>(&cli, 1, |_| panic!("unexpected evaluator")).unwrap_err();
        assert_eq!(err.to_string(), "diagnostics and HCPE3 require separate files");
        assert!(!cli.output.try_exists()?);
        Ok(())
    }

    #[test]
    fn prior_boost_replays_independently_of_worker_assignment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut cli = static_cli()?;
        cli.games = 3;
        cli.max_moves = 4;
        cli.root_prior_boost_permille = 150;
        let mut files = Vec::new();
        for workers in [1, 2] {
            cli.workers = workers;
            cli.output = dir.path().join(format!("games-{workers}"));
            generate(&cli, 1, |_| Ok(ConstantEvaluator))?;
            files.push(std::fs::read(&cli.output)?);
        }
        assert_eq!(files[0], files[1]);
        assert!(replay_games(&files[0])?[0].visit_sums[0] < cli.visits - 1);
        Ok(())
    }

    #[test]
    fn dirichlet_games_replay_independently_of_worker_assignment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut cli = static_cli()?;
        cli.games = 3;
        cli.max_moves = 4;
        let mut records = Vec::new();
        for (i, (workers, weight)) in [(1, 0.0), (1, 0.25), (2, 0.25)].into_iter().enumerate() {
            cli.workers = workers;
            cli.root_dirichlet_weight = weight;
            cli.output = dir.path().join(format!("games-{i}"));
            generate(&cli, 1, |_| Ok(ConstantEvaluator))?;
            records.push(std::fs::read(&cli.output)?);
        }
        assert_ne!(records[0], records[1]);
        assert_eq!(records[1], records[2]);
        cli.root_prior_boost_permille = 3;
        assert!(
            generate(&cli, 1, |_| Ok(ConstantEvaluator))
                .unwrap_err()
                .to_string()
                .contains("cannot both be enabled")
        );
        Ok(())
    }

    #[test]
    fn leaf_proof_changes_the_root_value_without_adjudicating_the_game() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut pos = Position::new();
        pos.set_sfen("6G1k/6R2/9/9/9/9/9/p8/4K4 w G 1")?;
        let start = dir.path().join("start.hcp");
        std::fs::write(&start, pack_position_hcp(&pos))?;
        for nodes in [0, 40] {
            let diagnostics = dir.path().join(format!("diagnostics-{nodes}"));
            let cli = Cli {
                startpos_file: Some(start.clone()),
                output: dir.path().join(format!("game-{nodes}")),
                diagnostics: Some(diagnostics.clone()),
                games: 1,
                visits: 2,
                max_moves: 2,
                leaf_dfpn_nodes_limit: nodes,
                ..static_cli()?
            };
            generate(&cli, 1, |_| Ok(ConstantEvaluator))?;
            let lines = std::fs::read_to_string(diagnostics)?;
            let first: serde_json::Value = serde_json::from_str(lines.lines().next().unwrap())?;
            assert_eq!(first["search_value"], if nodes == 0 { 0.5 } else { 0.0 });
            let bytes = std::fs::read(cli.output)?;
            let mut reader = bytes.as_slice();
            let header = read_game_header(&mut reader)?.unwrap();
            assert_eq!(header.move_count, 2);
            assert_eq!(read_move_header(&mut reader)?.candidate_count, 1);
        }
        Ok(())
    }

    #[test]
    fn root_mate_ends_a_three_ply_proof_only_within_the_move_limit() -> Result<()> {
        for max_moves in [2, 3] {
            let cli = Cli {
                max_moves,
                ..static_cli()?
            };
            let config = Config {
                max_game_ply: max_moves,
                ..Config::default()
            };
            let mut solver = RootMateSearch::new(&config, 10000, 1)?;
            let mut search = Search::new(config)?;
            let mut pos = Position::new();
            pos.set_sfen("8k/9/7Rg/9/9/9/9/9/4K4 b - 1")?;
            let with = play(
                &mut search,
                Some(&mut solver),
                &mut ConstantEvaluator,
                &cli,
                0,
                Some(pos.clone()),
            )?;
            if max_moves == 3 {
                assert_eq!((with.result, with.moves.len(), with.moves[0].score), (1, 1, 30000));
            } else {
                let without = play(&mut search, None, &mut ConstantEvaluator, &cli, 0, Some(pos))?;
                let mut actual = Vec::new();
                let mut expected = Vec::new();
                with.write(&mut actual, max_moves)?;
                without.write(&mut expected, max_moves)?;
                assert_eq!(actual, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn declaration_precedes_a_mating_move() -> Result<()> {
        let cli = static_cli()?;
        let config = Config::default();
        let mut solver = RootMateSearch::new(&config, 1000, 1)?;
        let mut search = Search::new(config)?;
        let mut pos = Position::new();
        pos.set_sfen("KGG4lk/SS4R2/PPPPPP3/9/9/9/9/9/9 b R2BG 1")?;
        let game =
            play(&mut search, Some(&mut solver), &mut ConstantEvaluator, &cli, 0, Some(pos))?;
        assert_eq!(game.result, 1 | 8);
        assert!(game.moves.is_empty());
        Ok(())
    }

    #[test]
    fn audit_playthrough_records_diagnostics_through_the_mating_move() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let diagnostics = dir.path().join("games.jsonl");
        let mut pos = Position::new();
        pos.set_sfen("6G1k/6R2/9/9/9/9/9/p8/4K4 w G 1")?;
        let mut starts = NamedTempFile::new_in(dir.path())?;
        starts.write_all(&pack_position_hcp(&pos))?;
        pos.set_sfen("k1G6/2R6/9/9/9/9/9/8p/4K4 w G 1")?;
        starts.write_all(&pack_position_hcp(&pos))?;
        let mut cli = Cli {
            startpos_file: Some(starts.path().to_owned()),
            diagnostics: Some(dir.path().join("single-worker.jsonl")),
            output: dir.path().join("games.hcpe3"),
            games: 4,
            visits: 2,
            resign_threshold: Some(0.9),
            resign_consecutive: 1,
            resign_playthrough: 1.0,
            root_dfpn_nodes_limit: 1000,
            ..static_cli()?
        };
        generate(&cli, 1, |_| Ok(BlackWinsEvaluator))?;
        let bytes = std::fs::read(&cli.output)?;
        cli.workers = 2;
        cli.output = dir.path().join("two-workers.hcpe3");
        cli.diagnostics = Some(diagnostics.clone());
        generate(&cli, 1, |_| Ok(BlackWinsEvaluator))?;
        assert_eq!(bytes, std::fs::read(&cli.output)?);
        let games = replay_games(&bytes)?;
        assert_eq!(games.len(), cli.games as usize);
        let lines = std::fs::read_to_string(diagnostics)?;
        let mut lines = lines.lines();
        for (i, game) in games.iter().enumerate() {
            assert_eq!(game.result, 1);
            assert_eq!(game.candidate_counts, [1, 0]);
            for ply in 1..=game.candidate_counts.len() {
                let row: serde_json::Value =
                    serde_json::from_str(lines.next().context("missing diagnostic")?)?;
                assert_eq!(row["game"], i + 1);
                assert_eq!(row["ply"], ply);
                if ply == 1 {
                    assert!(row["search_value"].as_f64().unwrap() < 0.1);
                } else {
                    assert_eq!(row["search_value"], 1.0);
                    assert_eq!(row["candidates"], serde_json::json!([]));
                }
            }
        }
        assert_eq!(lines.next(), None);
        Ok(())
    }

    // 任意のオプションを指定しない生成は、着手の乱数列と出力のバイト列を変えない。
    #[test]
    fn default_options_keep_the_recorded_game_bytes() -> Result<()> {
        let short = constant_games(&["--visits", "40", "--max-moves", "16"], &[0, 3])?;
        assert_eq!(
            sha256_hex(&short),
            "4c28f30857a30008e2e175bcc9663e47948d73b60927a0405cb7256814484440"
        );
        let long =
            constant_games(&["--visits", "64", "--max-moves", "40", "--seed", "7"], &[0, 3])?;
        assert_eq!(
            sha256_hex(&long),
            "c38496085048fdb38a7d8afbb318c252e67f2d7f66cb93c829baef385a394022"
        );
        Ok(())
    }

    struct Replayed {
        result: u8,
        candidate_counts: Vec<u16>,
        visit_sums: Vec<u64>,
        position: Position,
    }

    fn replay_games(mut bytes: &[u8]) -> Result<Vec<Replayed>> {
        let mut games = Vec::new();
        while let Some(header) = read_game_header(&mut bytes)? {
            let mut position = start_position(&header.hcp)?;
            let mut candidate_counts = Vec::new();
            let mut visit_sums = Vec::new();
            for _ in 0..header.move_count {
                let ply = read_move_header(&mut bytes)?;
                let mut legal = MoveList::new();
                generate_legal_all(&position, &mut legal);
                let code = |mv: &Move| move_to_hcpe_move16(*mv);
                let mut visit_sum = 0;
                for _ in 0..ply.candidate_count {
                    let (candidate, visits) = read_candidate(&mut bytes)?;
                    assert!(visits > 0);
                    visit_sum += u64::from(visits);
                    assert!(legal.iter().any(|mv| code(mv) == candidate));
                }
                let played = legal
                    .iter()
                    .copied()
                    .find(|mv| code(mv) == ply.move16)
                    .context("illegal played move")?;
                position.do_move(played, position.gives_check(played));
                candidate_counts.push(ply.candidate_count);
                visit_sums.push(visit_sum);
            }
            games.push(Replayed {
                result: header.result,
                candidate_counts,
                visit_sums,
                position,
            });
        }
        Ok(games)
    }

    const CHEAP: [&str; 8] = [
        "--visits",
        "40",
        "--max-moves",
        "24",
        "--cheap-visits",
        "8",
        "--cheap-probability",
        "0.5",
    ];

    #[test]
    fn cheap_moves_advance_the_game_without_policy_candidates() -> Result<()> {
        let bytes = constant_games(&CHEAP, &[0, 1])?;
        assert_eq!(bytes, constant_games(&CHEAP, &[0, 1])?);
        for game in replay_games(&bytes)? {
            assert_eq!(game.candidate_counts.len(), 24);
            assert_eq!(game.result, 0);
            assert_eq!(game.position.game_ply(), 25);
            let cheap = game.candidate_counts.iter().filter(|&&count| count == 0).count();
            assert!((1..24).contains(&cheap), "{cheap}");
        }
        Ok(())
    }

    #[test]
    fn cheap_probability_bounds_select_every_or_no_move() -> Result<()> {
        let args = |probability| {
            let mut args = CHEAP;
            args[7] = probability;
            args
        };
        let never = constant_games(&args("0"), &[0])?;
        assert_eq!(never, constant_games(&CHEAP[..4], &[0])?);
        let always = replay_games(&constant_games(&args("1"), &[0])?)?;
        assert!(always[0].candidate_counts.iter().all(|&count| count == 0));
        Ok(())
    }

    fn played_moves(mut bytes: &[u8]) -> Result<Vec<(u16, i16)>> {
        let header = read_game_header(&mut bytes)?.context("missing game")?;
        (0..header.move_count)
            .map(|_| {
                let ply = read_move_header(&mut bytes)?;
                skip_candidates(&mut bytes, ply.candidate_count)?;
                Ok((ply.move16, ply.eval))
            })
            .collect()
    }

    #[test]
    fn cheap_moves_search_with_the_cheap_visit_limit() -> Result<()> {
        let mut always = CHEAP;
        always[7] = "1";
        let cheap = played_moves(&constant_games(&always, &[0])?)?;
        let shallow = constant_games(&["--visits", "8", "--max-moves", "24"], &[0])?;
        let deep = constant_games(&CHEAP[..4], &[0])?;
        assert_eq!(cheap, played_moves(&shallow)?);
        assert_ne!(cheap, played_moves(&deep)?);
        Ok(())
    }

    #[test]
    fn reduced_visit_limit_shrinks_quadratically_past_the_threshold() {
        let limit = |recent: &[f64]| reduced_visit_limit(600, 100, 0.9, recent);
        assert_eq!(limit(&[0.95, 0.9, 0.99]), 600);
        assert_eq!(limit(&[0.95, 0.96, 0.99]), 475);
        assert_eq!(limit(&[0.05, 0.04, 0.01]), 475);
        assert_eq!(limit(&[1.0, 1.0, 1.0]), 100);
        assert_eq!(limit(&[0.0]), 100);
        assert_eq!(limit(&[0.99, 0.01, 0.99]), 600);
        assert_eq!(reduced_visit_limit(40, 40, 0.5, &[1.0]), 40);
    }

    const REDUCED: [&str; 8] = [
        "--visits",
        "40",
        "--max-moves",
        "40",
        "--reduce-visits-threshold",
        "0.9",
        "--reduced-visits",
        "10",
    ];

    #[test]
    fn one_sided_games_search_fewer_visits_after_the_lookback() -> Result<()> {
        let bytes = games_with(&mut BlackWinsEvaluator, &REDUCED, &[0])?;
        assert_eq!(bytes, games_with(&mut BlackWinsEvaluator, &REDUCED, &[0])?);
        let game = &replay_games(&bytes)?[0];
        assert_eq!(game.visit_sums[..3], [39; 3]);
        // 手数上限の引き分けが探索に見える終盤は勝率が下がるので、その手前までを見る。
        assert_eq!(game.visit_sums[3..12], [9; 9]);

        let balanced = constant_games(&REDUCED, &[0])?;
        assert_eq!(balanced, constant_games(&REDUCED[..4], &[0])?);
        Ok(())
    }

    #[test]
    fn cheap_draw_takes_precedence_over_reduced_visits() -> Result<()> {
        let args = [
            &REDUCED[..],
            &["--cheap-visits", "4", "--cheap-probability", "1"],
        ]
        .concat();
        let cheap = games_with(&mut BlackWinsEvaluator, &args, &[0])?;
        let shallow = ["--visits", "4", "--max-moves", "40"];
        assert_eq!(
            played_moves(&cheap)?,
            played_moves(&games_with(&mut BlackWinsEvaluator, &shallow, &[0])?)?
        );
        Ok(())
    }

    #[test]
    fn visit_budget_options_are_validated_together() {
        let parse = |extra: &[&str]| {
            let base = [
                "nnue_mcts_gensfen",
                "--eval-file",
                "nn.bin",
                "--output",
                "games.hcpe3",
            ];
            Cli::try_parse_from(base.iter().chain(extra)).and_then(|cli| {
                cli.validate().map_err(|error| {
                    clap::Error::raw(clap::error::ErrorKind::ValueValidation, error)
                })
            })
        };
        assert!(parse(&["--cheap-visits", "8"]).is_err());
        assert!(parse(&["--reduce-visits-threshold", "0.9"]).is_err());
        assert!(parse(&["--reduce-visits-lookback", "10"]).is_err());
        assert!(parse(&["--reduced-visits", "10"]).is_err());
        assert!(parse(&["--reduce-visits-threshold", "1", "--reduced-visits", "10"]).is_err());
        assert!(parse(&["--reduce-visits-threshold", "0.4", "--reduced-visits", "10"]).is_err());
        let over = [
            "--visits",
            "40",
            "--reduce-visits-threshold",
            "0.9",
            "--reduced-visits",
            "41",
        ];
        assert!(parse(&over).is_err());
        assert!(parse(&["--cheap-probability", "0.5"]).is_err());
        assert!(parse(&["--cheap-visits", "8", "--cheap-probability", "1.5"]).is_err());
        assert!(
            parse(&[
                "--visits",
                "40",
                "--cheap-visits",
                "41",
                "--cheap-probability",
                "0.5"
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "--visits",
                "40",
                "--cheap-visits",
                "40",
                "--cheap-probability",
                "0.5"
            ])
            .is_ok()
        );
    }

    fn static_cli() -> Result<Cli> {
        Ok(Cli::try_parse_from([
            "nnue_mcts_gensfen",
            "--eval-file",
            "nn.bin",
            "--output",
            "games.hcpe3",
            "--visits",
            "40",
            "--max-moves",
            "4",
            "--prior",
            "static",
        ])?)
    }

    #[test]
    fn static_prior_writes_repeatable_hcpe3() -> Result<()> {
        let _eval_guard = EVAL_LOCK.lock().unwrap();
        set_material_level(MaterialLevel::Lv1);
        let cli = static_cli()?;
        let config = Config {
            max_game_ply: cli.max_moves,
            ..Config::default()
        };
        let mut evaluator = LeafEvaluator::new(&cli, &config)?;
        let mut search = Search::new(config)?;
        let mut first = Vec::new();
        let mut second = Vec::new();
        play(&mut search, None, &mut evaluator, &cli, 0, None)?.write(&mut first, cli.max_moves)?;
        play(&mut search, None, &mut evaluator, &cli, 0, None)?
            .write(&mut second, cli.max_moves)?;
        assert_eq!(first, second);
        let header = read_game_header(&mut first.as_slice())?.context("missing game")?;
        assert_eq!(header.move_count, 4);
        Ok(())
    }

    #[test]
    fn static_prior_ranks_free_capture_first() -> Result<()> {
        let _eval_guard = EVAL_LOCK.lock().unwrap();
        set_material_level(MaterialLevel::Lv1);
        let mut position = Position::new();
        position.set_sfen("4k4/9/9/4r4/4G4/9/9/9/4K4 b - 1")?;
        let capture = position.to_move(Move::from_usi("5e5d").unwrap()).unwrap();
        let mut legal = MoveList::new();
        generate_legal_all(&position, &mut legal);
        assert!(legal.contains(capture));

        let mut cli = static_cli()?;
        for temperature in [cli.prior_temperature, f64::MIN_POSITIVE] {
            cli.prior_temperature = temperature;
            let mut evaluator = LeafEvaluator::new(&cli, &Config::default())?;
            let mut logits = [f32::NAN; MAX_MOVE_LABEL_NUM];
            let value = evaluator.evaluate(&position, &mut logits)?;
            let uniform = LeafEvaluator::new(
                &Cli {
                    prior: Prior::Uniform,
                    ..static_cli()?
                },
                &Config::default(),
            )?
            .evaluate(&position, &mut [0.0; MAX_MOVE_LABEL_NUM])?;
            assert_eq!(value.to_bits(), uniform.to_bits());
            assert!(logits.iter().all(|x| x.is_finite()));
            let label = |mv| make_move_label(mv, position.side_to_move());
            assert!(
                legal
                    .iter()
                    .filter(|&&mv| mv != capture)
                    .all(|&mv| logits[label(mv)] < logits[label(capture)])
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_prior_scores_bound_nonterminal_cp() {
        let win = prior_score_cp(Some(Outcome::Loss), || unreachable!());
        let loss = prior_score_cp(Some(Outcome::Win), || unreachable!());
        let strong = prior_score_cp(None, || -30_000);
        let weak = prior_score_cp(None, || 30_000);

        assert_eq!(win, Value::MATE.to_cp());
        assert_eq!(loss, -Value::MATE.to_cp());
        assert_eq!(strong, win - 1);
        assert_eq!(weak, loss + 1);
    }

    #[cfg(feature = "nnue-arch")]
    #[test]
    fn nnue_child_matches_full_evaluation_and_undo_restores_parent() -> Result<()> {
        use rshogi_core::eval::disable_material;
        use rshogi_core::nnue::net_delta::test_utils::build_synthetic_layer_stacks;
        use rshogi_core::nnue::{
            HALFKA_HM_DIMENSIONS, LayerStackBucketMode, clear_nnue, configure_layer_stack_routing,
            init_nnue_from_bytes,
        };

        let _eval_guard = EVAL_LOCK.lock().unwrap();
        disable_material();
        const L1: usize = 64;
        let mut net =
            build_synthetic_layer_stacks("HalfKaHmMerged", HALFKA_HM_DIMENSIONS, L1, 16, 32, 1);
        let ft_start = net.ft_biases + L1;
        let ft_end = ft_start + HALFKA_HM_DIMENSIONS * L1;
        let (rows, _) = net.bytes[ft_start..ft_end].as_chunks_mut::<L1>();
        // 一手で特徴インデックスが変わると評価にも反映されるよう、行ごとに重みを変える。
        for (index, row) in rows.iter_mut().enumerate() {
            row.fill((index % 13 + 1) as u8);
        }
        init_nnue_from_bytes(&net.bytes)?;
        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 1, Some(1))
            .map_err(anyhow::Error::msg)?;

        let mut position = Position::new();
        position.set_sfen("4k4/9/9/4r4/4G4/9/9/9/4K4 b - 1")?;
        let mut stacks = NnueStacks::new();
        let full = NnueEvaluator::new().context("NNUE evaluator is unavailable")?;
        let parent = stacks.evaluate(&position);
        assert_eq!(parent, full.evaluate(&position));
        let mut children = [0; 2];
        for (usi, score) in ["5e5d", "5e4e"].into_iter().zip(&mut children) {
            let mv = position.to_move(Move::from_usi(usi).unwrap()).unwrap();
            let dirty = position.do_move(mv, position.gives_check(mv));
            stacks.push(dirty);
            let child = stacks.evaluate(&position);
            assert_eq!(child, full.evaluate(&position), "{usi}");
            *score = child;
            stacks.pop();
            position.undo_move(mv);
            assert_eq!(stacks.evaluate(&position), parent, "{usi}");
        }
        assert_ne!(children[0], children[1]);
        clear_nnue();
        Ok(())
    }

    #[test]
    fn child_repetition_matches_mcts_beyond_sixteen_plies() -> Result<()> {
        let mut position = Position::new();
        position.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&position);
        let cycle = [
            "5i6i", "5a6a", "6i7i", "6a7a", "7i8i", "7a8a", "8i9i", "8a9a", "9i9h", "9a9b", "9h8h",
            "9b8b", "8h7h", "8b7b", "7h6h", "7b6b", "6h5h", "6b5b", "5h5i", "5b5a",
        ];
        for usi in cycle.into_iter().cycle().take(3 * cycle.len() - 1) {
            let mv = position.to_move(Move::from_usi(usi).unwrap()).unwrap();
            position.do_move(mv, position.gives_check(mv));
            history.push(&position);
        }
        let mut child = position.clone();
        let mv = child.to_move(Move::from_usi("5b5a").unwrap()).unwrap();
        child.do_move(mv, child.gives_check(mv));
        history.push(&child);
        assert_eq!(history.outcome(), Some(Outcome::Draw));
        assert_eq!(child_repetition(&position, &child), history.outcome());
        Ok(())
    }

    #[test]
    fn qsearch_prior_accounts_for_recapture() -> Result<()> {
        let _eval_guard = EVAL_LOCK.lock().unwrap();
        set_material_level(MaterialLevel::Lv1);
        let mut position = Position::new();
        position.set_sfen("4k4/9/5g3/4r4/4G4/9/9/9/4K4 b - 1")?;
        let capture = position.to_move(Move::from_usi("5e5d").unwrap()).unwrap();
        let label = make_move_label(capture, position.side_to_move());
        let config = Config::default();
        let mut cli = static_cli()?;
        let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
        let static_value = LeafEvaluator::new(&cli, &config)?.evaluate(&position, &mut logits)?;
        let capture_logit = logits[label];
        cli.prior = Prior::Qsearch;
        let qsearch_value = LeafEvaluator::new(&cli, &config)?.evaluate(&position, &mut logits)?;
        assert_eq!(static_value.to_bits(), qsearch_value.to_bits());
        assert!(logits[label] < capture_logit);
        Ok(())
    }
}
