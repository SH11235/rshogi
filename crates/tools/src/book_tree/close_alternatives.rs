use super::{
    audit::reject_same_file,
    exits::{
        disk::{Sorter, read_record},
        output_temp,
    },
    master_index::MasterIndex,
    master_table::{Row, mean_eval, read_rows, read_value_kind},
    model::child,
    reply_graph::SideArg,
    schema::{self, Schema},
    targets::{Line, MAX_DEPTH, MAX_EXTRA, MAX_PRIORITY, Opts},
    walk,
};
use crate::book_db::position_from_sfen;
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use rshogi_core::types::{PieceType, Square};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::PathBuf,
};

mod reach;

use reach::{ReachIndex, VisitBudget};

const HEADER: &str = "key\tply\tside\tweight\tweight_source\tanchor_ply\tmain_move\tmain_value_black\tmain_value_kind\talt_move\talt_value_black\talt_value_kind\tgap\tmoves\tramu\tmover";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Mover {
    Ramu,
    Opponent,
    Both,
}

impl Mover {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ramu => "ramu",
            Self::Opponent => "opponent",
            Self::Both => "both",
        }
    }
}

#[derive(Args, Debug)]
pub(super) struct CloseAlternativesArgs {
    /// 定跡の元データの表
    #[arg(long)]
    master: PathBuf,
    /// 元データの語彙・読み条件のディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// main と候補手の差の上限 (手番側の cp)
    #[arg(long, default_value_t = 30)]
    gap: u32,
    /// 対象局面の SFEN 手数の下限
    #[arg(long, default_value_t = 1)]
    min_ply: usize,
    /// 対象局面の手番
    #[arg(long, value_enum, default_value = "both")]
    side: SideArg,
    /// RAMU として辿る側
    #[arg(long, value_enum, default_value = "both")]
    ramu: SideArg,
    /// RAMU 側を選ぶ前に絞り込む対象局面の手番
    #[arg(long, value_enum, default_value = "both")]
    mover: Mover,
    /// 相手の手の頻度 (キー順のテキスト .db)
    #[arg(long)]
    opp_freq: Option<PathBuf>,
    /// 到達重みの下限
    #[arg(long, default_value_t = 0.0001)]
    weight_floor: f64,
    /// 重みを継承するときに辿る辺の数の上限
    #[arg(long, default_value_t = 10_000_000)]
    max_visits: usize,
    /// 候補手の一覧 TSV
    #[arg(long)]
    table: PathBuf,
    /// 木のキュー JSON Lines の出力先
    #[arg(long)]
    enqueue_out: Option<PathBuf>,
    /// キューの id の接頭辞
    #[arg(long, default_value = "ca")]
    id_prefix: String,
    /// 木の段数
    #[arg(long, default_value_t = 3)]
    depth: usize,
    /// キューの priority
    #[arg(long, default_value_t = 50)]
    priority: u32,
    /// 相手の手番で伸ばす上位の手の数
    #[arg(long, default_value_t = 3)]
    opp_n: usize,
    /// キューに書く局面数の上限
    #[arg(long, default_value_t = 200)]
    max_rows: usize,
}

#[derive(Serialize, Deserialize)]
struct EvaluatedMove {
    usi: String,
    value_black: i64,
    kind: String,
}

impl EvaluatedMove {
    fn new(row: &Row, value: i64, sign: i64) -> Self {
        Self {
            usi: row.get("move").to_owned(),
            value_black: value * sign,
            kind: row.get("value_kind").to_owned(),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum WeightSource {
    Walk,
    Inherited,
}

impl WeightSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Walk => "walk",
            Self::Inherited => "inherited",
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct ReachWeight {
    value: f64,
    source: WeightSource,
    anchor_ply: usize,
}

fn main_ply(main: &Row) -> Result<Option<usize>> {
    let ply = main.get("ply");
    (!ply.is_empty())
        .then(|| ply.parse())
        .transpose()
        .context("main の ply が不正です")
}

fn descending_weight_key(weight: f64) -> String {
    // 非負の f64 のビット順を反転し、外部ソートの昇順で重みの降順にする。
    format!("{:016x}", !weight.to_bits())
}

fn redundant_unpromotion(key: &str, main: &str, other: &str) -> Result<bool> {
    if main.strip_suffix('+') != Some(other) || other.len() != 4 {
        return Ok(false);
    }
    let Some(from) = other.get(..2).and_then(Square::from_usi) else {
        return Ok(false);
    };
    let pos = position_from_sfen(&format!("{key} 1"))?;
    Ok(matches!(
        pos.piece_on(from).piece_type(),
        PieceType::Bishop | PieceType::Rook | PieceType::Pawn
    ))
}

fn mover(side: &str, ramu: &str) -> Mover {
    if side == ramu {
        Mover::Ramu
    } else {
        Mover::Opponent
    }
}

#[derive(Serialize, Deserialize)]
struct Candidate {
    key: String,
    ply: Option<usize>,
    side: String,
    ramu: String,
    weight: Option<ReachWeight>,
    moves: String,
    main: EvaluatedMove,
    alternatives: Vec<(EvaluatedMove, i64)>,
}

impl Candidate {
    fn from_rows(main: &Row, rows: &[Row], gap: u32) -> Result<Option<Self>> {
        let key = main.get("key");
        let black = walk::black_to_move(key);
        let (side, sign) = if black { ("b", 1) } else { ("w", -1) };
        let main_value =
            i64::from(mean_eval(main.get("evals"))?.context("main の評価値がありません")?);
        let mut alternatives = Vec::new();
        let mut mains = 0;
        for row in rows {
            let role = row.get("role");
            mains += usize::from(role == "main");
            if !matches!(role, "alt" | "bench")
                || !matches!(read_value_kind(row), "single" | "unknown")
                || redundant_unpromotion(key, main.get("move"), row.get("move"))?
            {
                continue;
            }
            if let Some(value) = mean_eval(row.get("evals"))?.map(i64::from) {
                let diff = main_value - value;
                if diff <= i64::from(gap) {
                    alternatives.push((EvaluatedMove::new(row, value, sign), diff));
                }
            }
        }
        ensure!(mains == 1, "main が重複しています: {key}");
        if alternatives.is_empty() {
            return Ok(None);
        }
        alternatives.sort_by(|a, b| a.0.usi.cmp(&b.0.usi));
        Ok(Some(Self {
            key: key.to_owned(),
            ply: main_ply(main)?,
            side: side.to_owned(),
            ramu: String::new(),
            weight: None,
            moves: String::new(),
            main: EvaluatedMove::new(main, main_value, sign),
            alternatives,
        }))
    }

    fn mover(&self) -> Mover {
        mover(&self.side, &self.ramu)
    }

    fn write_table(&self, out: &mut impl Write) -> Result<()> {
        let ply = self.ply.map_or_else(String::new, |ply| ply.to_string());
        let (weight, source, anchor_ply) = self.weight.map_or_else(
            || (String::new(), "", String::new()),
            |w| (w.value.to_string(), w.source.as_str(), w.anchor_ply.to_string()),
        );
        for (alt, gap) in &self.alternatives {
            writeln!(
                out,
                "{}\t{ply}\t{}\t{weight}\t{source}\t{anchor_ply}\t{}\t{}\t{}\t{}\t{}\t{}\t{gap}\t{}\t{}\t{}",
                self.key,
                self.side,
                self.main.usi,
                self.main.value_black,
                self.main.kind,
                alt.usi,
                alt.value_black,
                alt.kind,
                self.moves,
                self.ramu,
                self.mover().as_str(),
            )?;
        }
        Ok(())
    }

    fn queue_line(&self, args: &CloseAlternativesArgs, opts: &Opts) -> Result<Line> {
        let ply = self
            .ply
            .filter(|&ply| ply > 0)
            .with_context(|| format!("キューの根に使う ply がありません: {}", self.key))?;
        let mover = self.mover();
        let mut opts = opts.clone();
        let mut ranked: Vec<_> = self.alternatives.iter().collect();
        ranked.sort_unstable_by_key(|(alt, gap)| (*gap, alt.usi.as_str()));
        let mut extra = Vec::new();
        for (alt, _) in ranked {
            if !extra.contains(&alt.usi) && child(&self.key, &alt.usi).is_ok() {
                extra.push(alt.usi.clone());
                if extra.len() == MAX_EXTRA {
                    break;
                }
            }
        }
        if !extra.is_empty() {
            opts.extra = Some(extra);
        }
        let alternatives = self
            .alternatives
            .iter()
            .map(|(alt, gap)| format!("{} {:+} (差 {gap:+} cp)", alt.usi, alt.value_black))
            .collect::<Vec<_>>()
            .join("、");
        let weight = self.weight.map_or_else(
            || "未集計".to_owned(),
            |w| {
                format!(
                    "{} (weight_source={}, anchor_ply={})",
                    w.value,
                    w.source.as_str(),
                    w.anchor_ply
                )
            },
        );
        let line = Line {
            id: walk::queue_id(&args.id_prefix, ply, &self.key, &self.ramu),
            root: format!("sfen {} {ply}", self.key),
            own: self.ramu.clone(),
            depth: args.depth,
            priority: args.priority,
            opts,
            memo: Some(format!(
                "先手視点の値 main {} {:+}、候補 {alternatives}、到達重み {weight}、ramu={}、mover={}",
                self.main.usi,
                self.main.value_black,
                self.ramu,
                mover.as_str(),
            )),
            roots: Vec::new(),
            game: Vec::new(),
            hold: false,
            group: None,
        };
        line.check()?;
        Ok(line)
    }
}

pub(super) fn run(args: CloseAlternativesArgs) -> Result<()> {
    ensure!(
        args.weight_floor.is_finite() && args.weight_floor >= 0.0,
        "--weight-floor は有限の 0 以上にしてください"
    );
    let opts = Opts {
        opp_n: Some(args.opp_n),
        ..Opts::default()
    };
    if args.enqueue_out.is_some() {
        walk::check_tag(&args.id_prefix).context("--id-prefix が不正です")?;
        ensure!(args.depth <= MAX_DEPTH, "--depth は {MAX_DEPTH} 以下にしてください");
        ensure!(args.priority <= MAX_PRIORITY, "--priority は {MAX_PRIORITY} 以下にしてください");
        opts.check()?;
    }

    let schema_paths = args.schema.as_deref().map(schema::paths);
    let mut inputs = vec![("--master", args.master.as_path())];
    if let Some(paths) = &schema_paths {
        inputs.extend(paths.iter().map(|p| ("--schema", p.as_path())));
    }
    if let Some(freq) = &args.opp_freq {
        inputs.push(("--opp-freq", freq.as_path()));
    }
    reject_same_file(&args.table, &inputs)?;
    if let Some(out) = &args.enqueue_out {
        inputs.push(("--table", args.table.as_path()));
        reject_same_file(out, &inputs)?;
    }

    let schema = Schema::load(args.schema.as_deref())?;
    let mut index = MasterIndex::open(&args.master, &schema)?;
    let ramu_sides = args.ramu.sides();
    let mut reach = Vec::with_capacity(ramu_sides.len());
    let mut budget = VisitBudget {
        remaining: args.max_visits,
        truncated: false,
    };
    if let Some(freq) = &args.opp_freq {
        let freq = walk::open_freq(freq)?;
        let mut sources = walk::Sources {
            freq: Some(walk::book_probe(&freq)),
            book: None,
        };
        for &side in ramu_sides {
            reach.push((
                side,
                ReachIndex::build(&mut index, &args, &mut sources, side, &mut budget)?,
            ));
        }
    }
    budget.report(std::io::stderr().lock())?;
    let mut sorted = Sorter::new();
    for row in read_rows(BufReader::new(File::open(&args.master)?))? {
        let (_, main) = row?;
        let key = main.get("key");
        let side = if walk::black_to_move(key) { "b" } else { "w" };
        if main.get("role") != "main"
            || !read_value_kind(&main).starts_with("tree:")
            || !args.side.sides().contains(&side)
        {
            continue;
        }
        let Some(mut row) = Candidate::from_rows(&main, &index.rows(key)?, args.gap)? else {
            continue;
        };
        if row.ply.is_some_and(|ply| ply < args.min_ply) {
            continue;
        }
        let matches_mover = |ramu| args.mover == Mover::Both || args.mover == mover(side, ramu);
        if args.opp_freq.is_some() {
            let mut best: Option<(&str, &mut ReachIndex, usize, ReachWeight)> = None;
            for (ramu, index) in &mut reach {
                if matches_mover(ramu)
                    && let Some((ply, weight)) = index.get(key, row.ply)?
                    && weight.value >= args.weight_floor
                    && best.as_ref().is_none_or(|(_, _, _, prev)| weight.value > prev.value)
                {
                    best = Some((*ramu, index, ply, weight));
                }
            }
            let Some((ramu, index, ply, weight)) = best else {
                continue;
            };
            if *row.ply.get_or_insert(ply) < args.min_ply {
                continue;
            }
            row.ramu = ramu.to_owned();
            row.weight = Some(weight);
            row.moves = index.path(key, ply, weight)?;
        } else {
            let Some(&ramu) = ramu_sides.iter().find(|&&ramu| matches_mover(ramu)) else {
                continue;
            };
            if row.ply.unwrap_or_default() < args.min_ply {
                continue;
            }
            row.ramu = ramu.to_owned();
        }
        let sort_key = vec![
            descending_weight_key(row.weight.map_or(0.0, |w| w.value)),
            format!("{:020}", row.ply.unwrap_or_default()),
            key.to_owned(),
        ];
        sorted.push(sort_key, serde_json::to_string(&row)?)?;
    }

    let mut sorted = sorted.finish()?;
    let mut table = output_temp(&args.table)?;
    let mut enqueue = args.enqueue_out.as_deref().map(output_temp).transpose()?;
    {
        let mut table = BufWriter::new(table.as_file_mut());
        let mut queue = enqueue.as_mut().map(|out| BufWriter::new(out.as_file_mut()));
        writeln!(table, "{HEADER}")?;
        let mut queued = 0;
        while let Some(record) = read_record(&mut sorted)? {
            let row: Candidate = serde_json::from_str(&record.value)?;
            row.write_table(&mut table)?;
            if let Some(queue) = queue.as_mut().filter(|_| queued < args.max_rows) {
                serde_json::to_writer(&mut *queue, &row.queue_line(&args, &opts)?)?;
                writeln!(queue)?;
                queued += 1;
            }
        }
        table.flush()?;
        if let Some(mut queue) = queue {
            queue.flush()?;
        }
    }
    table.persist(&args.table)?;
    if let Some((file, path)) = enqueue.zip(args.enqueue_out) {
        file.persist(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
