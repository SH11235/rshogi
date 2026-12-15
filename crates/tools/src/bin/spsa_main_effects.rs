//! `spsa --dispatch async` の記録から、摂動した各 param の勝敗への主効果を回帰で求める。
//!
//! pair ごとに plus と minus の差 (engine へ送った値の差) を説明変数、pair の 2 局の plus 視点の
//! 得点の和を目的変数にして最小二乗で当てる。学習率 0 の run なら θ が動かないので、
//! 多数の有効/無効・係数の効果を 1 回の対局でまとめて測れる。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

const JOURNAL_FILE: &str = "journal.jsonl";
const INITIAL_SNAPSHOT: &str = "snapshots/snapshot-000000.json";
/// 95% 区間の正規近似の係数。
const Z_95: f64 = 1.959_963_984_540_054;

#[derive(Parser)]
#[command(about = "spsa --dispatch async の記録から各 param の主効果を回帰で求める")]
struct Cli {
    /// `spsa --dispatch async` の run-dir
    #[arg(long)]
    run_dir: PathBuf,
}

#[derive(Deserialize)]
struct Definition {
    name: String,
    type_name: String,
    active: bool,
    r_end: String,
}

/// engine へ送る値の形。spsa は int・bool を整数に、それ以外を小数 6 桁に丸めて送る。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueKind {
    Integer,
    Real,
}

impl ValueKind {
    fn from_type_name(type_name: &str) -> Self {
        if type_name.eq_ignore_ascii_case("int") || type_name.eq_ignore_ascii_case("bool") {
            Self::Integer
        } else {
            Self::Real
        }
    }

    /// journal の値 (丸め前の場合がある) を engine へ送った値に直す。
    fn sent(self, value: f64) -> f64 {
        match self {
            Self::Integer => value.round(),
            Self::Real => format!("{value:.6}").parse().unwrap_or(value),
        }
    }
}

#[derive(Deserialize)]
struct InitialSnapshot {
    definitions: Option<Vec<Definition>>,
}

#[derive(Deserialize)]
struct Game {
    plus_score: i8,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum JournalLine {
    Dispatch {
        pair_id: u32,
        attempt: u32,
        plus: Vec<String>,
        minus: Vec<String>,
    },
    Received {
        pair_id: u32,
        attempt: u32,
        games: [Game; 2],
    },
    #[serde(other)]
    Other,
}

/// 説明変数の列 (切片 + param) ごとの正規方程式の和。pair 数に依存しない大きさで持つ。
struct Design {
    columns: usize,
    xtx: Vec<f64>,
    xty: Vec<f64>,
    yty: f64,
    pairs: u64,
    /// param ごとに plus と minus の差が 0 でなかった pair の数。
    varied: Vec<u64>,
}

impl Design {
    fn new(params: usize) -> Self {
        let columns = params + 1;
        Self {
            columns,
            xtx: vec![0.0; columns * columns],
            xty: vec![0.0; columns],
            yty: 0.0,
            pairs: 0,
            varied: vec![0; params],
        }
    }

    fn add(&mut self, deltas: &[f64], y: f64) {
        let row = |j: usize| if j == 0 { 1.0 } else { deltas[j - 1] };
        for a in 0..self.columns {
            let xa = row(a);
            self.xty[a] += xa * y;
            for b in 0..self.columns {
                self.xtx[a * self.columns + b] += xa * row(b);
            }
        }
        self.yty += y * y;
        self.pairs += 1;
        for (count, &delta) in self.varied.iter_mut().zip(deltas) {
            if delta != 0.0 {
                *count += 1;
            }
        }
    }
}

struct PendingDispatch {
    attempt: u32,
    deltas: Vec<f64>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct ReadStats {
    /// 対応する dispatch が無い、または attempt の食い違う received。spsa の journal では通常 0。
    skipped_received: u64,
}

fn parse_values(values: &[String], pair_id: u32) -> Result<Vec<f64>> {
    values
        .iter()
        .map(|text| {
            text.parse::<f64>()
                .with_context(|| format!("pair {pair_id}: invalid value {text}"))
        })
        .collect()
}

/// journal を 1 行ずつ読み、received のある pair だけを、その attempt の dispatch の値で数える。
fn accumulate(mut journal: impl BufRead, kinds: &[ValueKind]) -> Result<(Design, ReadStats)> {
    let params = kinds.len();
    let mut design = Design::new(params);
    let mut stats = ReadStats::default();
    let mut pending: HashMap<u32, PendingDispatch> = HashMap::new();
    let mut line = String::new();
    let mut line_no = 0u64;
    loop {
        line.clear();
        if journal.read_line(&mut line)? == 0 {
            break;
        }
        line_no += 1;
        // spsa と同じく、改行で終わらない最終行は書き込み途中の断片として捨てる。
        let Some(text) = line.strip_suffix('\n') else {
            eprintln!("warning: ignoring an unterminated last journal line {line_no}");
            break;
        };
        let parsed: JournalLine =
            serde_json::from_str(text).with_context(|| format!("journal line {line_no}"))?;
        match parsed {
            JournalLine::Dispatch {
                pair_id,
                attempt,
                plus,
                minus,
            } => {
                let plus = parse_values(&plus, pair_id)?;
                let minus = parse_values(&minus, pair_id)?;
                ensure!(
                    plus.len() == params && minus.len() == params,
                    "pair {pair_id}: dispatch has {} / {} values, expected {params} active params",
                    plus.len(),
                    minus.len()
                );
                let deltas = plus
                    .iter()
                    .zip(&minus)
                    .zip(kinds)
                    .map(|((&p, &m), kind)| kind.sent(p) - kind.sent(m))
                    .collect();
                pending.insert(pair_id, PendingDispatch { attempt, deltas });
            }
            JournalLine::Received {
                pair_id,
                attempt,
                games,
            } => match pending.remove(&pair_id) {
                Some(dispatch) if dispatch.attempt == attempt => {
                    let y = games.iter().map(|game| f64::from(game.plus_score)).sum();
                    design.add(&dispatch.deltas, y);
                }
                Some(dispatch) => {
                    pending.insert(pair_id, dispatch);
                    stats.skipped_received += 1;
                }
                None => stats.skipped_received += 1,
            },
            JournalLine::Other => {}
        }
    }
    Ok((design, stats))
}

/// 対称行列の逆行列 (Gauss-Jordan、部分 pivot)。特異なら None。
fn invert(matrix: &[f64], n: usize) -> Option<Vec<f64>> {
    let mut a = matrix.to_vec();
    let mut inv = vec![0.0; n * n];
    for i in 0..n {
        inv[i * n + i] = 1.0;
    }
    for col in 0..n {
        let pivot =
            (col..n).max_by(|&x, &y| a[x * n + col].abs().total_cmp(&a[y * n + col].abs()))?;
        if a[pivot * n + col].abs() <= 1e-12 {
            return None;
        }
        for k in 0..n {
            a.swap(col * n + k, pivot * n + k);
            inv.swap(col * n + k, pivot * n + k);
        }
        let d = a[col * n + col];
        for k in 0..n {
            a[col * n + k] /= d;
            inv[col * n + k] /= d;
        }
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = a[row * n + col];
            if factor == 0.0 {
                continue;
            }
            for k in 0..n {
                a[row * n + k] -= factor * a[col * n + k];
                inv[row * n + k] -= factor * inv[col * n + k];
            }
        }
    }
    Some(inv)
}

#[derive(Debug)]
struct Effect {
    /// 説明変数 1 単位あたりの pair の得点の和 (plus 視点、-2〜2) の変化。
    beta: f64,
    se: f64,
}

#[derive(Debug)]
struct Fit {
    intercept: Effect,
    /// param の順。差が一度も付かなかった param は None。
    effects: Vec<Option<Effect>>,
    residual_df: u64,
}

fn fit(design: &Design) -> Result<Fit> {
    let used: Vec<usize> = std::iter::once(0)
        .chain((0..design.varied.len()).filter(|&j| design.varied[j] > 0).map(|j| j + 1))
        .collect();
    let p = used.len();
    ensure!(
        design.pairs > p as u64,
        "need more confirmed pairs ({}) than regression columns ({p})",
        design.pairs
    );
    let n = design.columns;
    let sub: Vec<f64> = used
        .iter()
        .flat_map(|&a| used.iter().map(move |&b| design.xtx[a * n + b]))
        .collect();
    // 列の大きさ (bool の ±1 と小さい摂動幅の係数) が桁で違っても特異の判定が狂わないよう、
    // 対角で正規化した行列を逆にしてから戻す。
    let scale: Vec<f64> = (0..p).map(|i| sub[i * p + i].sqrt()).collect();
    let normalized: Vec<f64> = (0..p * p).map(|k| sub[k] / (scale[k / p] * scale[k % p])).collect();
    let Some(normalized_inverse) = invert(&normalized, p) else {
        bail!("the perturbation design is singular; some params always move together");
    };
    let inverse: Vec<f64> = (0..p * p)
        .map(|k| normalized_inverse[k] / (scale[k / p] * scale[k % p]))
        .collect();
    let xty: Vec<f64> = used.iter().map(|&a| design.xty[a]).collect();
    let beta: Vec<f64> =
        (0..p).map(|i| (0..p).map(|j| inverse[i * p + j] * xty[j]).sum()).collect();
    let explained: f64 = beta.iter().zip(&xty).map(|(b, y)| b * y).sum();
    let residual_df = design.pairs - p as u64;
    let sigma2 = ((design.yty - explained) / residual_df as f64).max(0.0);
    let effect = |i: usize| Effect {
        beta: beta[i],
        se: (sigma2 * inverse[i * p + i]).max(0.0).sqrt(),
    };
    let mut effects: Vec<Option<Effect>> = (0..design.varied.len()).map(|_| None).collect();
    for (i, &column) in used.iter().enumerate().skip(1) {
        effects[column - 1] = Some(effect(i));
    }
    Ok(Fit {
        intercept: effect(0),
        effects,
        residual_df,
    })
}

/// pair の得点の和の変化 `beta` を、1 局の勝率 0.5 + beta / 4 の Elo 差に直す。
fn beta_to_elo(beta: f64) -> Option<f64> {
    let score = 0.5 + beta / 4.0;
    (score > 0.0 && score < 1.0).then(|| 400.0 * (score / (1.0 - score)).log10())
}

fn format_elo(beta: f64) -> String {
    beta_to_elo(beta).map_or_else(|| "-".to_string(), |elo| format!("{elo:+.1}"))
}

/// active な param の名前と送る値の形、学習率が 0 でない (θ が動く) param の名前。
fn read_active_params(run_dir: &Path) -> Result<(Vec<String>, Vec<ValueKind>, Vec<String>)> {
    let path = run_dir.join(INITIAL_SNAPSHOT);
    let file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
    let snapshot: InitialSnapshot = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("parse {}", path.display()))?;
    let definitions = snapshot
        .definitions
        .with_context(|| format!("{} has no param definitions", path.display()))?;
    let active: Vec<Definition> = definitions.into_iter().filter(|d| d.active).collect();
    let moving = active
        .iter()
        .filter(|d| d.r_end.parse::<f64>() != Ok(0.0))
        .map(|d| d.name.clone())
        .collect();
    let kinds = active.iter().map(|d| ValueKind::from_type_name(&d.type_name)).collect();
    Ok((active.into_iter().map(|d| d.name).collect(), kinds, moving))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let journal_path = cli.run_dir.join(JOURNAL_FILE);
    if !journal_path.exists() {
        bail!(
            "{} not found; only `spsa --dispatch async` runs are supported \
             (batch runs share one perturbation across the whole batch)",
            journal_path.display()
        );
    }
    let (names, kinds, moving) = read_active_params(&cli.run_dir)?;
    if !moving.is_empty() {
        eprintln!(
            "warning: r_end is not 0 for {}; θ moves during the run, so effects mix the update and the perturbation",
            moving.join(", ")
        );
    }
    let journal = BufReader::new(
        File::open(&journal_path).with_context(|| format!("open {}", journal_path.display()))?,
    );
    let (design, stats) = accumulate(journal, &kinds)?;
    let fit = fit(&design)?;
    println!("received_pairs={} residual_df={}", design.pairs, fit.residual_df);
    if stats.skipped_received > 0 {
        println!("skipped_received={}", stats.skipped_received);
    }
    println!(
        "intercept beta={:+.4} se={:.4} (plus と minus の差が全部 0 の pair の plus 視点の得点の和)",
        fit.intercept.beta, fit.intercept.se
    );
    println!(
        "param\tvaried_pairs\tbeta\tse\tci95_low\tci95_high\telo\telo_ci95_low\telo_ci95_high"
    );
    for ((name, effect), varied) in names.iter().zip(&fit.effects).zip(&design.varied) {
        match effect {
            Some(effect) => {
                let low = effect.beta - Z_95 * effect.se;
                let high = effect.beta + Z_95 * effect.se;
                println!(
                    "{name}\t{varied}\t{:+.4}\t{:.4}\t{low:+.4}\t{high:+.4}\t{}\t{}\t{}",
                    effect.beta,
                    effect.se,
                    format_elo(effect.beta),
                    format_elo(low),
                    format_elo(high)
                );
            }
            None => println!("{name}\t0\t-\t-\t-\t-\t-\t-\t-"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    fn dispatch(pair_id: u32, attempt: u32, plus: &[f64], minus: &[f64]) -> String {
        let text = |values: &[f64]| values.iter().map(|v| format!("{v:?}")).collect::<Vec<_>>();
        serde_json::json!({
            "kind": "dispatch", "pair_id": pair_id, "attempt": attempt, "dispatch_k": pair_id,
            "start_pos_index": 0, "flips": "", "plus": text(plus), "minus": text(minus),
        })
        .to_string()
    }

    fn received(pair_id: u32, attempt: u32, scores: [i8; 2]) -> String {
        let game = |score: i8| serde_json::json!({"plus_is_black": true, "plus_score": score, "reason": "resign", "plies": 1});
        serde_json::json!({
            "kind": "received", "pair_id": pair_id, "attempt": attempt,
            "games": [game(scores[0]), game(scores[1])],
        })
        .to_string()
    }

    #[test]
    fn recovers_planted_main_effects_and_ignores_null_params() {
        let mut rng = StdRng::seed_from_u64(7);
        let mut journal = String::new();
        let pairs = 4000;
        for pair_id in 0..pairs {
            // bool 2 個 (強い効果・効果なし) と、係数 1 個 (plus と minus の差が ±2)。
            let flips: Vec<f64> =
                (0..3).map(|_| if rng.random::<bool>() { 1.0 } else { -1.0 }).collect();
            let plus = [
                (1.0 + flips[0]) / 2.0,
                (1.0 + flips[1]) / 2.0,
                10.0 + flips[2],
            ];
            let minus = [
                (1.0 - flips[0]) / 2.0,
                (1.0 - flips[1]) / 2.0,
                10.0 - flips[2],
            ];
            // 1 局の plus の勝率: 0.5 + 0.2 × (bool 0 の差) + 0.05 × (係数の差)
            let p_win = 0.5 + 0.2 * flips[0] + 0.05 * (2.0 * flips[2]);
            let mut score = || if rng.random::<f64>() < p_win { 1 } else { -1 };
            let scores = [score(), score()];
            journal.push_str(&dispatch(pair_id, 0, &plus, &minus));
            journal.push('\n');
            journal.push_str(&received(pair_id, 0, scores));
            journal.push('\n');
        }
        let (design, stats) = accumulate(journal.as_bytes(), &[ValueKind::Integer; 3]).unwrap();
        assert_eq!(design.pairs, u64::from(pairs));
        assert_eq!(stats, ReadStats::default());
        let fit = fit(&design).unwrap();
        let effects: Vec<&Effect> = fit.effects.iter().map(|e| e.as_ref().unwrap()).collect();
        // 1 局の勝率が 0.2 上がると 1 局の得点の期待値は 0.4、2 局で 0.8。
        let within =
            |effect: &Effect, expected: f64| (effect.beta - expected).abs() < 4.0 * effect.se;
        assert!(within(effects[0], 0.8), "{:?}", effects[0]);
        assert!(within(effects[1], 0.0), "{:?}", effects[1]);
        assert!(within(effects[2], 0.2), "{:?}", effects[2]);
        assert!(effects[0].beta - Z_95 * effects[0].se > 0.0);
        assert!(within(&fit.intercept, 0.0), "{:?}", fit.intercept);
    }

    #[test]
    fn only_received_pairs_of_the_current_attempt_are_counted() {
        let lines = [
            dispatch(0, 0, &[1.0], &[0.0]),
            dispatch(1, 0, &[0.0], &[1.0]),
            // pair 0 は attempt 1 でやり直した。attempt 0 の結果と 2 回目の結果は数えない。
            dispatch(0, 1, &[1.0], &[0.0]),
            received(0, 0, [1, 1]),
            received(0, 1, [1, -1]),
            received(0, 1, [1, 1]),
            received(1, 0, [-1, -1]),
            // dispatch だけで結果の無い pair は数えない。
            dispatch(2, 0, &[1.0], &[0.0]),
            serde_json::json!({"kind": "accept", "pair_id": 0}).to_string(),
        ];
        let journal = lines.join("\n") + "\n{\"kind\":\"recei";
        let (design, stats) = accumulate(journal.as_bytes(), &[ValueKind::Integer; 1]).unwrap();
        assert_eq!(design.pairs, 2);
        assert_eq!(stats.skipped_received, 2);
        assert_eq!(design.yty, 0.0 + 4.0);
        assert_eq!(design.varied, [2]);

        let broken = format!("{}\nnot json\n{}\n", lines[0], lines[3]);
        assert!(accumulate(broken.as_bytes(), &[ValueKind::Integer; 1]).is_err());
        // 改行で終わる壊れた最終行は、書き込み途中の断片ではないのでエラーにする。
        let broken_last = format!("{}\nnot json\n", lines[0]);
        assert!(accumulate(broken_last.as_bytes(), &[ValueKind::Integer; 1]).is_err());
        assert!(
            accumulate(format!("{}\n", lines[0]).as_bytes(), &[ValueKind::Integer; 2]).is_err()
        );
    }

    #[test]
    fn params_that_never_vary_are_reported_without_an_effect() {
        let mut journal = String::new();
        for pair_id in 0..10u32 {
            let flip = if pair_id % 2 == 0 { 1.0 } else { 0.0 };
            journal.push_str(&dispatch(pair_id, 0, &[flip, 5.0], &[1.0 - flip, 5.0]));
            journal.push('\n');
            let score = if pair_id % 3 == 0 { 1 } else { -1 };
            journal.push_str(&received(pair_id, 0, [score, 1]));
            journal.push('\n');
        }
        let (design, _) = accumulate(journal.as_bytes(), &[ValueKind::Integer; 2]).unwrap();
        let fit = fit(&design).unwrap();
        assert!(fit.effects[0].is_some());
        assert!(fit.effects[1].is_none());
        assert_eq!(fit.residual_df, 8);
    }

    #[test]
    fn small_coefficient_perturbations_are_not_mistaken_for_singular_designs() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut journal = String::new();
        for pair_id in 0..200u32 {
            let a = if rng.random::<bool>() { 1.0 } else { -1.0 };
            let b = if rng.random::<bool>() { 1e-6 } else { -1e-6 };
            journal.push_str(&dispatch(pair_id, 0, &[(1.0 + a) / 2.0, b], &[(1.0 - a) / 2.0, -b]));
            journal.push('\n');
            let score = if rng.random::<bool>() { 1 } else { -1 };
            journal.push_str(&received(pair_id, 0, [score, -score]));
            journal.push('\n');
        }
        let kinds = [ValueKind::Integer, ValueKind::Real];
        let (design, _) = accumulate(journal.as_bytes(), &kinds).unwrap();
        let fit = fit(&design).unwrap();
        assert!(fit.effects.iter().all(Option::is_some));

        // 2 つの param がいつも同じ向きに動くと、効果を分けられない。
        let mut together = String::new();
        for pair_id in 0..20u32 {
            let a = if pair_id % 2 == 0 { 1.0 } else { 0.0 };
            together.push_str(&dispatch(pair_id, 0, &[a, a], &[1.0 - a, 1.0 - a]));
            together.push('\n');
            together.push_str(&received(pair_id, 0, [1, -1]));
            together.push('\n');
        }
        let (design, _) = accumulate(together.as_bytes(), &[ValueKind::Integer; 2]).unwrap();
        assert!(fit_design_is_singular(&design));
    }

    fn fit_design_is_singular(design: &Design) -> bool {
        fit(design).is_err_and(|error| error.to_string().contains("singular"))
    }

    #[test]
    fn differences_use_the_values_actually_sent_to_the_engine() {
        let journal = [
            dispatch(0, 0, &[0.5000004, 5.4], &[0.4999996, 4.6]),
            received(0, 0, [1, 1]),
            dispatch(1, 0, &[0.5000006, 4.4], &[0.4999994, 5.5]),
            received(1, 0, [1, -1]),
        ]
        .join("\n")
            + "\n";
        let kinds = [ValueKind::Real, ValueKind::Integer];
        let (design, _) = accumulate(journal.as_bytes(), &kinds).unwrap();
        // 小数 6 桁に丸めると pair 0 の実数の差は 0、pair 1 は 0.000002。整数は 5 - 5 = 0 と 4 - 6 = -2。
        assert_eq!(design.varied, [1, 1]);
        let n = design.columns;
        assert!((design.xtx[n + 1] - 0.000002f64.powi(2)).abs() < 1e-18);
        assert_eq!(design.xtx[2 * n + 2], 4.0);
    }

    #[test]
    fn elo_conversion_is_symmetric_and_bounded() {
        assert_eq!(beta_to_elo(0.0), Some(0.0));
        let up = beta_to_elo(0.4).unwrap();
        let down = beta_to_elo(-0.4).unwrap();
        assert!((up + down).abs() < 1e-9);
        // 1 局の勝率 0.6 は約 +70.4 Elo。
        assert!((up - 70.4).abs() < 0.1, "{up}");
        assert_eq!(beta_to_elo(2.0), None);
        assert_eq!(beta_to_elo(-2.0), None);
    }
}
