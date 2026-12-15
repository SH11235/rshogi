//! 対局で定跡を出たときの定跡の値と、その後の評価値・勝敗を局ごとに並べる。

use super::super::master_table::{Row, mean_eval};
use super::*;

#[derive(Args, Debug)]
pub(in crate::book_tree) struct ExitDriftArgs {
    /// 対局で使った版の元データ (13 列の moves.tsv)
    #[arg(long)]
    master: PathBuf,
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 表と要約の先頭の列に入れる版の名前
    #[arg(long)]
    edition: String,
    #[arg(long, required = true)]
    games: Vec<PathBuf>,
    /// 対象の対局者名の部分文字列。片側だけへの一致が必要
    #[arg(long)]
    player: String,
    #[arg(long, default_value_t = 2)]
    exit_secs: u32,
    /// 出口から何手後の評価値を並べるか (カンマ区切り)
    #[arg(long, value_delimiter = ',', default_values_t = [10, 20, 40])]
    after: Vec<u32>,
    /// 食い違いの判定に使う定跡の値の下限 (対象の側から見た値)
    #[arg(long, default_value_t = 100, allow_hyphen_values = true)]
    drift_book: i64,
    /// 食い違いの判定に使う評価値の上限 (対象の側から見た値)
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    drift_eval: i64,
    /// 食い違いの判定に使う評価値の手数。`--after` に含める
    #[arg(long, default_value_t = 20)]
    drift_after: u32,
    #[arg(long)]
    table: PathBuf,
    #[arg(long)]
    summary: PathBuf,
}

/// `--after` の上限。
const MAX_AFTER: u32 = 1000;

/// 要約の平均で詰みの値や大差を丸める幅。
const MEAN_CLAMP: i64 = 3000;

const BANDS: [(&str, i64, i64); 5] = [
    ("<=-150", i64::MIN, -150),
    ("-149..-50", -149, -50),
    ("-49..+49", -49, 49),
    ("+50..+149", 50, 149),
    (">=+150", 150, i64::MAX),
];

fn band(value: Option<i64>) -> &'static str {
    value.map_or("none", |v| {
        BANDS
            .iter()
            .find(|(_, lo, hi)| (*lo..=*hi).contains(&v))
            .map_or("none", |b| b.0)
    })
}

fn kind_class(kind: &str) -> &str {
    match kind {
        k if k.starts_with("tree:") => "tree",
        k if k.starts_with("mean:") => "mean",
        k => k,
    }
}

fn format_score(value: Option<i64>) -> String {
    match value {
        None => String::new(),
        Some(i64::MAX) => "+mate".into(),
        Some(v) if v == -i64::MAX => "-mate".into(),
        Some(v) => v.to_string(),
    }
}

/// 先手から見た値を、`own` の側から見た値にする。
fn side_view(own: &str, value: i64) -> i64 {
    if own == "b" { value } else { -value }
}

#[derive(Default)]
struct EvalStat {
    n: u64,
    sum: i64,
    ended: u64,
}

#[derive(Default)]
struct Stat {
    games: u64,
    drift_base: u64,
    drift_judged: u64,
    drift: u64,
    book_n: u64,
    book_sum: i64,
    evals: Vec<EvalStat>,
    black_win: u64,
    white_win: u64,
    other: u64,
}

enum At {
    Value(Option<i64>),
    Ended,
}

/// 1 局の要約への寄与。
struct Entry {
    class: String,
    book_value: Option<i64>,
    evals: Vec<At>,
    base: bool,
    judged: Option<bool>,
}

struct Drift<'a> {
    args: &'a ExitDriftArgs,
    offsets: Vec<u32>,
    master: MasterIndex,
    table: File,
    stats: BTreeMap<(String, String, String), Stat>,
    games: u64,
    no_exit: u64,
    no_row: u64,
}

impl Drift<'_> {
    fn row(&mut self, key: &str, mv: &str) -> Result<Option<Row>> {
        Ok(self.master.rows(key)?.into_iter().find(|r| r.get("move") == mv))
    }

    fn game(&mut self, mut game: Game) -> Result<()> {
        validate_game(&mut game)?;
        // csa_client の outcome は検査されない文字列なので、表の区切りを壊さないようにそろえる。
        game.outcome = game.outcome.replace(['\t', '\r', '\n'], "_");
        self.games += 1;
        let own = game.own.as_str();
        let args = self.args;
        let edition = &args.edition;
        let Some(exit) = game.moves.iter().position(|m| m.side_to_move == own && m.searched) else {
            self.no_exit += 1;
            let mut fields = vec![
                edition.clone(),
                game.name.clone(),
                own.into(),
                game.outcome.clone(),
                game.moves.len().to_string(),
                String::new(),
                String::new(),
                "no-exit".into(),
            ];
            fields.resize(fields.len() + 4 + self.offsets.len() + 1, String::new());
            writeln!(self.table, "{}", fields.join("\t"))?;
            let entry = Entry {
                class: "no-exit".into(),
                book_value: None,
                evals: vec![],
                base: false,
                judged: None,
            };
            self.add(own, &game.outcome, &entry);
            return Ok(());
        };
        let m = &game.moves[exit];
        if m.ply <= 4 {
            eprintln!("注意: {}: 定跡の出口が 4 手目以内です ({} 手目)", game.name, m.ply);
        }
        let exit_key = parse_root(&format!("sfen {}", m.sfen_before))?.key;
        let exit_kind = match exit.checked_sub(1).map(|i| &game.moves[i]) {
            Some(opp) if opp.side_to_move != own => {
                let key = parse_root(&format!("sfen {}", opp.sfen_before))?.key;
                if self.row(&key, &opp.move_usi)?.is_none() {
                    "opp-off"
                } else if self.master.rows(&exit_key)?.is_empty() {
                    "end"
                } else {
                    "in-book"
                }
            }
            _ => "start",
        };
        let book = game.moves[..exit].iter().rev().find(|b| b.side_to_move == own);
        let (book_ply, book_move, book_value, book_kind) = match book {
            None => (String::new(), String::new(), None, "no-book-move".to_owned()),
            Some(b) => {
                let key = parse_root(&format!("sfen {}", b.sfen_before))?.key;
                let (value, kind) = match self.row(&key, &b.move_usi)? {
                    None => {
                        self.no_row += 1;
                        (None, "no-row".to_owned())
                    }
                    Some(row) => match mean_eval(row.get("evals"))? {
                        // evals は局面の手番側から見た値。
                        Some(v) => (
                            Some(side_view(&b.side_to_move, i64::from(v))),
                            row.get("value_kind").to_owned(),
                        ),
                        None => (None, "none".to_owned()),
                    },
                };
                (b.ply.to_string(), b.move_usi.clone(), value, kind)
            }
        };
        let at = |offset: u32| {
            let target = m.ply.saturating_add(offset);
            match game.moves[exit..].iter().find(|x| x.side_to_move == own && x.ply >= target) {
                Some(x) => At::Value(x.score_black),
                None => At::Ended,
            }
        };
        let evals: Vec<At> = self.offsets.iter().map(|&o| at(o)).collect();
        let base = book_value.is_some_and(|v| side_view(own, v) >= self.args.drift_book);
        let judged = match at(self.args.drift_after) {
            At::Value(Some(v)) if base => Some(side_view(own, v) <= self.args.drift_eval),
            _ => None,
        };
        let drift = judged.map_or("", |d| if d { "yes" } else { "no" });
        write!(
            self.table,
            "{edition}\t{}\t{own}\t{}\t{}\t{}\t{}\t{exit_kind}\t{book_ply}\t{book_move}\t{}\t{book_kind}",
            game.name,
            game.outcome,
            game.moves.len(),
            m.ply,
            m.move_usi,
            format_score(book_value),
        )?;
        for e in &evals {
            match e {
                At::Value(v) => write!(self.table, "\t{}", format_score(*v))?,
                At::Ended => write!(self.table, "\t")?,
            }
        }
        writeln!(self.table, "\t{drift}")?;

        let entry = Entry {
            class: kind_class(&book_kind).to_owned(),
            book_value,
            evals,
            base,
            judged,
        };
        self.add(own, &game.outcome, &entry);
        Ok(())
    }

    fn add(&mut self, own: &str, outcome: &str, e: &Entry) {
        let Entry {
            class,
            book_value,
            evals,
            base,
            judged,
        } = e;
        let (book_value, base, judged) = (*book_value, *base, *judged);
        let book_band = band(book_value);
        for own_key in [own, "all"] {
            for class_key in [class.as_str(), "all"] {
                for band_key in [book_band, "all"] {
                    let stat = self
                        .stats
                        .entry((own_key.into(), class_key.into(), band_key.into()))
                        .or_default();
                    stat.evals.resize_with(self.offsets.len(), EvalStat::default);
                    stat.games += 1;
                    stat.drift_base += u64::from(base);
                    stat.drift_judged += u64::from(judged.is_some());
                    stat.drift += u64::from(judged == Some(true));
                    if let Some(v) = book_value {
                        stat.book_n += 1;
                        stat.book_sum += v;
                    }
                    for (s, e) in stat.evals.iter_mut().zip(evals) {
                        match e {
                            At::Value(Some(v)) => {
                                s.n += 1;
                                s.sum += (*v).clamp(-MEAN_CLAMP, MEAN_CLAMP);
                            }
                            At::Value(None) => {}
                            At::Ended => s.ended += 1,
                        }
                    }
                    match outcome {
                        "black_win" => stat.black_win += 1,
                        "white_win" => stat.white_win += 1,
                        _ => stat.other += 1,
                    }
                }
            }
        }
    }

    fn write_summary(&self, out: &mut File) -> Result<()> {
        write!(
            out,
            "edition\town\tvalue_kind\tbook_band\tgames\tbook_n\tbook_mean\tdrift_base\tdrift_judged\tdrift"
        )?;
        for o in &self.offsets {
            write!(out, "\teval_{o}_n\teval_{o}_mean\teval_{o}_ended")?;
        }
        writeln!(out, "\tblack_win\twhite_win\tother")?;
        let mean = |sum: i64, n: u64| {
            if n == 0 {
                String::new()
            } else {
                format!("{:.1}", sum as f64 / n as f64)
            }
        };
        for ((own, class, band), s) in &self.stats {
            write!(
                out,
                "{}\t{own}\t{class}\t{band}\t{}\t{}\t{}\t{}\t{}\t{}",
                self.args.edition,
                s.games,
                s.book_n,
                mean(s.book_sum, s.book_n),
                s.drift_base,
                s.drift_judged,
                s.drift
            )?;
            for e in &s.evals {
                write!(out, "\t{}\t{}\t{}", e.n, mean(e.sum, e.n), e.ended)?;
            }
            writeln!(out, "\t{}\t{}\t{}", s.black_win, s.white_win, s.other)?;
        }
        Ok(())
    }
}

pub(in crate::book_tree) fn run(mut args: ExitDriftArgs) -> Result<()> {
    ensure!(!args.player.is_empty(), "--player は空にできません");
    ensure!(
        !args.edition.is_empty() && !args.edition.contains(['\t', '\r', '\n']),
        "--edition は空にできず、タブ・改行を含められません"
    );
    let mut offsets = vec![0];
    offsets.extend(args.after.iter().copied());
    ensure!(
        offsets.windows(2).all(|w| w[0] < w[1]),
        "--after は 1 以上の手数を小さい順に重ねずに指定してください"
    );
    ensure!(
        args.after.contains(&args.drift_after),
        "--drift-after は --after に含めてください"
    );
    ensure!(
        args.after.iter().all(|&n| n <= MAX_AFTER),
        "--after は {MAX_AFTER} 手以内で指定してください"
    );
    args.games = args.games.iter().map(|p| p.canonicalize()).collect::<std::io::Result<_>>()?;
    args.games.sort();
    args.games.dedup();
    let schema_paths = args.schema.as_deref().map(schema::paths).unwrap_or_default();
    let mut inputs = vec![("--master", args.master.as_path())];
    inputs.extend(args.games.iter().map(|p| ("--games", p.as_path())));
    if args.schema.is_some() {
        inputs.extend(schema_paths.iter().map(|p| ("--schema", p.as_path())));
    }
    reject_same_file(&args.table, &inputs)?;
    inputs.push(("--table", &args.table));
    reject_same_file(&args.summary, &inputs)?;
    let mut drift = Drift {
        args: &args,
        offsets,
        master: MasterIndex::open(&args.master, &Schema::load(args.schema.as_deref())?)?,
        table: tempfile::tempfile()?,
        stats: BTreeMap::new(),
        games: 0,
        no_exit: 0,
        no_row: 0,
    };
    write!(
        drift.table,
        "edition\tgame\town\toutcome\tplies\texit_ply\texit_move\texit_kind\tbook_ply\tbook_move\tbook_value\tbook_kind"
    )?;
    for o in drift.offsets.clone() {
        write!(drift.table, "\teval_{o}")?;
    }
    writeln!(drift.table, "\tdrift")?;
    let read = ReadOpts {
        line: false,
        player: Some(&args.player),
        exit_secs: args.exit_secs,
        json_scores: true,
        pair_disk: true,
    };
    for path in &args.games {
        visit_input(path, read, |game| drift.game(game))
            .with_context(|| format!("棋譜: {}", path.display()))?;
    }
    let mut summary = tempfile::tempfile()?;
    drift.write_summary(&mut summary)?;
    copy_output(&mut drift.table, &args.table)?;
    copy_output(&mut summary, &args.summary)?;
    eprintln!(
        "{}: {} 局 (出口なし {} 局、出口の前の定跡の手が元データに無い {} 局)",
        args.edition, drift.games, drift.no_exit, drift.no_row
    );
    if drift.no_row > 0 {
        eprintln!(
            "注意: 定跡の手が --master に無い局があります。--master が対局で使った版と違う可能性があります"
        );
    }
    for own in ["b", "w"] {
        if let Some(s) = drift.stats.get(&(own.into(), "all".into(), "all".into())) {
            eprintln!(
                "{}: {} 局、食い違い {} / 判定できた {} (定跡の値が下限以上 {})",
                if own == "b" { "先手" } else { "後手" },
                s.games,
                s.drift,
                s.drift_judged,
                s.drift_base
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
