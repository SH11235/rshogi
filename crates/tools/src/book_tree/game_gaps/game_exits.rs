//! 他者の対局を、自分の側だけ main を指し続けた線として元データに当て、自分の手番で main の無い局面 (出口) ごとに
//! 着いた局数・勝敗・定跡の値と対局者の評価値を並べる。

use super::super::master_table::{Row, mean_eval};
use super::super::model::{child, side};
use super::super::reply_graph::HIRATE_KEY;
use super::*;
use rshogi_core::{
    position::Position,
    types::{Color, Move},
};
use std::collections::{HashMap, HashSet};

#[derive(Args, Debug)]
pub(in crate::book_tree) struct GameExitsArgs {
    /// 定跡の元データ (13 列の moves.tsv)
    #[arg(long)]
    master: PathBuf,
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 棋譜の置き場 `<名前>=<dir>`。dir の下の `*.csa` を再帰的に読む (繰り返し可)
    #[arg(long = "csa-dir", required = true, value_parser = parse_labeled_path)]
    csa_dirs: Vec<(String, PathBuf)>,
    /// 対局の開始日の下限 `YYYYMMDD` (その日を含む)
    #[arg(long)]
    from: Option<String>,
    /// 対局の開始日の上限 `YYYYMMDD` (その日を含む)
    #[arg(long)]
    to: Option<String>,
    /// 置き場ごとのレートの下限 `<名前>=<レート>`。両者のレートが下限以上の局だけを使う (繰り返し可)
    #[arg(long = "min-rate", value_parser = parse_labeled_rate)]
    min_rates: Vec<(String, f64)>,
    /// 置き場ごとのレートの表 `<名前>=<TSV>`。CSA にレートが無い局で、`'rating:` 行の対局者 ID か対局者名から引く (繰り返し可)
    #[arg(long = "rates", value_parser = parse_labeled_path)]
    rates: Vec<(String, PathBuf)>,
    /// レートによらず使う対局者名の部分文字列 (自分の対局。繰り返し可)
    #[arg(long = "own-player")]
    own_players: Vec<String>,
    /// 先手の出口の目標。定跡の値がこれ未満なら目標割れ
    #[arg(long, default_value_t = 50, allow_hyphen_values = true)]
    target_black: i64,
    /// 後手の出口の目標。定跡の値がこれ以上なら目標割れ
    #[arg(long, default_value_t = 80, allow_hyphen_values = true)]
    target_white: i64,
    /// 先手の千日手の値 (先手から見た値)。引き分けた局は、定跡の値がこれより先手に良ければ誤りに数える
    #[arg(long, default_value_t = -70, allow_hyphen_values = true)]
    draw_value_black: i64,
    /// 後手の千日手の値 (後手から見た値)。引き分けた局は、定跡の値 (後手から見た値) がこれより良ければ誤りに数える
    #[arg(long, default_value_t = 70, allow_hyphen_values = true)]
    draw_value_white: i64,
    /// 即指しとみなす消費時間の上限 (秒)
    #[arg(long, default_value_t = 1)]
    instant_secs: u32,
    /// 出口の後に相手が即指しを続けた手数がこれ以上の局を数える
    #[arg(long, default_value_t = 6)]
    prep_run: usize,
    /// 相手の即指しの続きの間に、即指しでない手がこの手数以内なら、同じ定跡の続きとしてつなぐ
    #[arg(long, default_value_t = 10)]
    prep_gap: usize,
    /// 出口から何手後の評価値を平均するか (カンマ区切り)
    #[arg(long, value_delimiter = ',', default_values_t = [10, 20])]
    after: Vec<u32>,
    /// 出口ごとの表 (TSV)
    #[arg(long)]
    table: PathBuf,
    /// 側ごとの辿りの内訳 (TSV)
    #[arg(long)]
    summary: PathBuf,
}

/// 評価値の平均で詰みの値や大差を丸める幅。
const MEAN_CLAMP: i64 = 3000;
const MAX_AFTER: u32 = 1000;

impl GameExitsArgs {
    /// `own` の側の千日手の値 (その側から見た値)。
    fn draw_value(&self, own: &str) -> i64 {
        if own == "b" {
            self.draw_value_black
        } else {
            self.draw_value_white
        }
    }
}

fn parse_labeled_path(s: &str) -> std::result::Result<(String, PathBuf), String> {
    let (label, path) = s.split_once('=').ok_or("<名前>=<パス> で指定してください")?;
    check_label(label)?;
    Ok((label.to_owned(), PathBuf::from(path)))
}

fn parse_labeled_rate(s: &str) -> std::result::Result<(String, f64), String> {
    let (label, rate) = s.split_once('=').ok_or("<名前>=<レート> で指定してください")?;
    check_label(label)?;
    let rate: f64 = rate.parse().map_err(|_| format!("レートが数ではありません: {rate}"))?;
    if !rate.is_finite() {
        return Err(format!("レートが数ではありません: {rate}"));
    }
    Ok((label.to_owned(), rate))
}

fn check_label(label: &str) -> std::result::Result<(), String> {
    if label.is_empty()
        || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("名前は英数字・-・_ で書いてください: {label:?}"));
    }
    Ok(())
}

fn check_date(flag: &str, date: Option<&str>) -> Result<()> {
    if let Some(d) = date {
        ensure!(
            d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()),
            "{flag} は YYYYMMDD で指定してください: {d}"
        );
    }
    Ok(())
}

/// 対局の開始日 (YYYYMMDD)。ファイル名の末尾の `+YYYYMMDDhhmmss.csa` を優先し、無ければ `$START_TIME:` 行から取る。
fn game_date(path: &Path, text: Option<&str>) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    if let Some((_, ts)) = stem.rsplit_once('+')
        && ts.len() == 14
        && ts.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(ts[..8].to_owned());
    }
    let line = text?.lines().find_map(|l| l.trim().strip_prefix("$START_TIME:"))?;
    let digits: String = line.chars().filter(char::is_ascii_digit).take(8).collect();
    (digits.len() == 8).then_some(digits)
}

/// dir の下の `*.csa` を名前の順に渡す。名前の順にするため一覧はディレクトリ 1 つ分ずつ持つ (floodgate などの
/// アーカイブは日ごとのディレクトリに分かれている)。シンボリックリンクは辿らない。
fn visit_csa_files(dir: &Path, visit: &mut impl FnMut(&Path) -> Result<()>) -> Result<()> {
    let mut entries = std::fs::read_dir(dir)
        .with_context(|| format!("開けません: {}", dir.display()))?
        .map(|e| {
            let e = e?;
            Ok((e.file_type()?, e.path()))
        })
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|a, b| a.1.cmp(&b.1));
    for (kind, path) in entries {
        if kind.is_dir() {
            visit_csa_files(&path, visit)?;
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "csa") {
            visit(&path)?;
        }
    }
    Ok(())
}

fn read_rates(path: &Path) -> Result<HashMap<String, f64>> {
    let mut rates = HashMap::new();
    for (n, line) in
        BufReader::new(File::open(path).with_context(|| format!("開けません: {}", path.display()))?)
            .lines()
            .enumerate()
    {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let (id, rate) = line.split_once('\t').with_context(|| {
            format!("{}:{}: <ID>\\t<レート> の行ではありません", path.display(), n + 1)
        })?;
        let rate: f64 = rate
            .trim()
            .parse()
            .with_context(|| format!("{}:{}: レートが数ではありません", path.display(), n + 1))?;
        rates.insert(id.to_owned(), rate);
    }
    Ok(rates)
}

/// 1 局の手と評価値・消費時間。
struct GameRecord {
    source: String,
    name: String,
    /// 先手から見た得点 (勝ち 1・引き分け 0.5)。
    black_score: f64,
    own: bool,
    moves: Vec<String>,
    /// 平手と各手の後の局面のキー (手数を除いた SFEN)。`moves` より 1 つ多い。
    keys: Vec<String>,
    /// 先手から見た評価値 (CSA の `'**`)。
    evals: Vec<Option<i64>>,
    times: Vec<Option<u32>>,
}

enum Skip {
    Date,
    Unreadable,
    NotHirate,
    NoResult,
    Rate,
}

/// 消費時間の `T<秒>` (独立した行か、指し手の後の `,T<秒>`) の秒未満を切り捨てる。
fn whole_seconds(line: &str) -> String {
    let cut = |t: &str| -> String {
        match t.strip_prefix('T').and_then(|v| v.split_once('.')) {
            Some((int, frac))
                if !int.is_empty()
                    && !frac.is_empty()
                    && int.bytes().all(|b| b.is_ascii_digit())
                    && frac.bytes().all(|b| b.is_ascii_digit()) =>
            {
                format!("T{int}")
            }
            _ => t.to_owned(),
        }
    };
    let trimmed = line.trim();
    if trimmed.starts_with('T') {
        return cut(trimmed);
    }
    // 指し手のすぐ後の欄だけを見る (その後のコメントは変えない)。
    if trimmed.starts_with(['+', '-'])
        && let Some((mv, rest)) = trimmed.split_once(',')
    {
        let (time, tail) = rest.split_once(',').map_or((rest, None), |(t, r)| (t, Some(r)));
        return match tail {
            Some(tail) => format!("{mv},{},{tail}", cut(time)),
            None => format!("{mv},{}", cut(time)),
        };
    }
    line.to_owned()
}

fn read_game(
    path: &Path,
    source: &str,
    args: &GameExitsArgs,
    min_rate: Option<f64>,
    rates: Option<&HashMap<String, f64>>,
) -> Result<std::result::Result<GameRecord, Skip>> {
    if let Some(date) = game_date(path, None)
        && !in_range(&date, args)
    {
        return Ok(Err(Skip::Date));
    }
    let Ok(text) = crate::kifu_publish::read_csa_text(path) else {
        return Ok(Err(Skip::Unreadable));
    };
    match game_date(path, Some(&text)) {
        Some(date) if in_range(&date, args) => {}
        Some(_) => return Ok(Err(Skip::Date)),
        None if args.from.is_some() || args.to.is_some() => return Ok(Err(Skip::Date)),
        None => {}
    }
    // 終局の行に付いた消費時間 (`%TORYO,T0`) は共通パーサーが読めないので落とす。
    // 小数の消費時間 (shogizone の `T0.058`) も共通パーサーは整数しか読めないので、秒未満を切り捨てる。
    let normalized: String = text
        .lines()
        .map(|l| {
            if l.trim_start().starts_with('%') {
                l.split(',').next().unwrap_or(l).to_owned()
            } else {
                whole_seconds(l)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let Ok((mut pos, parsed, info, evals)) = rshogi_csa::parse_csa_full_with_evals(&normalized)
    else {
        return Ok(Err(Skip::Unreadable));
    };
    // 共通パーサーは指し手と同じ行の `'**` を読まないので、game-gaps の読み方で補う。
    let Ok(comments) = csa_comments(&normalized) else {
        return Ok(Err(Skip::Unreadable));
    };
    if crate::book_db::strip_ply(&pos.to_sfen()) != HIRATE_KEY {
        return Ok(Err(Skip::NotHirate));
    }
    let black = info.black_name.clone().unwrap_or_default();
    let white = info.white_name.clone().unwrap_or_default();
    let own = args
        .own_players
        .iter()
        .any(|p| black.contains(p.as_str()) || white.contains(p.as_str()));
    if let Some(min) = min_rate
        && !own
    {
        let (mut br, mut wr) = (info.black_rating, info.white_rating);
        if let Some(rates) = rates {
            // `'rating:<先手の ID>:<後手の ID>` の ID (名前+hash) か、対局者名で引く。
            let ids = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("'rating:"))
                .and_then(|r| r.split_once(':'));
            let lookup = |id: Option<&str>, name: &str| {
                id.and_then(|id| rates.get(id)).or_else(|| rates.get(name)).copied()
            };
            br = br.or_else(|| lookup(ids.map(|i| i.0), &black));
            wr = wr.or_else(|| lookup(ids.map(|i| i.1), &white));
        }
        if !matches!((br, wr), (Some(b), Some(w)) if b.is_finite() && w.is_finite() && b >= min && w >= min)
        {
            return Ok(Err(Skip::Rate));
        }
    }
    use rshogi_csa::{Color, ParsedMove, SpecialMove};
    let mut moves = Vec::new();
    let mut keys = vec![HIRATE_KEY.to_owned()];
    let mut times = Vec::new();
    let mut black_score = None;
    for m in parsed {
        match m {
            ParsedMove::Normal(cm) => {
                // 指せない手を含む局は、その局だけを読めない局として除く。
                let next = rshogi_csa::csa_move_to_usi(&cm.mv, &pos).ok().and_then(|usi| {
                    // USI に直すと駒種が落ちるので、CSA に戻して記録の駒種と照合する。
                    (rshogi_csa::usi_move_to_csa(&usi, &pos).ok()? == cm.mv).then_some(())?;
                    let key = child(keys.last()?, &usi).ok()?;
                    pos.apply_csa_move(&cm.mv).ok()?;
                    Some((usi, key))
                });
                let Some((usi, key)) = next else {
                    return Ok(Err(Skip::Unreadable));
                };
                moves.push(usi);
                keys.push(key);
                times.push(cm.time_sec);
            }
            ParsedMove::Special(special) => {
                let black_to_move = pos.side_to_move == Color::Black;
                black_score = match special {
                    SpecialMove::Resign | SpecialMove::TimeUp | SpecialMove::IllegalMove => {
                        Some(if black_to_move { 0.0 } else { 1.0 })
                    }
                    SpecialMove::Win => Some(if black_to_move { 1.0 } else { 0.0 }),
                    SpecialMove::Sennichite
                    | SpecialMove::Jishogi
                    | SpecialMove::MaxMoves
                    | SpecialMove::Draw => Some(0.5),
                    SpecialMove::Interrupt => None,
                };
                break;
            }
        }
    }
    for line in text.lines() {
        match line.trim().split(',').next() {
            Some("%+ILLEGAL_ACTION") => black_score = Some(0.0),
            Some("%-ILLEGAL_ACTION") => black_score = Some(1.0),
            _ => {}
        }
    }
    if let Some(summary) = info.summary {
        black_score = (summary.special_move() != Some(SpecialMove::Interrupt)).then_some(
            match summary.result {
                rshogi_csa::SummaryResult::BlackWin => 1.0,
                rshogi_csa::SummaryResult::WhiteWin => 0.0,
                rshogi_csa::SummaryResult::Draw => 0.5,
            },
        );
    }
    let Some(black_score) = black_score else {
        return Ok(Err(Skip::NoResult));
    };
    let evals = (0..moves.len())
        .map(|i| {
            evals
                .get(i)
                .copied()
                .flatten()
                .map(i64::from)
                .or_else(|| comments.get(i).and_then(|c| c.score))
        })
        .collect();
    Ok(Ok(GameRecord {
        source: source.to_owned(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        black_score,
        own,
        moves,
        keys,
        evals,
        times,
    }))
}

fn in_range(date: &str, args: &GameExitsArgs) -> bool {
    args.from.as_deref().is_none_or(|f| date >= f) && args.to.as_deref().is_none_or(|t| date <= t)
}

/// 元データの 1 局面の要約。
#[derive(Clone)]
struct BookPos {
    /// main の手と、その手番側から見た値・value_kind・手数。
    main: Option<(String, Option<i64>, String, Option<usize>)>,
    moves: HashSet<String>,
}

struct Book {
    index: MasterIndex,
    cache: HashMap<String, Option<BookPos>>,
}

impl Book {
    fn get(&mut self, key: &str) -> Result<Option<BookPos>> {
        if let Some(p) = self.cache.get(key) {
            return Ok(p.clone());
        }
        let rows: Vec<Row> = self.index.rows(key)?;
        let pos = if rows.is_empty() {
            None
        } else {
            let mains: Vec<_> = rows.iter().filter(|r| r.get("role") == "main").collect();
            ensure!(mains.len() <= 1, "main が {} 行ある局面です: {key}", mains.len());
            let main = match mains.first() {
                Some(r) => Some((
                    r.get("move").to_owned(),
                    mean_eval(r.get("evals"))?.map(i64::from),
                    r.get("value_kind").to_owned(),
                    // 元データの手数は空のことがある。
                    r.get("ply").parse().ok(),
                )),
                None => None,
            };
            Some(BookPos {
                main,
                moves: rows.iter().map(|r| r.get("move").to_owned()).collect(),
            })
        };
        // 元データに無い局面は覚えない (出口や相手の手の照合で、棋譜の数だけ増えるため)。
        if pos.is_some() {
            self.cache.insert(key.to_owned(), pos.clone());
        }
        Ok(pos)
    }

    /// 自分が main・相手が元データにある手 (役割によらない) を指して着く局面の集合。出口 (自分の手番で元データに
    /// 無いか main の無い局面) も含む。手順前後で合流した局も辿れるように、対局がこの集合の自分の手番の局面に
    /// 入ったら辿り直す。
    fn reach(&mut self, own: &str) -> Result<HashSet<String>> {
        let mut seen = HashSet::new();
        let mut stack = vec![HIRATE_KEY.to_owned()];
        while let Some(key) = stack.pop() {
            if seen.contains(&key) {
                continue;
            }
            let mine = side(&key) == own;
            let pos = self.get(&key)?;
            if mine {
                seen.insert(key.clone());
            }
            let Some(pos) = pos else { continue };
            let moves: Vec<String> = if mine {
                match &pos.main {
                    Some((mv, ..)) => vec![mv.clone()],
                    None => continue,
                }
            } else {
                seen.insert(key.clone());
                pos.moves.iter().cloned().collect()
            };
            for mv in moves {
                let next = child(&key, &mv).with_context(|| format!("元データの手: {key} {mv}"))?;
                if !seen.contains(&next) {
                    stack.push(next);
                }
            }
        }
        Ok(seen)
    }

    /// 到達集合の出口ごとに、元データで出口へ着く手前の自分の main (手数・手・先手から見た値・value_kind)。
    /// main を指さずに出口へ合流した局の判定に使う。手前の局面が複数あれば局面のキーが最小のものにする
    /// (棋譜の順や集合の反復順によらず決まる)。
    fn exit_values(
        &mut self,
        own: &str,
        reach: &HashSet<String>,
    ) -> Result<HashMap<String, BookMain>> {
        let mut best: HashMap<String, (String, BookMain)> = HashMap::new();
        for key in reach.iter().filter(|k| side(k) == own) {
            let Some((mv, value, kind, ply)) = self.get(key)?.and_then(|p| p.main) else {
                continue;
            };
            let reply = child(key, &mv)?;
            let Some(replies) = self.get(&reply)? else {
                continue;
            };
            for opp in &replies.moves {
                let next = child(&reply, opp)?;
                if !reach.contains(&next) || self.get(&next)?.is_some_and(|p| p.main.is_some()) {
                    continue;
                }
                let candidate = (ply, mv.clone(), value.map(|v| side_view(own, v)), kind.clone());
                match best.get(&next) {
                    Some((parent, _)) if parent <= key => {}
                    _ => {
                        best.insert(next, (key.clone(), candidate));
                    }
                }
            }
        }
        Ok(best.into_iter().map(|(k, (_, v))| (k, v)).collect())
    }
}

/// 自分が指した main の手数・手・先手から見た値・value_kind。
type BookMain = (Option<usize>, String, Option<i64>, String);

#[derive(Default)]
struct Mean {
    n: u64,
    sum: i64,
}
impl Mean {
    fn add(&mut self, v: Option<i64>) {
        if let Some(v) = v {
            self.n += 1;
            self.sum += v.clamp(-MEAN_CLAMP, MEAN_CLAMP);
        }
    }
    fn text(&self) -> String {
        if self.n == 0 {
            String::new()
        } else {
            format!("{:+.0}", self.sum as f64 / self.n as f64)
        }
    }
}

/// `prep_games`・`best_games` に挙げる局の上限。盤で確かめるのに使う局なので、いくつかあれば足りる。
const PREP_GAMES_MAX: usize = 20;
/// 考えた手の後に定跡へ合流したとみなす即指しの続きの長さ。1・2 手の即指しは予想手が当たっただけのことが多い。
const REJOIN_RUN: usize = 3;

/// 出口の後の相手の手 (`times[start]`・`times[start + 2]`…) から、相手が定跡で指したと見られる範囲を求める。
/// 出口の直後からの即指しと、間の即指しでない手が `gap` 手以内の `REJOIN_RUN` 手以上の即指しの続きをつなぎ、
/// その最後の手までの相手の手数と、その間の即指しの手数を返す。
/// 出口の後の相手の手のうち即指しでない手が 4 分の 1 に満たない局は、定跡を抜けた後も考えない速指しの
/// エンジンと見て (0, 0) にする (定跡を抜けた側はその後ほとんどの手で考える)。
fn book_chain(times: &[Option<u32>], start: usize, instant: u32, gap: usize) -> (usize, usize) {
    let fast = |k: usize| times.get(start + 2 * k).copied().flatten().is_some_and(|t| t <= instant);
    let total = times.len().saturating_sub(start).div_ceil(2);
    let slow = (0..total).filter(|&k| !fast(k)).count();
    if slow * 4 < total {
        return (0, 0);
    }
    let (mut reach, mut moves) = (0, 0);
    let (mut k, mut since) = (0, 0);
    while start + 2 * k < times.len() {
        if !fast(k) {
            since += 1;
            if since > gap {
                break;
            }
            k += 1;
            continue;
        }
        let mut run = 0;
        while start + 2 * (k + run) < times.len() && fast(k + run) {
            run += 1;
        }
        // 1・2 手の即指しはつながず、間の即指しでない手の数にも入れない。
        if k == 0 || run >= REJOIN_RUN {
            moves += run;
            reach = k + run;
            since = 0;
        }
        k += run;
    }
    (reach, moves)
}

/// `list` を鍵の大きい順に最大 `PREP_GAMES_MAX` 件だけ持つ。同じ鍵なら先に入れた局を前に置く。
fn keep_top<K: Ord + Copy>(list: &mut Vec<(K, String)>, key: K, id: &str) {
    let at = list.partition_point(|(k, _)| *k >= key);
    if at < PREP_GAMES_MAX {
        list.insert(at, (key, id.to_owned()));
        list.truncate(PREP_GAMES_MAX);
    }
}

/// 1 つの出口 (局面と自分の側) の集計。
#[derive(Default)]
struct Exit {
    ply: usize,
    moves: String,
    games: u64,
    own_games: u64,
    sources: BTreeMap<String, u64>,
    score: f64,
    /// 出口の手番の側の勝ち・引き分け・負けの局数。
    wins: u64,
    draws: u64,
    losses: u64,
    /// 出口の手前で自分が最後に指した main の手数 (1 始まり)・手・先手から見た値・value_kind。
    book: Option<BookMain>,
    /// `ply`・`moves`・`book` が main を指して着いた局のものか。
    main_seen: bool,
    evals: Vec<Mean>,
    opp_run_max: usize,
    opp_run_long: u64,
    /// 合流をつないだ相手の定跡の続き (`book_chain`) の最長の手数と、即指しが `--prep-run` 手以上だった局数。
    opp_book_reach: usize,
    opp_book_games: u64,
    /// `opp_book_games` の局と相手の定跡の続きの手数。続きの長い順に最大 `PREP_GAMES_MAX` 局。
    prep_games: Vec<(usize, String)>,
    /// 出口の局面の評価値 (自分の側から見た値) と局。良い順に最大 `PREP_GAMES_MAX` 局。
    best_games: Vec<(i64, String)>,
    opp_off_book: u64,
    miss_loss: Vec<String>,
    miss_draw: Vec<String>,
    miss_win: u64,
}

impl Exit {
    /// 勝敗の向きの誤り: 定跡の値 (自分の側から見た値) の向きと、その局の自分の側の勝敗が逆の局を数える。
    fn judge(
        &mut self,
        own: &str,
        book_value: Option<i64>,
        score: f64,
        game: String,
        draw_value: i64,
    ) {
        let view = book_value.map(|v| side_view(own, v));
        if score == 0.0 && view.is_none_or(|v| v > 0) {
            self.miss_loss.push(game);
        } else if score == 0.5 && view.is_some_and(|v| v > draw_value) {
            self.miss_draw.push(game);
        } else if score == 1.0 && view.is_some_and(|v| v < 0) {
            self.miss_win += 1;
        }
    }
}

#[derive(Default)]
struct Funnel {
    games: u64,
    exits: u64,
    rejoined: u64,
    ended_in_book: u64,
    left_main: u64,
}

struct Walker<'a> {
    args: &'a GameExitsArgs,
    offsets: Vec<u32>,
    book: Book,
    reach: [HashSet<String>; 2],
    exit_values: [HashMap<String, BookMain>; 2],
    exits: HashMap<(String, &'static str), Exit>,
    funnel: [Funnel; 2],
}

/// USI の手順を「1▲７六歩 2△３四歩」の形の日本語の手順にする。
fn moves_ja(moves: &str) -> Result<String> {
    let mut pos = Position::new();
    pos.set_hirate();
    let mut previous_dest = None;
    let mut out = Vec::new();
    for (i, usi) in moves.split_whitespace().enumerate() {
        let mv = Move::from_usi(usi).with_context(|| format!("{} 手目: {usi}", i + 1))?;
        let text = crate::kif::move_text(&pos, mv, previous_dest)?;
        // KIF の移動元 `(77)` は表示に要らない。
        let text = text.split('(').next().unwrap_or_default();
        let mark = if pos.side_to_move() == Color::Black {
            '▲'
        } else {
            '△'
        };
        out.push(format!("{}{mark}{text}", i + 1));
        apply_usi_move(&mut pos, usi)?;
        previous_dest = Some(mv.to());
    }
    Ok(out.join(" "))
}

fn side_view(own: &str, value: i64) -> i64 {
    if own == "b" { value } else { -value }
}

/// 手数 `ply` (0 始まりの添字) とその次の手の評価値の平均。両者が同じ局面を評価した値を合わせる。
fn eval_near(evals: &[Option<i64>], ply: usize) -> Option<i64> {
    let v: Vec<i64> = [ply, ply + 1]
        .iter()
        .filter_map(|&i| evals.get(i).copied().flatten())
        .map(|x| x.clamp(-MEAN_CLAMP, MEAN_CLAMP))
        .collect();
    (!v.is_empty()).then(|| v.iter().sum::<i64>() / v.len() as i64)
}

impl Walker<'_> {
    fn game(&mut self, g: &GameRecord) -> Result<()> {
        for (si, own) in [(0usize, "b"), (1usize, "w")] {
            self.side(g, si, own)?;
        }
        Ok(())
    }

    fn side(&mut self, g: &GameRecord, si: usize, own: &'static str) -> Result<()> {
        self.funnel[si].games += 1;
        let mut on = true;
        let mut rejoined = false;
        let mut last_main: Option<BookMain> = None;
        let mut exit = None;
        for (ply, key) in g.keys.iter().enumerate() {
            let end = ply == g.moves.len();
            if side(key) == own {
                if !on && self.reach[si].contains(key) {
                    on = true;
                    rejoined = true;
                }
                if on {
                    let main = self.book.get(key)?.and_then(|p| p.main);
                    let Some((mv, value, kind, _)) = main else {
                        exit = Some(ply);
                        break;
                    };
                    if !end && g.moves[ply] == mv {
                        // 元データの evals は手番側から見た値。
                        last_main =
                            Some((Some(ply + 1), mv, value.map(|v| side_view(own, v)), kind));
                    } else if !end {
                        on = false;
                        last_main = None;
                    }
                }
            }
            if end {
                if on {
                    self.funnel[si].ended_in_book += 1;
                } else {
                    self.funnel[si].left_main += 1;
                }
            }
        }
        if rejoined {
            self.funnel[si].rejoined += 1;
        }
        let Some(exit_ply) = exit else { return Ok(()) };
        self.funnel[si].exits += 1;
        let key = &g.keys[exit_ply];
        // 出口の直前の相手の手が、その局面の元データの手にあるか。
        let opp_in_book = match exit_ply.checked_sub(1) {
            Some(i) => self.book.get(&g.keys[i])?.is_some_and(|p| p.moves.contains(&g.moves[i])),
            None => true,
        };
        let own_score = if own == "b" {
            g.black_score
        } else {
            1.0 - g.black_score
        };
        // 出口の後に相手が即指しで続けた手数 (相手の定跡が続いている目安)。
        let mut run = 0;
        let mut i = exit_ply + 1;
        while i < g.moves.len() && g.times[i].is_some_and(|t| t <= self.args.instant_secs) {
            run += 1;
            i += 2;
        }
        // 局は手順前後で出口に着く手数が出口ごとの `ply` と違うことがあるので、その局の出口の手数を添える。
        let game_id = format!("{}:{}@{}", g.source, g.name, exit_ply + 1);
        let e = self.exits.entry((key.clone(), own)).or_insert_with(|| Exit {
            ply: exit_ply + 1,
            moves: g.moves[..exit_ply].join(" "),
            book: last_main.clone().or_else(|| self.exit_values[si].get(key).cloned()),
            main_seen: last_main.is_some(),
            evals: self.offsets.iter().map(|_| Mean::default()).collect(),
            ..Exit::default()
        });
        // 表の手順と値は、main を指して着いた最初の局のものにする。
        if !e.main_seen && last_main.is_some() {
            e.ply = exit_ply + 1;
            e.moves = g.moves[..exit_ply].join(" ");
            e.book = last_main.clone();
            e.main_seen = true;
        }
        e.games += 1;
        e.own_games += u64::from(g.own);
        *e.sources.entry(g.source.clone()).or_default() += 1;
        e.score += own_score;
        if own_score == 1.0 {
            e.wins += 1;
        } else if own_score == 0.0 {
            e.losses += 1;
        } else {
            e.draws += 1;
        }
        for (m, &o) in e.evals.iter_mut().zip(&self.offsets) {
            m.add(eval_near(&g.evals, exit_ply + o as usize));
        }
        e.opp_run_max = e.opp_run_max.max(run);
        e.opp_run_long += u64::from(run >= self.args.prep_run);
        // 局数に比例してメモリが増えないよう、局の一覧は鍵の大きい局だけを持つ。
        let (reach, book_moves) =
            book_chain(&g.times, exit_ply + 1, self.args.instant_secs, self.args.prep_gap);
        e.opp_book_reach = e.opp_book_reach.max(reach);
        if book_moves > 0 && book_moves >= self.args.prep_run {
            e.opp_book_games += 1;
            keep_top(&mut e.prep_games, reach, &game_id);
        }
        if let Some(v) = eval_near(&g.evals, exit_ply) {
            keep_top(&mut e.best_games, side_view(own, v), &game_id);
        }
        e.opp_off_book += u64::from(!opp_in_book);
        // 定跡の値は、その局で出口の手前に最後に指した main の値。main から外れたまま出口に合流した局は、
        // 元データで出口へ着く手前の main の値で判定する。
        let value = match &last_main {
            Some(b) => b.2,
            None => self.exit_values[si].get(key).and_then(|b| b.2),
        };
        e.judge(own, value, own_score, game_id, self.args.draw_value(own));
        Ok(())
    }

    fn write_table(&self, out: &mut File) -> Result<()> {
        write!(
            out,
            "side\tply\tgames\town_games\tsources\tscore\twins\tdraws\tlosses\tbook_ply\tbook_move\tbook_value\tbook_kind\ttarget_miss"
        )?;
        for o in &self.offsets {
            write!(out, "\teval_{o}\teval_{o}_n")?;
        }
        writeln!(
            out,
            "\topp_run_max\topp_run_long\topp_book_reach\topp_book_games\topp_off_book\tmiss_loss\tmiss_draw\tmiss_win\tkey\tmoves\tmoves_ja\tmiss_games\tprep_games\tbest_games"
        )?;
        let mut rows: Vec<_> = self.exits.iter().collect();
        rows.sort_by(|((ka, sa), a), ((kb, sb), b)| {
            (b.miss_loss.len(), b.miss_draw.len(), b.games)
                .cmp(&(a.miss_loss.len(), a.miss_draw.len(), a.games))
                .then(a.ply.cmp(&b.ply))
                .then(sa.cmp(sb))
                .then(ka.cmp(kb))
        });
        for ((key, own), e) in rows {
            let (book_ply, book_move, book_value, book_kind) = match &e.book {
                Some((p, m, v, k)) => (
                    p.map_or(String::new(), |p| p.to_string()),
                    m.as_str(),
                    *v,
                    if v.is_some() { k.as_str() } else { "none" },
                ),
                None => (String::new(), "", None, "no-book-move"),
            };
            let target_miss = match book_value {
                None => "",
                Some(v)
                    if (*own == "b" && v < self.args.target_black)
                        || (*own == "w" && v >= self.args.target_white) =>
                {
                    "yes"
                }
                Some(_) => "no",
            };
            let sources: Vec<_> = e.sources.iter().map(|(s, n)| format!("{s}:{n}")).collect();
            write!(
                out,
                "{own}\t{}\t{}\t{}\t{}\t{:.2}\t{}\t{}\t{}\t{book_ply}\t{book_move}\t{}\t{book_kind}\t{target_miss}",
                e.ply,
                e.games,
                e.own_games,
                sources.join(","),
                e.score / e.games as f64,
                e.wins,
                e.draws,
                e.losses,
                book_value.map_or(String::new(), |v| format!("{v:+}")),
            )?;
            for m in &e.evals {
                write!(out, "\t{}\t{}", m.text(), m.n)?;
            }
            let mut miss_games = e.miss_loss.clone();
            miss_games.extend(e.miss_draw.iter().cloned());
            let prep_games: Vec<_> = e.prep_games.iter().map(|(_, id)| id.as_str()).collect();
            let best_games: Vec<_> = e.best_games.iter().map(|(_, id)| id.as_str()).collect();
            writeln!(
                out,
                "\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{key}\t{}\t{}\t{}\t{}\t{}",
                e.opp_run_max,
                e.opp_run_long,
                e.opp_book_reach,
                e.opp_book_games,
                e.opp_off_book,
                e.miss_loss.len(),
                e.miss_draw.len(),
                e.miss_win,
                e.moves,
                moves_ja(&e.moves)?,
                miss_games.join(","),
                prep_games.join(","),
                best_games.join(",")
            )?;
        }
        Ok(())
    }
}

pub(in crate::book_tree) fn run(args: GameExitsArgs) -> Result<()> {
    check_date("--from", args.from.as_deref())?;
    check_date("--to", args.to.as_deref())?;
    if let (Some(from), Some(to)) = (&args.from, &args.to) {
        ensure!(from <= to, "--from は --to 以前の日付にしてください");
    }
    // 同じ名前を複数の dir に付けてよい (年ごとの置き場をまとめて 1 つの名前で数える)。
    let labels: BTreeSet<&str> = args.csa_dirs.iter().map(|(l, _)| l.as_str()).collect();
    let dirs: Vec<PathBuf> = args
        .csa_dirs
        .iter()
        .map(|(_, d)| d.canonicalize().with_context(|| format!("開けません: {}", d.display())))
        .collect::<Result<_>>()?;
    for out in [&args.table, &args.summary] {
        let absolute = std::path::absolute(out)?;
        let parent = absolute
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .unwrap_or(absolute.clone());
        ensure!(
            !dirs.iter().any(|d| parent.starts_with(d)),
            "出力先 {} が --csa-dir の下にあります",
            out.display()
        );
    }
    for (flag, label) in args
        .min_rates
        .iter()
        .map(|(l, _)| ("--min-rate", l))
        .chain(args.rates.iter().map(|(l, _)| ("--rates", l)))
    {
        ensure!(
            labels.contains(label.as_str()),
            "{flag} の名前 {label} が --csa-dir にありません"
        );
    }
    ensure!(args.own_players.iter().all(|p| !p.is_empty()), "--own-player は空にできません");
    ensure!(
        args.after.iter().all(|&n| (1..=MAX_AFTER).contains(&n)),
        "--after は 1〜{MAX_AFTER} で指定してください"
    );
    let mut offsets = vec![0];
    offsets.extend(args.after.iter().copied());
    ensure!(
        offsets.windows(2).all(|w| w[0] < w[1]),
        "--after は小さい順に重ねずに指定してください"
    );
    let schema_paths = args.schema.as_deref().map(schema::paths).unwrap_or_default();
    let mut inputs = vec![("--master", args.master.as_path())];
    inputs.extend(schema_paths.iter().map(|p| ("--schema", p.as_path())));
    inputs.extend(args.rates.iter().map(|(_, p)| ("--rates", p.as_path())));
    reject_same_file(&args.table, &inputs)?;
    inputs.push(("--table", &args.table));
    reject_same_file(&args.summary, &inputs)?;

    let mut book = Book {
        index: MasterIndex::open(&args.master, &Schema::load(args.schema.as_deref())?)?,
        cache: HashMap::new(),
    };
    let reach = [book.reach("b")?, book.reach("w")?];
    let exit_values = [
        book.exit_values("b", &reach[0])?,
        book.exit_values("w", &reach[1])?,
    ];
    eprintln!("main の線の局面と出口: 先手 {}・後手 {}", reach[0].len(), reach[1].len());
    let mut walker = Walker {
        args: &args,
        offsets,
        book,
        reach,
        exit_values,
        exits: HashMap::new(),
        funnel: Default::default(),
    };
    let mut skipped: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    let mut used: BTreeMap<&str, u64> = BTreeMap::new();
    for (label, dir) in &args.csa_dirs {
        let min_rate = args.min_rates.iter().rev().find(|(l, _)| l == label).map(|(_, r)| *r);
        let rates = match args.rates.iter().rev().find(|(l, _)| l == label) {
            Some((_, p)) if min_rate.is_some() => Some(read_rates(p)?),
            _ => None,
        };
        visit_csa_files(dir, &mut |path| {
            match read_game(path, label, &args, min_rate, rates.as_ref())? {
                Ok(game) => {
                    walker.game(&game)?;
                    *used.entry(label).or_default() += 1;
                }
                Err(skip) => {
                    let reason = match skip {
                        Skip::Date => "date",
                        Skip::Unreadable => "unreadable",
                        Skip::NotHirate => "not-hirate",
                        Skip::NoResult => "no-result",
                        Skip::Rate => "rate",
                    };
                    *skipped.entry((label, reason)).or_default() += 1;
                }
            }
            Ok(())
        })?;
    }
    let mut table = tempfile::tempfile()?;
    walker.write_table(&mut table)?;
    let mut summary = tempfile::tempfile()?;
    writeln!(summary, "side\tgames\treached_exit\tended_in_book\tleft_main\trejoined")?;
    for (f, own) in walker.funnel.iter().zip(["b", "w"]) {
        writeln!(
            summary,
            "{own}\t{}\t{}\t{}\t{}\t{}",
            f.games, f.exits, f.ended_in_book, f.left_main, f.rejoined
        )?;
    }
    copy_output(&mut table, &args.table)?;
    copy_output(&mut summary, &args.summary)?;
    for (label, n) in &used {
        eprintln!("{label}: 使った局 {n}");
    }
    for ((label, reason), n) in &skipped {
        eprintln!("{label}: 除いた局 {reason} {n}");
    }
    let holes = walker
        .exits
        .values()
        .filter(|e| !e.miss_loss.is_empty() || !e.miss_draw.is_empty())
        .count();
    eprintln!("出口 {} (勝敗の向きを誤った局のある出口 {holes})", walker.exits.len());
    Ok(())
}

#[cfg(test)]
mod tests;
