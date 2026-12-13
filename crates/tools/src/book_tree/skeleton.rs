//! 出口まで読んだ線に、初手から線の根までの手順 (序盤の骨格) を足す。
//!
//! 骨格の行には lineage `skeleton:<線の id>` を付け、実戦で使わない間は `hold:<線の id>` も付ける。
//! `master export` は `hold:` の付いた行を指さない手として書き出す。
use super::export::{Schema, files};
use super::master_table::{self, Row, mean_eval};
use super::model::{child, side};
use super::reply_graph::HIRATE_KEY;
use super::walk::{advance, open_book};
use crate::book_db::{parse_position_line, position_from_sfen, strip_ply};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use rshogi_book::Book;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) const SKELETON_KIND: &str = "skeleton";
pub(super) const HOLD_KIND: &str = "hold";

#[derive(Args, Debug)]
pub(super) struct SkeletonArgs {
    /// 定跡の元データの表 (TSV)
    #[arg(long)]
    master: PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 線の一覧 (JSON Lines。1 行に id・own・root か roots、任意で threshold)
    #[arg(long)]
    lines: PathBuf,
    /// 出力先 (まだ無いディレクトリ)
    #[arg(long)]
    out: PathBuf,
    /// 骨格を入れる出口の値の絶対値の下限 (線の threshold が優先)
    #[arg(long, default_value_t = 150)]
    threshold: i32,
    /// 骨格を実戦で使う出口の値の絶対値の下限
    #[arg(long, default_value_t = 300)]
    settled: i32,
    /// 初手から根までの手順を探す定跡 (.db / .ybb)。元データだけで見つからなければ指定順に足して探す
    #[arg(long)]
    path_book: Vec<PathBuf>,
    /// 手順を探すときに展開する局面数の上限 (探す段ごと)
    #[arg(long, default_value_t = 2_000_000)]
    path_max_positions: usize,
    /// 相手の手の候補を引く定跡 (.db / .ybb)。重みや順位で切らずに全候補手を使う
    #[arg(long)]
    reply_book: Vec<PathBuf>,
    /// 一覧から外す相手の手 (TSV、見出しに key・move)
    #[arg(long)]
    skip_replies: Vec<PathBuf>,
    /// 足す行の since
    #[arg(long)]
    since: String,
    /// 足す行の note
    #[arg(long, default_value = "")]
    note: String,
    /// 元データを書き換える
    #[arg(long)]
    apply: bool,
}

#[derive(Debug, Deserialize)]
struct LineSpec {
    id: String,
    own: String,
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    threshold: Option<i32>,
}

#[derive(Debug, Clone)]
struct LineRoot {
    key: String,
    /// `startpos moves` で渡された手順
    moves: Option<Vec<String>>,
    /// 根の手数 (初手を指す前の局面が 1)
    ply: usize,
}

#[derive(Debug)]
struct Line {
    id: String,
    own: String,
    roots: Vec<LineRoot>,
    threshold: i32,
}

fn check_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 64
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "線の id は [A-Za-z0-9_-] の 1〜64 文字にしてください: {id}"
    );
    Ok(())
}

fn normal_key(sfen: &str) -> Result<String> {
    Ok(strip_ply(&position_from_sfen(sfen)?.to_sfen()).to_owned())
}

fn parse_line_root(text: &str) -> Result<LineRoot> {
    let tokens: Vec<_> = text.split_whitespace().collect();
    match tokens.as_slice() {
        ["startpos"] => Ok(LineRoot {
            key: HIRATE_KEY.into(),
            moves: Some(vec![]),
            ply: 1,
        }),
        ["startpos", "moves", moves @ ..] => {
            let mut key = HIRATE_KEY.to_owned();
            for (i, mv) in moves.iter().enumerate() {
                key = advance(&key, mv).with_context(|| format!("{} 手目", i + 1))?;
            }
            Ok(LineRoot {
                key,
                moves: Some(moves.iter().map(|m| (*m).to_owned()).collect()),
                ply: moves.len() + 1,
            })
        }
        ["sfen", _, _, _, ply] => {
            let ply: usize = ply.parse().context("根の手数が不正です")?;
            ensure!(ply >= 1, "根の手数は 1 以上にしてください");
            Ok(LineRoot {
                key: normal_key(&parse_position_line(text)?)?,
                moves: None,
                ply,
            })
        }
        _ => {
            bail!("根は `sfen <盤> <手番> <持駒> <手数>` か `startpos moves <手順>` にしてください")
        }
    }
}

fn read_lines(path: &Path, threshold: i32) -> Result<Vec<Line>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("読めません: {}", path.display()))?;
    let mut lines = Vec::new();
    let mut ids = BTreeSet::new();
    for (n, text) in text.lines().enumerate() {
        if text.trim().is_empty() {
            continue;
        }
        let at = || format!("{}:{}", path.display(), n + 1);
        let spec: LineSpec = serde_json::from_str(text).with_context(at)?;
        check_id(&spec.id).with_context(at)?;
        ensure!(ids.insert(spec.id.clone()), "{}: 線の id が重なっています: {}", at(), spec.id);
        ensure!(matches!(spec.own.as_str(), "b" | "w"), "{}: own は b か w にしてください", at());
        let mut roots = Vec::new();
        for text in spec.root.iter().chain(&spec.roots) {
            roots.push(parse_line_root(text).with_context(at)?);
        }
        ensure!(!roots.is_empty(), "{}: root か roots が必要です", at());
        let threshold = spec.threshold.unwrap_or(threshold);
        ensure!(threshold > 0, "{}: threshold は正の値にしてください", at());
        lines.push(Line {
            id: spec.id,
            own: spec.own,
            roots,
            threshold,
        });
    }
    Ok(lines)
}

/// 元データの行と、局面ごとの行の位置。
struct Master {
    rows: Vec<Row>,
    by_key: HashMap<String, Vec<usize>>,
}

impl Master {
    fn new(rows: Vec<Row>) -> Self {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            by_key.entry(row.get("key").to_owned()).or_default().push(i);
        }
        Self { rows, by_key }
    }

    fn rows(&self, key: &str) -> impl Iterator<Item = &Row> {
        self.by_key.get(key).into_iter().flatten().map(|&i| &self.rows[i])
    }

    fn find(&self, key: &str, mv: &str) -> Option<usize> {
        self.by_key.get(key)?.iter().copied().find(|&i| self.rows[i].get("move") == mv)
    }

    fn has_playable(&self, key: &str) -> bool {
        self.rows(key).any(|r| matches!(r.get("role"), "main" | "alt"))
    }

    fn has_main(&self, key: &str) -> bool {
        self.rows(key).any(|r| r.get("role") == "main")
    }

    fn push(&mut self, row: Row) {
        self.by_key.entry(row.get("key").to_owned()).or_default().push(self.rows.len());
        self.rows.push(row);
    }
}

fn lineage_entries(row: &Row) -> Vec<String> {
    row.get("lineage")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn has_lineage(row: &Row, kind: &str, name: &str) -> bool {
    lineage_entries(row).iter().any(|e| e.split_once(':') == Some((kind, name)))
}

fn is_skeleton(row: &Row) -> bool {
    lineage_entries(row)
        .iter()
        .any(|e| e.split_once(':').is_some_and(|(k, _)| k == SKELETON_KIND))
}

fn is_held(row: &Row) -> bool {
    lineage_entries(row)
        .iter()
        .any(|e| e.split_once(':').is_some_and(|(k, _)| k == HOLD_KIND))
}

/// lineage の `kind:name` を足すか外す。変わったら true。
fn set_lineage(row: &mut Row, kind: &str, name: &str, present: bool) -> bool {
    let mut entries = lineage_entries(row);
    let entry = format!("{kind}:{name}");
    let had = entries.contains(&entry);
    if had == present {
        return false;
    }
    if present {
        entries.push(entry);
    } else {
        entries.retain(|e| *e != entry);
    }
    row.set("lineage", entries.join(","));
    true
}

fn value_black(mover_key: &str, value: i32) -> i32 {
    if side(mover_key) == "w" {
        -value
    } else {
        value
    }
}

fn no_legal_moves(key: &str) -> Result<bool> {
    let pos = position_from_sfen(&format!("{key} 1"))?;
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    Ok(legal.is_empty())
}

#[derive(Debug, Clone)]
struct Entry {
    from: String,
    mv: String,
    /// 手を指した側から見た値
    value: Option<i32>,
}

#[derive(Debug)]
struct Exit {
    key: String,
    entries: Vec<Entry>,
    terminal: bool,
}

impl Exit {
    /// 入る手の値の絶対値の最小 (値の無い手があれば None)。
    fn min_abs(&self) -> Option<i32> {
        self.entries.iter().map(|e| e.value.map(i32::abs)).min().flatten()
    }

    fn reaches(&self, threshold: i32) -> bool {
        self.terminal || self.min_abs().is_some_and(|v| v >= threshold)
    }
}

/// 線の根から、`own` の側は main、相手の側は main・alt で辿って着く出口。
fn line_exits(master: &Master, roots: &[String], own: &str) -> Result<Vec<Exit>> {
    let mut seen: HashSet<String> = roots.iter().cloned().collect();
    let mut queue: VecDeque<String> = roots.iter().cloned().collect();
    let mut exits: BTreeMap<String, Exit> = BTreeMap::new();
    while let Some(key) = queue.pop_front() {
        let own_turn = side(&key) == own;
        for row in master.rows(&key) {
            let followed = match row.get("role") {
                "main" => true,
                "alt" => !own_turn,
                _ => false,
            };
            if !followed {
                continue;
            }
            let mv = row.get("move");
            let next = child(&key, mv)?;
            if master.has_playable(&next) {
                if seen.insert(next.clone()) {
                    queue.push_back(next);
                }
                continue;
            }
            let value = mean_eval(row.get("evals"))?;
            exits
                .entry(next.clone())
                .or_insert_with(|| Exit {
                    key: next,
                    entries: Vec::new(),
                    terminal: false,
                })
                .entries
                .push(Entry {
                    from: key.clone(),
                    mv: mv.to_owned(),
                    value,
                });
        }
    }
    let mut exits: Vec<_> = exits.into_values().collect();
    for exit in &mut exits {
        exit.terminal = no_legal_moves(&exit.key)?;
    }
    Ok(exits)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// 根が元データに無い
    NoRoot,
    /// 届かない出口がある
    Below,
    /// すべて threshold に届き、settled に届かない出口が残る
    Partial,
    /// すべて settled に届いた
    Done,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoRoot => "noroot",
            Self::Below => "below",
            Self::Partial => "partial",
            Self::Done => "done",
        }
    }
}

struct Judged {
    exits: Vec<Exit>,
    status: Status,
}

fn judge(master: &Master, line: &Line, settled: i32) -> Result<Judged> {
    let roots: Vec<String> = line.roots.iter().map(|r| r.key.clone()).collect();
    if roots.iter().any(|k| !master.has_playable(k)) {
        return Ok(Judged {
            exits: vec![],
            status: Status::NoRoot,
        });
    }
    let exits = line_exits(master, &roots, &line.own)?;
    let status = if !exits.iter().all(|e| e.reaches(line.threshold)) {
        Status::Below
    } else if exits.iter().all(|e| e.reaches(settled.max(line.threshold))) {
        Status::Done
    } else {
        Status::Partial
    };
    Ok(Judged { exits, status })
}

/// 手順を探す定跡の 1 つ。
struct PathBook {
    name: String,
    book: Book,
    cache: HashMap<String, Vec<String>>,
}

impl PathBook {
    fn moves(&mut self, key: &str) -> Result<&[String]> {
        if !self.cache.contains_key(key) {
            let moves = self
                .book
                .entry_moves(&format!("{key} 1"))?
                .into_iter()
                .map(|m| m.move_usi)
                .collect();
            self.cache.insert(key.to_owned(), moves);
        }
        Ok(&self.cache[key])
    }
}

#[derive(Debug, Clone)]
struct FoundPath {
    moves: Vec<String>,
    /// 手順を見つけた段 (`master` か、最後に足した定跡の名前、`given`)
    source: String,
}

/// 初手から `target` までの手順を、元データ (record を除く) と定跡の手で幅優先に探す。
/// 元データだけで探し、見つからなければ定跡を 1 つずつ足して探し直す。
fn find_path(
    master: &Master,
    books: &mut [PathBook],
    target: &str,
    max_moves: usize,
    max_positions: usize,
) -> Result<Option<FoundPath>> {
    for stage in 0..=books.len() {
        let mut parent: HashMap<String, (String, String)> = HashMap::new();
        let mut layer = vec![HIRATE_KEY.to_owned()];
        let mut seen: HashSet<String> = HashSet::from([HIRATE_KEY.to_owned()]);
        if target == HIRATE_KEY {
            return Ok(Some(FoundPath {
                moves: vec![],
                source: "master".into(),
            }));
        }
        let mut expanded = 0usize;
        'search: for _ in 0..max_moves {
            let mut next_layer = Vec::new();
            for key in &layer {
                expanded += 1;
                if expanded > max_positions {
                    break 'search;
                }
                let mut moves: Vec<String> = Vec::new();
                let blocked: BTreeSet<&str> = master
                    .rows(key)
                    .filter(|r| r.get("role") == "record")
                    .map(|r| r.get("move"))
                    .collect();
                for row in master.rows(key) {
                    if row.get("role") != "record" {
                        moves.push(row.get("move").to_owned());
                    }
                }
                for book in books[..stage].iter_mut() {
                    for mv in book.moves(key)? {
                        if !blocked.contains(mv.as_str()) && !moves.contains(mv) {
                            moves.push(mv.clone());
                        }
                    }
                }
                for mv in moves {
                    let Ok(next) = child(key, &mv) else {
                        continue;
                    };
                    if !seen.insert(next.clone()) {
                        continue;
                    }
                    parent.insert(next.clone(), (key.clone(), mv));
                    if next == target {
                        let mut path = Vec::new();
                        let mut at = next;
                        while let Some((from, mv)) = parent.get(&at) {
                            path.push(mv.clone());
                            at = from.clone();
                        }
                        path.reverse();
                        let source = if stage == 0 {
                            "master".to_owned()
                        } else {
                            books[stage - 1].name.clone()
                        };
                        return Ok(Some(FoundPath {
                            moves: path,
                            source,
                        }));
                    }
                    next_layer.push(next);
                }
            }
            if next_layer.is_empty() {
                break;
            }
            layer = next_layer;
        }
    }
    Ok(None)
}

/// 手順の各局面 (初期局面から根まで) と、その局面で指す手 (根では None)。
fn path_positions(moves: &[String]) -> Result<Vec<(String, Option<String>)>> {
    let mut key = HIRATE_KEY.to_owned();
    let mut out = Vec::new();
    for mv in moves {
        let next = advance(&key, mv)?;
        out.push((key, Some(mv.clone())));
        key = next;
    }
    out.push((key, None));
    Ok(out)
}

struct ReplyBook {
    name: String,
    book: Book,
}

#[derive(Debug, Default)]
struct Reply {
    lines: BTreeSet<String>,
    ply: usize,
    child: String,
    sources: Vec<String>,
}

fn read_skips(paths: &[PathBuf]) -> Result<HashSet<(String, String)>> {
    let mut skips = HashSet::new();
    for path in paths {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("読めません: {}", path.display()))?;
        let mut lines = text.lines();
        let header: Vec<_> = lines.next().unwrap_or("").split('\t').collect();
        let col = |name: &str| {
            header
                .iter()
                .position(|h| *h == name)
                .with_context(|| format!("{}: 見出しに {name} がありません", path.display()))
        };
        let (k, m) = (col("key")?, col("move")?);
        for line in lines.filter(|l| !l.trim().is_empty()) {
            let fields: Vec<_> = line.split('\t').collect();
            let key = fields.get(k).context("key の列がありません")?;
            let mv = fields.get(m).context("move の列がありません")?;
            skips.insert((normal_key(&format!("{key} 1"))?, (*mv).to_owned()));
        }
    }
    Ok(skips)
}

fn book_name(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("book").to_owned()
}

/// `master export` 用: `hold:` の付いた行を指さない手 (bench) にする。main を外した局面では、
/// 残った alt のうち値の一番良い手 (同じなら行の順で先) を main にする。
pub(super) fn withhold(rows: &mut [Row]) -> Result<Withheld> {
    let mut out = Withheld::default();
    let mut demoted_main = BTreeSet::new();
    for row in rows.iter_mut() {
        if !is_held(row) || master_table::is_unplayed(row.get("role")) {
            continue;
        }
        if row.get("role") == "main" {
            demoted_main.insert(row.get("key").to_owned());
        }
        row.set("role", "bench".into());
        out.moves += 1;
    }
    if demoted_main.is_empty() {
        return Ok(out);
    }
    let mut best: BTreeMap<String, (Option<i32>, usize)> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.get("role") != "alt" || !demoted_main.contains(row.get("key")) {
            continue;
        }
        let value = mean_eval(row.get("evals"))?;
        let slot = best.entry(row.get("key").to_owned()).or_insert((value, i));
        if value > slot.0 {
            *slot = (value, i);
        }
    }
    out.positions = demoted_main.len();
    out.promoted = best.len();
    for (_, i) in best.into_values() {
        rows[i].set("role", "main".into());
    }
    Ok(out)
}

#[derive(Debug, Default)]
pub(super) struct Withheld {
    moves: usize,
    positions: usize,
    promoted: usize,
}

impl Withheld {
    pub(super) fn print(&self, out: &mut impl Write) -> Result<()> {
        writeln!(
            out,
            "withheld (hold): moves={}, main withheld positions={}, alt promoted to main={}",
            self.moves, self.positions, self.promoted
        )?;
        Ok(())
    }
}

pub(super) fn run(args: SkeletonArgs) -> Result<()> {
    run_to(args, &mut std::io::stdout().lock())
}

fn run_to(args: SkeletonArgs, out: &mut impl Write) -> Result<()> {
    ensure!(
        args.threshold > 0 && args.settled > 0,
        "threshold と settled は正の値にしてください"
    );
    ensure!(
        !args.since.trim().is_empty() && !args.since.contains(['\t', '\r', '\n']),
        "--since が空か、タブ・改行を含みます"
    );
    ensure!(!args.note.contains(['\t', '\r', '\n']), "--note にタブ・改行は使えません");
    ensure!(!args.out.exists(), "出力先が既にあります: {}", args.out.display());
    let mut protected = vec![args.lines.clone()];
    protected.extend(args.path_book.iter().cloned());
    protected.extend(args.reply_book.iter().cloned());
    protected.extend(args.skip_replies.iter().cloned());
    if let Some(dir) = &args.schema {
        protected.extend(super::schema::paths(dir));
    }
    files::guard(std::slice::from_ref(&args.master), &protected, true)?;
    let schema = Schema::load(args.schema.as_deref())?;
    let lines = read_lines(&args.lines, args.threshold)?;
    let skips = read_skips(&args.skip_replies)?;
    let (rows, errors) = super::add::read_table(&args.master)?;
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    let errors = schema.validate(master_table::format_master(&rows))?;
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    if args.apply {
        for (name, kinds) in [
            ("source", vec!["skeleton"]),
            ("lineage", vec![SKELETON_KIND, HOLD_KIND]),
        ] {
            for kind in kinds {
                let known = if name == "source" {
                    schema.sources.is_empty() || schema.sources.iter().any(|(s, _)| s == kind)
                } else {
                    schema.lineage_kinds.is_empty()
                        || schema.lineage_kinds.iter().any(|k| k == kind)
                };
                ensure!(known, "schema に {name} `{kind}` がありません");
            }
        }
    }
    let original_len = rows.len();
    let mut master = Master::new(rows);

    let mut judged = Vec::new();
    for line in &lines {
        judged.push(judge(&master, line, args.settled)?);
    }

    let mut path_books = args
        .path_book
        .iter()
        .map(|p| {
            Ok(PathBook {
                name: book_name(p),
                book: open_book(p)?,
                cache: HashMap::new(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    // 線ごと・根ごとの手順 (骨格を入れる線だけ)。
    let mut paths: Vec<Vec<Option<FoundPath>>> = Vec::new();
    for (line, j) in lines.iter().zip(&judged) {
        let mut line_paths = Vec::new();
        if matches!(j.status, Status::Partial | Status::Done) {
            for root in &line.roots {
                let found = match &root.moves {
                    Some(moves) => Some(FoundPath {
                        moves: moves.clone(),
                        source: "given".into(),
                    }),
                    None => find_path(
                        &master,
                        &mut path_books,
                        &root.key,
                        root.ply.saturating_sub(1),
                        args.path_max_positions,
                    )?,
                };
                line_paths.push(found);
            }
        }
        paths.push(line_paths);
    }

    // 骨格の行を足す (hold は後で決める)。
    let mut added: Vec<usize> = Vec::new();
    let mut lineage_changes = 0usize;
    for (line, line_paths) in lines.iter().zip(&paths) {
        if line_paths.iter().any(Option::is_none) {
            continue;
        }
        for found in line_paths.iter().flatten() {
            for (i, (key, mv)) in path_positions(&found.moves)?.into_iter().enumerate() {
                let Some(mv) = mv else { continue };
                match master.find(&key, &mv) {
                    Some(at) => {
                        if is_skeleton(&master.rows[at]) {
                            lineage_changes += usize::from(set_lineage(
                                &mut master.rows[at],
                                SKELETON_KIND,
                                &line.id,
                                true,
                            ));
                        }
                    }
                    None => {
                        let role = if master.has_main(&key) {
                            "bench"
                        } else {
                            "main"
                        };
                        let row = Row::from_fields(&[
                            ("key", key.clone()),
                            ("ply", (i + 1).to_string()),
                            ("move", mv.clone()),
                            ("role", role.into()),
                            ("source", "skeleton".into()),
                            ("lineage", format!("{SKELETON_KIND}:{}", line.id)),
                            ("tier", "wide".into()),
                            ("since", args.since.clone()),
                            ("note", args.note.clone()),
                        ]);
                        added.push(master.rows.len());
                        master.push(row);
                    }
                }
            }
        }
    }

    // 相手の手の一覧。
    let reply_books = args
        .reply_book
        .iter()
        .map(|p| {
            Ok(ReplyBook {
                name: book_name(p),
                book: open_book(p)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut settled_exits = HashSet::new();
    for (line, j) in lines.iter().zip(&judged) {
        if j.status == Status::Done {
            settled_exits.extend(j.exits.iter().map(|e| e.key.clone()));
            settled_exits.extend(line.roots.iter().map(|r| r.key.clone()));
        }
    }
    let mut replies: BTreeMap<(String, String), Reply> = BTreeMap::new();
    let mut open_replies: Vec<usize> = vec![0; lines.len()];
    let mut skipped_replies = 0usize;
    for (n, (line, line_paths)) in lines.iter().zip(&paths).enumerate() {
        if line_paths.is_empty() || line_paths.iter().any(Option::is_none) {
            continue;
        }
        let mut positions = BTreeMap::new();
        for found in line_paths.iter().flatten() {
            for (i, (key, _)) in path_positions(&found.moves)?.into_iter().enumerate() {
                positions.entry(key).or_insert(i + 1);
            }
        }
        for (key, ply) in positions {
            if side(&key) == line.own {
                continue;
            }
            let mut candidates: Vec<(String, String)> = Vec::new();
            for rb in &reply_books {
                for m in rb.book.entry_moves(&format!("{key} 1"))? {
                    candidates.push((
                        m.move_usi.clone(),
                        format!("{}:v={}:n={}", rb.name, m.value, m.move_count),
                    ));
                }
            }
            for (mv, source) in candidates {
                let Ok(next) = child(&key, &mv) else { continue };
                if master.by_key.contains_key(&next) || settled_exits.contains(&next) {
                    continue;
                }
                if skips.contains(&(key.clone(), mv.clone())) {
                    skipped_replies += 1;
                    continue;
                }
                let reply = replies.entry((key.clone(), mv.clone())).or_insert_with(|| Reply {
                    ply,
                    child: next,
                    ..Reply::default()
                });
                reply.lines.insert(line.id.clone());
                if !reply.sources.contains(&source) {
                    reply.sources.push(source);
                }
            }
        }
        open_replies[n] = replies.values().filter(|r| r.lines.contains(&line.id)).count();
    }

    // 線ごとの hold。骨格を入れる線は settled に届き、一覧が空のときだけ外す。
    // 骨格を入れない線でも、前に入れた骨格の行には hold を付け直す。
    let mut hold_changes = 0usize;
    let mut holds = Vec::new();
    for (n, (line, j)) in lines.iter().zip(&judged).enumerate() {
        let complete = !paths[n].is_empty() && paths[n].iter().all(Option::is_some);
        let hold = !(complete && j.status == Status::Done && open_replies[n] == 0);
        holds.push(hold);
        for row in master.rows.iter_mut() {
            if has_lineage(row, SKELETON_KIND, &line.id) {
                hold_changes += usize::from(set_lineage(row, HOLD_KIND, &line.id, hold));
            }
        }
    }

    std::fs::create_dir_all(&args.out)?;
    let mut table = String::from(
        "id\town\troots\tthreshold\texits\tbelow_threshold\tbelow_settled\tnovalue\tterminal\tmin_abs\tstatus\troot_value_black\tpath_plies\tpath_sources\treplies\thold\n",
    );
    let mut exits_table =
        String::from("id\tkey\tentry_key\tentry_move\tvalue_black\tterminal\treached\n");
    for (n, (line, j)) in lines.iter().zip(&judged).enumerate() {
        let below_t = j.exits.iter().filter(|e| !e.reaches(line.threshold)).count();
        let below_s =
            j.exits.iter().filter(|e| !e.reaches(args.settled.max(line.threshold))).count();
        let novalue = j.exits.iter().filter(|e| !e.terminal && e.min_abs().is_none()).count();
        let terminal = j.exits.iter().filter(|e| e.terminal).count();
        let min_abs = j
            .exits
            .iter()
            .filter(|e| !e.terminal)
            .filter_map(Exit::min_abs)
            .min()
            .map(|v| v.to_string())
            .unwrap_or_default();
        let root_values: Vec<String> = line
            .roots
            .iter()
            .map(|r| {
                master
                    .rows(&r.key)
                    .find(|row| row.get("role") == "main")
                    .and_then(|row| mean_eval(row.get("evals")).ok().flatten())
                    .map(|v| value_black(&r.key, v).to_string())
                    .unwrap_or_default()
            })
            .collect();
        let (plies, sources): (Vec<String>, Vec<String>) = paths[n]
            .iter()
            .map(|p| match p {
                Some(p) => (p.moves.len().to_string(), p.source.clone()),
                None => (String::new(), "notfound".into()),
            })
            .unzip();
        let status = match (j.status, paths[n].iter().any(Option::is_none)) {
            (Status::Partial | Status::Done, true) => "nopath",
            (s, _) => s.as_str(),
        };
        writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{below_t}\t{below_s}\t{novalue}\t{terminal}\t{min_abs}\t{status}\t{}\t{}\t{}\t{}\t{}",
            line.id,
            line.own,
            line.roots.iter().map(|r| r.key.as_str()).collect::<Vec<_>>().join(","),
            line.threshold,
            j.exits.len(),
            root_values.join(","),
            plies.join(","),
            sources.join(","),
            open_replies[n],
            u8::from(holds[n]),
        )?;
        for e in &j.exits {
            for entry in &e.entries {
                writeln!(
                    exits_table,
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    line.id,
                    e.key,
                    entry.from,
                    entry.mv,
                    entry
                        .value
                        .map(|v| value_black(&entry.from, v).to_string())
                        .unwrap_or_default(),
                    u8::from(e.terminal),
                    u8::from(e.reaches(line.threshold)),
                )?;
            }
        }
    }
    let mut reply_table = String::from("lines\tply\tkey\tmove\tchild\tsources\n");
    for ((key, mv), r) in &replies {
        writeln!(
            reply_table,
            "{}\t{}\t{key}\t{mv}\t{}\t{}",
            r.lines.iter().cloned().collect::<Vec<_>>().join(","),
            r.ply,
            r.child,
            r.sources.join(","),
        )?;
    }
    let added_rows: Vec<Row> = added.iter().map(|&i| master.rows[i].clone()).collect();
    let add_text = master_table::format_master(&added_rows);
    for (name, text) in [
        ("lines.tsv", &table),
        ("exits.tsv", &exits_table),
        ("replies.tsv", &reply_table),
        ("add.tsv", &add_text),
    ] {
        crate::common::io::write_atomic(&args.out.join(name), text)?;
    }

    for (status, label) in [
        (Status::NoRoot, "noroot"),
        (Status::Below, "below"),
        (Status::Partial, "partial"),
        (Status::Done, "done"),
    ] {
        writeln!(out, "lines {label}: {}", judged.iter().filter(|j| j.status == status).count())?;
    }
    writeln!(
        out,
        "lines without path: {}",
        paths.iter().filter(|p| p.iter().any(Option::is_none)).count()
    )?;
    let new_positions = added_rows.iter().map(|r| r.get("key")).collect::<BTreeSet<_>>().len();
    writeln!(out, "added positions: {new_positions}; added moves: {}", added_rows.len())?;
    writeln!(out, "open replies: {}; skipped replies: {skipped_replies}", replies.len())?;
    writeln!(
        out,
        "hold changes: {hold_changes}; held lines: {}",
        holds.iter().filter(|h| **h).count()
    )?;

    if args.apply && added.is_empty() && hold_changes == 0 && lineage_changes == 0 {
        writeln!(out, "applied: rows {original_len} -> {original_len} (no changes)")?;
        return Ok(());
    }
    if !args.apply {
        writeln!(
            out,
            "OK (dry run): rows {original_len} -> {}; master not written",
            master.rows.len()
        )?;
        return Ok(());
    }
    let mut rows = master.rows;
    for row in &rows[original_len..] {
        schema.validate_row(row)?;
    }
    super::add::sort_rows(&mut rows);
    let text = master_table::format_master(&rows);
    let errors = schema.validate(text.clone())?;
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    let parent = args
        .master
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(text.as_bytes())?;
    temporary.flush()?;
    files::guard(std::slice::from_ref(&args.master), &protected, true)?;
    temporary.persist(&args.master).map_err(|e| e.error)?;
    writeln!(out, "applied: rows {original_len} -> {}", rows.len())?;
    Ok(())
}

#[cfg(test)]
mod tests;
