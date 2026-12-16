//! `book_mine borrow cut`: 大きい定跡から根ごとの部分木を切り出す。

use super::{
    BookInfo, CutParams, EDGES, EDGES_HEADER, Edge, Kind, META, META_VERSION, Meta, NODES,
    NODES_HEADER, Node, RootInfo, Subtree, columns, side, turn,
};
use crate::book_backprop::DrawValues;
use crate::book_tree::audit::{MasterValue, master_values};
use crate::book_tree::journal::{digest, read_source};
use crate::book_tree::master_table::read_master;
use crate::book_tree::model::{child, single_legal_move};
use crate::book_tree::targets::{DEFAULT_PRIORITY, Line, Opts, parse_root};
use crate::common::io::write_atomic;
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use rshogi_book::{Book, BookEntryMove};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, BufWriter, Write as _};
use std::path::{Path, PathBuf};

#[derive(Args, Debug)]
pub(super) struct CutArgs {
    /// 大きい定跡 (.db か YaneuraOu の .ybb)。.db は sfen 行が手数を除いた SFEN のバイト順に並んでいること (ファイル上で二分探索する)
    #[arg(long)]
    book: PathBuf,
    /// 根の一覧 (JSON Lines、1 行に id・root・own。他の項目は読まない)
    #[arg(long)]
    roots: PathBuf,
    /// 出力先 (まだ無い dir)
    #[arg(long)]
    out: PathBuf,
    /// 自分の手番で、大きい定跡の最善の値からこの差以内の手を伸ばす
    #[arg(long, default_value_t = 30)]
    own_diff: i32,
    /// 相手の手番で、大きい定跡の最善の値からこの差以内の手を伸ばす (--opp-top の手と合わせる)
    #[arg(long, default_value_t = 100)]
    opp_diff: i32,
    /// 相手の手番で、大きい定跡の値の上位この数の手を伸ばす (--opp-diff の手と合わせる)
    #[arg(long, default_value_t = 2)]
    opp_top: usize,
    /// 根からの手数の上限。この手数の局面は出口にする
    #[arg(long, default_value_t = 20)]
    max_plies: usize,
    /// 根ごとの局面数の上限。伸ばすと超える局面は出口にする
    #[arg(long, default_value_t = 20000)]
    pub(super) max_positions: usize,
    /// 自分の手番の途中の局面を、自分の手のこの数おきに読む (根を含む)。0 では途中の局面を読まない
    #[arg(long, default_value_t = 0)]
    check_every: usize,
    /// 定跡の元データの表。既定ではここにある局面 (根を除く) を出口にする
    #[arg(long)]
    master: Option<PathBuf>,
    /// 元データの値を使って止める (use)、止めて読む (read)、元データの先も辿る (follow)
    #[arg(long, value_enum, default_value_t = MasterExit::Use, requires = "master")]
    pub(super) master_exit: MasterExit,
    /// 局面数の上限で止めた局面を読む (read) か、読まずに残す (skip)
    #[arg(long, value_enum, default_value_t = CapExit::Read)]
    pub(super) cap_exit: CapExit,
    /// 同じ own の根をまたいで局面の展開を共有する
    #[arg(long)]
    pub(super) shared: bool,
    /// 足す手 (TSV、見出しに key・move。`borrow value` の marks.tsv をそのまま渡せる)。どの根でも同じ局面に足す
    #[arg(long)]
    extra: Option<PathBuf>,
    /// 残す出口の局面 (TSV、見出しに key。他の列は読まない)。切り出した部分木を、根からこの出口へ至る
    /// 手順 1 本ずつに削る。手順の外の手と局面は部分木に残さない (--shared・--check-every 0・own が同じ根だけで使う)
    #[arg(long)]
    keep_exits: Option<PathBuf>,
    /// キューの行の id `<根の id>_<tag>_<b|w>` に入れる名前。読む局面の組を変えたら変える
    #[arg(long, default_value = "ext")]
    tag: String,
    /// キューの行の priority
    #[arg(long, default_value_t = DEFAULT_PRIORITY)]
    priority: u32,
    /// 読む局面を、局面ごとにどれか 1 つに割り当てて、分け先ごとのキュー (`parts/part-<i>.jsonl`) にも書く。
    /// 値は分け先ごとの速さの比 (カンマ区切り、例 `55,65,78`)。根の順に初めて出た局面から、
    /// (割り当て済みの数 + 1) / 速さ が一番小さい分け先に入れる
    #[arg(long, value_delimiter = ',')]
    parts: Vec<u32>,
    /// `--parts` の分け先から、この台帳に読みのある局面を除く (serve が書いている台帳は複製して渡す)
    #[arg(long)]
    skip_journal: Option<PathBuf>,
    /// `--skip-journal` の台帳で使う読みの条件の指紋 (台帳に条件が複数あるとき)
    #[arg(long, requires = "skip_journal")]
    fingerprint: Option<String>,
}

#[cfg(test)]
impl CutArgs {
    pub(super) fn for_test(
        book: PathBuf,
        roots: PathBuf,
        out: PathBuf,
        master: Option<PathBuf>,
    ) -> Self {
        Self {
            book,
            roots,
            out,
            own_diff: 30,
            opp_diff: 20,
            opp_top: 1,
            max_plies: 4,
            max_positions: 100,
            check_every: 1,
            master,
            master_exit: MasterExit::Use,
            cap_exit: CapExit::Read,
            shared: false,
            extra: None,
            keep_exits: None,
            tag: "ext".into(),
            priority: DEFAULT_PRIORITY,
            parts: Vec::new(),
            skip_journal: None,
            fingerprint: None,
        }
    }

    pub(super) fn set_check_every(&mut self, every: usize) {
        self.check_every = every;
    }

    pub(super) fn set_keep_exits(&mut self, path: PathBuf) {
        self.keep_exits = Some(path);
    }

    pub(super) fn set_parts(
        &mut self,
        parts: Vec<u32>,
        skip_journal: Option<PathBuf>,
        fingerprint: Option<String>,
    ) {
        self.parts = parts;
        self.skip_journal = skip_journal;
        self.fingerprint = fingerprint;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum MasterExit {
    Use,
    Read,
    Follow,
}

impl MasterExit {
    fn as_str(self) -> &'static str {
        match self {
            MasterExit::Use => "use",
            MasterExit::Read => "read",
            MasterExit::Follow => "follow",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum CapExit {
    #[default]
    Read,
    Skip,
}

/// `tree` のキューの行もそのまま読めるよう、`id`・`root`・`own` 以外の項目は無視する。
#[derive(Debug, Deserialize)]
struct RootLine {
    id: String,
    root: String,
    own: String,
}

/// 元データの局面で止めるときの値。
pub(super) struct MasterStop<'a> {
    pub values: &'a BTreeMap<String, MasterValue>,
    pub mode: MasterExit,
    pub moves: &'a BTreeMap<String, Vec<String>>,
}

/// 元データの局面を出口にするとき、元データの値を使えるか。自分の手番は main、相手の手番は 1 位の値を使う。
pub(super) fn master_value(value: &MasterValue, own_turn: bool) -> Option<i32> {
    if own_turn { value.main } else { value.best }
}

pub(super) fn run(args: CutArgs) -> Result<()> {
    let params = CutParams {
        own_diff: args.own_diff,
        opp_diff: args.opp_diff,
        opp_top: args.opp_top,
        max_plies: args.max_plies,
        max_positions: args.max_positions,
        check_every: args.check_every,
        cap_exit: args.cap_exit,
        shared: args.shared,
        master_exit: args.master.as_ref().map(|_| args.master_exit.as_str().to_owned()),
    };
    ensure!(params.own_diff >= 0 && params.opp_diff >= 0, "差は 0 以上にしてください");
    ensure!(params.max_positions >= 1, "--max-positions は 1 以上にしてください");
    ensure!(args.parts.iter().all(|&v| v > 0), "--parts の速さは 1 以上にしてください");
    ensure!(
        args.skip_journal.is_none() || !args.parts.is_empty(),
        "--skip-journal は --parts と一緒に指定してください"
    );
    ensure!(
        !args.tag.is_empty() && args.tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "--tag は [A-Za-z0-9-] にしてください"
    );
    let mut roots = read_roots(&args.roots)?;
    if args.shared {
        roots.sort_by(|a, b| a.id.cmp(&b.id));
    }
    // 確認点は残した手順の外の手も候補にして印を付けるので、手順だけを残す切り出しとは一緒に使えない。
    ensure!(
        args.keep_exits.is_none() || args.check_every == 0,
        "--keep-exits は --check-every 0 で使ってください"
    );
    // 削った部分木は、同じ局面でも根ごとに残る手が違う。登録は同じ局面の候補を 1 つの根のものに置き換えるので、
    // 局面が 1 つの部分木にだけ入る形 (共有・同じ own) に限らないと、残した手順の手が登録で消える。
    ensure!(
        args.keep_exits.is_none() || (args.shared && roots.iter().all(|r| r.own == roots[0].own)),
        "--keep-exits は --shared を付け、own が同じ根だけで使ってください"
    );
    let wanted = args.keep_exits.as_deref().map(read_keep_exits).transpose()?;
    let extras = match &args.extra {
        Some(path) => read_extras(path)?,
        None => BTreeMap::new(),
    };
    let master_rows = args.master.as_ref().map(|path| read_master(path)).transpose()?;
    let master = master_rows
        .as_ref()
        .map(|rows| master_values(rows, DrawValues::default()))
        .transpose()?;
    let master_moves: BTreeMap<String, Vec<String>> = master_rows
        .as_ref()
        .filter(|_| args.master_exit == MasterExit::Follow)
        .map(|rows| {
            rows.0
                .iter()
                .map(|(key, pos)| (key.clone(), pos.moves.iter().map(|m| m.mv.clone()).collect()))
                .collect()
        })
        .unwrap_or_default();
    drop(master_rows);
    let book = Book::open_on_the_fly(&args.book, true).with_context(|| {
        format!(
            "{} を開けません (.db は sfen 行が手数を除いた SFEN のバイト順に並んでいる必要があります。並んでいなければ並べ替えた写しを渡す)",
            args.book.display()
        )
    })?;
    let info = BookInfo {
        name: args
            .book
            .file_name()
            .context("--book のファイル名がありません")?
            .to_string_lossy()
            .into_owned(),
        bytes: std::fs::metadata(&args.book)?.len(),
        sha256: digest(&args.book)?,
    };
    ensure!(
        !info.name.contains(['\t', '\n', '\r']),
        "--book のファイル名にタブや改行は使えません"
    );
    std::fs::create_dir_all(
        args.out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    std::fs::create_dir(&args.out).with_context(|| {
        format!("{} を作れません (まだ無い dir にしてください)", args.out.display())
    })?;

    let mut nodes_out = BufWriter::new(std::fs::File::create(args.out.join(NODES))?);
    let mut edges_out = BufWriter::new(std::fs::File::create(args.out.join(EDGES))?);
    writeln!(nodes_out, "{NODES_HEADER}")?;
    writeln!(edges_out, "{EDGES_HEADER}")?;
    let mut summary = String::from(
        "id\town\tin_book\tpositions\tinner\texit_nobook\texit_depth\texit_cap\texit_master\tchecks\treads\textra_used\tskipped_caps\n",
    );
    let mut reads: BTreeMap<String, u32> = BTreeMap::new();
    let mut first_seen: Vec<String> = Vec::new();
    let mut queue = String::new();
    let mut extras_used: BTreeSet<(String, String)> = BTreeSet::new();
    let mut lookup = |sfen: &str| book.entry_moves(sfen).map_err(anyhow::Error::from);
    let stop = master.as_ref().map(|values| MasterStop {
        values,
        mode: args.master_exit,
        moves: &master_moves,
    });
    let mut kept = KeptExits::default();
    let mut shared = if args.shared {
        Some(cut_shared(&roots, &params, &mut lookup, stop.as_ref(), &extras)?)
    } else {
        None
    };
    if let (Some(trees), Some(wanted)) = (&mut shared, &wanted) {
        for tree in trees {
            keep_paths(tree, wanted, &mut kept)?;
        }
    }
    // 共有では、同じ局面を根にした後の id は担当局面を持たない。その根の局面が残ったかは own ごとに見る。
    let shared_kept: BTreeSet<(&str, &str)> = shared
        .as_ref()
        .filter(|_| wanted.is_some())
        .map(|trees| {
            roots
                .iter()
                .zip(trees)
                .flat_map(|(root, tree)| {
                    tree.nodes.keys().map(move |key| (root.own.as_str(), key.as_str()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut kept_roots = Vec::new();
    let shared_in_book: BTreeSet<_> = shared
        .as_ref()
        .map(|trees| {
            roots
                .iter()
                .zip(trees)
                .flat_map(|(root, tree)| {
                    tree.edges
                        .iter()
                        .filter(|e| e.book_value.is_some() || e.extra || e.master)
                        .map(move |e| (root.own.as_str(), e.key.as_str()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut skipped_caps = 0;
    for (index, root) in roots.iter().enumerate() {
        let mut local;
        let tree = if let Some(trees) = &shared {
            &trees[index]
        } else {
            local = cut_root(root, &params, &mut lookup, stop.as_ref(), &extras)?;
            if let Some(wanted) = &wanted {
                keep_paths(&mut local, wanted, &mut kept)?;
            }
            &local
        };
        // 残す出口が 1 つも無い根は、値を付ける局面が無いので出力から外す。
        if wanted.is_some()
            && tree.nodes.is_empty()
            && !shared_kept.contains(&(root.own.as_str(), root.key.as_str()))
        {
            continue;
        }
        kept_roots.push(root.clone());
        skipped_caps += tree.nodes.values().filter(|n| n.kind == Kind::Cap && !n.read).count();
        let used: BTreeSet<(&str, &str)> = tree
            .edges
            .iter()
            .filter(|e| e.extra)
            .map(|e| (e.key.as_str(), e.mv.as_str()))
            .collect();
        extras_used.extend(used.iter().map(|&(k, m)| (k.to_owned(), m.to_owned())));
        for (key, node) in &tree.nodes {
            writeln!(
                nodes_out,
                "{}\t{key}\t{}\t{}\t{}\t{}\t{}\t{}",
                root.id,
                node.ply,
                node.level,
                side(key),
                turn(key, &root.own),
                node.kind.as_str(),
                u8::from(node.read)
            )?;
            if node.read {
                let ply = reads.entry(key.clone()).or_insert_with(|| {
                    first_seen.push(key.clone());
                    node.ply
                });
                *ply = (*ply).min(node.ply);
            }
        }
        for e in &tree.edges {
            writeln!(
                edges_out,
                "{}\t{}\t{}\t{}\t{}\t{}",
                root.id,
                e.key,
                e.mv,
                e.child,
                e.book_value.map_or_else(String::new, |v| v.to_string()),
                if e.extra {
                    "extra"
                } else if e.master {
                    "master"
                } else {
                    "book"
                }
            )?;
        }
        let count = |kind: Kind| tree.nodes.values().filter(|n| n.kind == kind).count();
        let root_in_book = tree
            .edges
            .iter()
            .any(|e| e.key == root.key && (e.book_value.is_some() || e.extra || e.master))
            || shared_in_book.contains(&(root.own.as_str(), root.key.as_str()));
        let checks = tree.nodes.values().filter(|n| n.kind == Kind::Inner && n.read).count();
        let row_reads = tree.nodes.values().filter(|n| n.read).count();
        writeln!(
            summary,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{checks}\t{row_reads}\t{}\t{}",
            root.id,
            root.own,
            u8::from(root_in_book),
            tree.nodes.len(),
            count(Kind::Inner),
            count(Kind::Nobook),
            count(Kind::Depth),
            count(Kind::Cap),
            count(Kind::Master),
            used.len(),
            tree.nodes.values().filter(|n| n.kind == Kind::Cap && !n.read).count()
        )?;
        for line in queue_lines(root, tree, &args.tag, args.priority)? {
            queue.push_str(&serde_json::to_string(&line)?);
            queue.push('\n');
        }
    }
    nodes_out.flush()?;
    edges_out.flush()?;
    let kept_exits = match &wanted {
        Some(wanted) => {
            if kept_roots.is_empty() {
                // 途中まで書いた出力を残すと、同じ --out でやり直せない。
                drop((nodes_out, edges_out));
                std::fs::remove_dir_all(&args.out)?;
                anyhow::bail!("--keep-exits の局面が、どの根の部分木の出口にもありません");
            }
            let mut list = String::from("key\tstate\n");
            let mut inner = 0;
            for key in wanted {
                let state = if kept.exits.contains(key) {
                    "kept"
                } else if kept.inner.contains(key) {
                    inner += 1;
                    "inner"
                } else {
                    "missing"
                };
                writeln!(list, "{key}\t{state}")?;
            }
            write_atomic(&args.out.join("keep_exits.tsv"), &list)?;
            println!(
                "残した出口 {} / 指定 {} (部分木の途中の局面 {inner}・部分木に無い {})",
                kept.exits.len(),
                wanted.len(),
                wanted.len() - kept.exits.len() - inner
            );
            Some(kept.exits.len())
        }
        None => None,
    };
    let mut read_list = String::from("key\tply\n");
    for (key, ply) in &reads {
        writeln!(read_list, "{key}\t{ply}")?;
    }
    write_atomic(&args.out.join("reads.tsv"), &read_list)?;
    write_atomic(&args.out.join("targets.jsonl"), &queue)?;
    write_atomic(&args.out.join("summary.tsv"), &summary)?;
    if !args.parts.is_empty() {
        write_parts(&args, &reads, &first_seen)?;
    }
    let meta = Meta {
        version: META_VERSION.into(),
        book: info,
        params,
        roots: if wanted.is_some() { kept_roots } else { roots },
        skipped_caps,
        kept_exits,
    };
    write_atomic(&args.out.join(META), &serde_json::to_string_pretty(&meta)?)?;
    print!("{summary}");
    println!("読む局面 (根をまたいで重複を除く) {}", reads.len());
    if skipped_caps > 0 {
        println!("上限で止めて読まない局面 {skipped_caps} (この先は未完了)");
    }
    let unused_extras = extras
        .iter()
        .flat_map(|(k, moves)| moves.iter().map(move |m| (k.clone(), m.clone())))
        .filter(|km| !extras_used.contains(km))
        .count();
    // --keep-exits では、足した後に手順の外として削った手も使わなかった手に入るので出さない。
    if unused_extras > 0 && wanted.is_none() {
        println!(
            "足せなかった --extra の手 {unused_extras} (どの根でも部分木の途中の自分の手番の局面に無い、または非合法)"
        );
    }
    Ok(())
}

fn check_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 64
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "id は [A-Za-z0-9_-] の 1〜64 文字が必要です: {id}"
    );
    Ok(())
}

fn read_roots(path: &Path) -> Result<Vec<RootInfo>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} を読めません", path.display()))?;
    let mut roots = Vec::new();
    let mut ids = BTreeSet::new();
    for (n, text) in BufReader::new(file).lines().enumerate() {
        let text = text?;
        if text.trim().is_empty() {
            continue;
        }
        let at = || format!("{}:{}", path.display(), n + 1);
        let line: RootLine = serde_json::from_str(&text).with_context(at)?;
        check_id(&line.id).with_context(at)?;
        ensure!(ids.insert(line.id.clone()), "{}: id が重なっています: {}", at(), line.id);
        ensure!(matches!(line.own.as_str(), "b" | "w"), "{}: own は b / w にしてください", at());
        let root = parse_root(&line.root).with_context(at)?;
        ensure!(
            side(&root.key) == line.own,
            "{}: 根は自分の手番の局面にしてください: {}",
            at(),
            line.id
        );
        roots.push(RootInfo {
            id: line.id,
            own: line.own,
            key: root.key,
            ply: root.ply,
        });
    }
    ensure!(!roots.is_empty(), "根がありません: {}", path.display());
    Ok(roots)
}

/// 局面 key → 足す手。
type Extras = BTreeMap<String, Vec<String>>;

fn read_extras(path: &Path) -> Result<Extras> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} を読めません", path.display()))?;
    let mut lines = BufReader::new(file).lines();
    let header = lines.next().transpose()?.context("--extra が空です")?;
    let col = columns(&header, &["key", "move"])?;
    let mut extras: Extras = BTreeMap::new();
    for line in lines {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let c: Vec<&str> = line.split('\t').collect();
        let get = |i: usize| {
            c.get(col[i])
                .copied()
                .with_context(|| format!("--extra の列が足りません: {line}"))
        };
        let moves = extras.entry(get(0)?.to_owned()).or_default();
        let mv = get(1)?.to_owned();
        if !moves.contains(&mv) {
            moves.push(mv);
        }
    }
    Ok(extras)
}

/// `--keep-exits` の局面の一覧を読む。
fn read_keep_exits(path: &Path) -> Result<BTreeSet<String>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} を読めません", path.display()))?;
    let mut lines = BufReader::new(file).lines();
    let header = lines.next().transpose()?.context("--keep-exits が空です")?;
    let col = columns(&header, &["key"])?[0];
    let mut keys = BTreeSet::new();
    for line in lines {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let key = line
            .split('\t')
            .nth(col)
            .with_context(|| format!("--keep-exits の列が足りません: {line}"))?;
        keys.insert(key.to_owned());
    }
    ensure!(!keys.is_empty(), "--keep-exits に局面がありません");
    Ok(keys)
}

/// `--keep-exits` の局面のうち、出口として残したものと、部分木の途中にあって残せなかったもの。
#[derive(Debug, Default)]
pub(super) struct KeptExits {
    pub(super) exits: BTreeSet<String>,
    pub(super) inner: BTreeSet<String>,
}

/// 部分木を、根から `wanted` の出口へ至る手順 1 本ずつに削る。
///
/// 出口から、段が 1 つ小さい親 (複数あれば key・手の小さい方) を根まで辿る。幅優先の切り出しでは、段 L の局面を
/// 初めて登録した親が同じ担当の段 L-1 にあるので、`--shared` で根ごとに分けた部分木でも担当の根まで 1 本で着く。
/// 唯一の合法手でつないだ辺は、既にある局面の段を更新しない。段がちょうど 1 つ小さい親だけを辿ることで、
/// 残した局面の段と手数が削る前と同じ意味を保つ。
///
/// 手の出ている局面は値をその先から受けるので手順の端にできず、`kept.inner` に入れるだけにする
/// (途中の局面と、唯一の合法手で読む対象を子へ移した元データの局面)。
pub(super) fn keep_paths(
    tree: &mut Subtree,
    wanted: &BTreeSet<String>,
    kept: &mut KeptExits,
) -> Result<()> {
    let mut into: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, edge) in tree.edges.iter().enumerate() {
        into.entry(edge.child.as_str()).or_default().push(i);
    }
    let has_moves: BTreeSet<&str> = tree.edges.iter().map(|e| e.key.as_str()).collect();
    let mut keep_nodes: BTreeSet<String> = BTreeSet::new();
    let mut keep_edges: BTreeSet<usize> = BTreeSet::new();
    for (key, node) in &tree.nodes {
        if !wanted.contains(key) {
            continue;
        }
        if node.kind == Kind::Inner || has_moves.contains(key.as_str()) {
            kept.inner.insert(key.clone());
            continue;
        }
        kept.exits.insert(key.clone());
        let mut cur = key.as_str();
        while keep_nodes.insert(cur.to_owned()) {
            let level = tree.nodes[cur].level;
            let parent = into
                .get(cur)
                .into_iter()
                .flatten()
                .copied()
                .filter_map(|i| {
                    let edge = &tree.edges[i];
                    let parent = tree.nodes.get(&edge.key)?;
                    (parent.level + 1 == level).then_some((&edge.key, &edge.mv, i))
                })
                .min();
            let Some((_, _, i)) = parent else {
                ensure!(level == 0, "根へ辿る親がありません: {cur}");
                break;
            };
            keep_edges.insert(i);
            cur = tree.edges[i].key.as_str();
        }
    }
    drop((into, has_moves));
    tree.nodes.retain(|key, _| keep_nodes.contains(key));
    let mut index = 0;
    tree.edges.retain(|_| {
        index += 1;
        keep_edges.contains(&(index - 1))
    });
    Ok(())
}

/// 大きい定跡の手から伸ばす手を選ぶ。`moves` は (手, 値) を定跡の順に並べたもの (合法手だけ)。
pub(super) fn select(moves: &[(String, i32)], own_turn: bool, params: &CutParams) -> Vec<usize> {
    let Some(best) = moves.iter().map(|(_, v)| *v).max() else {
        return Vec::new();
    };
    // 値の降順 (同じ値は定跡の順)。
    let mut order: Vec<usize> = (0..moves.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(moves[i].1));
    order
        .into_iter()
        .enumerate()
        .filter(|&(rank, i)| {
            let gap = i64::from(best) - i64::from(moves[i].1);
            if own_turn {
                gap <= i64::from(params.own_diff)
            } else {
                rank < params.opp_top || gap <= i64::from(params.opp_diff)
            }
        })
        .map(|(_, i)| i)
        .collect()
}

/// 根 1 本の部分木を幅優先で切り出す。同じ局面 (手数を除く key) は 1 つにまとめる。
/// `lookup` は ply 付き SFEN で大きい定跡の手を引く。
pub(super) fn cut_root(
    root: &RootInfo,
    params: &CutParams,
    lookup: &mut impl FnMut(&str) -> Result<Vec<BookEntryMove>>,
    master: Option<&MasterStop>,
    extras: &BTreeMap<String, Vec<String>>,
) -> Result<Subtree> {
    Ok(cut_forest(std::slice::from_ref(root), params, lookup, master, extras)?.remove(0))
}

pub(super) fn cut_shared(
    roots: &[RootInfo],
    params: &CutParams,
    lookup: &mut impl FnMut(&str) -> Result<Vec<BookEntryMove>>,
    master: Option<&MasterStop>,
    extras: &Extras,
) -> Result<Vec<Subtree>> {
    let mut result = vec![Subtree::default(); roots.len()];
    for own in ["b", "w"] {
        let mut indices: Vec<_> = (0..roots.len()).filter(|&i| roots[i].own == own).collect();
        indices.sort_by(|&a, &b| roots[a].id.cmp(&roots[b].id));
        let group: Vec<_> = indices.iter().map(|&i| roots[i].clone()).collect();
        let trees = cut_forest(&group, params, lookup, master, extras)?;
        for (i, tree) in indices.into_iter().zip(trees) {
            result[i] = tree;
        }
    }
    Ok(result)
}

fn cut_forest(
    roots: &[RootInfo],
    params: &CutParams,
    lookup: &mut impl FnMut(&str) -> Result<Vec<BookEntryMove>>,
    master: Option<&MasterStop>,
    extras: &Extras,
) -> Result<Vec<Subtree>> {
    let mut tree = Subtree::default();
    let mut owners = BTreeMap::new();
    let mut counts = vec![0_usize; roots.len()];
    let mut queue = VecDeque::new();
    // 根を先にすべて積むことで、遠い根からの到達が近い根を奪わない。
    for (index, root) in roots.iter().enumerate() {
        if tree.nodes.contains_key(&root.key) {
            continue;
        }
        tree.nodes.insert(
            root.key.clone(),
            Node {
                ply: root.ply,
                level: 0,
                kind: Kind::Inner,
                read: false,
            },
        );
        owners.insert(root.key.clone(), index);
        counts[index] += 1;
        queue.push_back(root.key.clone());
    }
    while let Some(key) = queue.pop_front() {
        let (ply, level) = (tree.nodes[&key].ply, tree.nodes[&key].level);
        let owner = owners[&key];
        let root = &roots[owner];
        let own_turn = side(&key) == root.own;
        let kind = 'kind: {
            if level > 0
                && let Some(stop) = master
                && stop.mode != MasterExit::Follow
                && let Some(value) = stop.values.get(&key)
            {
                tree.nodes.get_mut(&key).expect("局面がある").read =
                    stop.mode == MasterExit::Read || master_value(value, own_turn).is_none();
                break 'kind Kind::Master;
            }
            let mut moves: Vec<(String, i32)> = Vec::new();
            let mut children: Vec<String> = Vec::new();
            for m in lookup(&format!("{key} {ply}"))? {
                if moves.iter().any(|(mv, _)| *mv == m.move_usi) {
                    continue;
                }
                // 非合法手 (定跡の誤り・別の表記) は伸ばさない。
                if let Ok(c) = child(&key, &m.move_usi) {
                    moves.push((m.move_usi, m.value));
                    children.push(c);
                }
            }
            let follow = master.filter(|stop| stop.mode == MasterExit::Follow);
            let from_master = follow
                .and_then(|stop| stop.moves.get(&key))
                .filter(|_| own_turn || moves.is_empty());
            if own_turn
                && let Some(stop) = follow
                && let Some(value) = stop.values.get(&key)
                && value.main.is_none()
            {
                tree.nodes.get_mut(&key).expect("局面がある").read = true;
                break 'kind Kind::Master;
            }
            let mut picked: Vec<(String, Option<i32>, String, bool)> = if let Some(ms) = from_master
            {
                ms.iter()
                    .take(if own_turn { 1 } else { ms.len() })
                    .filter_map(|mv| child(&key, mv).ok().map(|c| (mv.clone(), None, c, false)))
                    .collect()
            } else {
                select(&moves, own_turn, params)
                    .into_iter()
                    .map(|i| (moves[i].0.clone(), Some(moves[i].1), children[i].clone(), false))
                    .collect()
            };
            if picked.is_empty() {
                break 'kind Kind::Nobook;
            }
            if level >= params.max_plies {
                break 'kind Kind::Depth;
            }
            if own_turn {
                for mv in extras.get(&key).into_iter().flatten() {
                    if picked.iter().any(|(m, ..)| m == mv) {
                        continue;
                    }
                    if let Ok(c) = child(&key, mv) {
                        let value = moves.iter().find(|(m, _)| m == mv).map(|(_, v)| *v);
                        picked.push((mv.clone(), value, c, true));
                    }
                }
            }
            let new: BTreeSet<&String> = picked
                .iter()
                .map(|(.., c, _)| c)
                .filter(|c| !tree.nodes.contains_key(*c))
                .collect();
            if counts[owner] + new.len() > params.max_positions {
                break 'kind Kind::Cap;
            }
            picked.sort_by(|a, b| a.0.cmp(&b.0));
            for (mv, book_value, c, extra) in picked {
                if !tree.nodes.contains_key(&c) {
                    tree.nodes.insert(
                        c.clone(),
                        Node {
                            ply: ply.checked_add(1).context("手数の上限")?,
                            level: level + 1,
                            kind: Kind::Inner,
                            read: false,
                        },
                    );
                    owners.insert(c.clone(), owner);
                    counts[owner] += 1;
                    queue.push_back(c.clone());
                }
                tree.edges.push(Edge {
                    key: key.clone(),
                    mv,
                    child: c,
                    book_value,
                    extra,
                    master: from_master.is_some() && !extra,
                });
            }
            Kind::Inner
        };
        let node = tree.nodes.get_mut(&key).expect("局面がある");
        node.kind = kind;
        match kind {
            Kind::Inner => {
                node.read = own_turn
                    && params.check_every > 0
                    && (level / 2).is_multiple_of(params.check_every);
            }
            Kind::Master => {}
            Kind::Cap if params.cap_exit == CapExit::Skip => node.read = false,
            _ => node.read = true,
        }
    }
    let mut connected: BTreeSet<_> = tree.edges.iter().map(|edge| edge.key.clone()).collect();
    let mut pending: VecDeque<_> = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.read)
        .map(|(key, _)| key.clone())
        .collect();
    while let Some(key) = pending.pop_front() {
        let Some(mv) = single_legal_move(&key)? else {
            continue;
        };
        let next = child(&key, &mv)?;
        let node = tree.nodes.get_mut(&key).expect("局面がある");
        node.read = false;
        if node.kind != Kind::Master {
            node.kind = Kind::Inner;
        }
        let ply = node.ply.checked_add(1).context("手数の上限")?;
        let level = node.level.checked_add(1).context("段数の上限")?;
        if connected.insert(key.clone()) {
            tree.edges.push(Edge {
                key: key.clone(),
                mv,
                child: next.clone(),
                book_value: None,
                extra: false,
                master: false,
            });
        }
        // tree serve が省く唯一手は、上限の外でも値の根拠となる子へ接続する。
        if !tree.nodes.contains_key(&next) {
            tree.nodes.insert(
                next.clone(),
                Node {
                    ply,
                    level,
                    kind: Kind::Nobook,
                    read: true,
                },
            );
            owners.insert(next.clone(), owners[&key]);
            pending.push_back(next);
        }
    }
    tree.edges.sort_by(|a, b| (&a.key, &a.mv).cmp(&(&b.key, &b.mv)));
    let mut result = vec![Subtree::default(); roots.len()];
    for (key, node) in tree.nodes {
        result[owners[&key]].nodes.insert(key, node);
    }
    for edge in tree.edges {
        result[owners[&edge.key]].edges.push(edge);
    }
    Ok(result)
}

/// 読む局面を `--parts` 個に分けて `parts/part-<i>.jsonl` に書く。同じ局面を 2 つの分け先で読まない
/// ように、局面ごとに 1 つの分け先に割り当てる。
fn write_parts(args: &CutArgs, reads: &BTreeMap<String, u32>, first_seen: &[String]) -> Result<()> {
    let skip: BTreeSet<String> = match &args.skip_journal {
        Some(path) => {
            let source =
                read_source(path, args.fingerprint.as_deref(), |key| reads.contains_key(key))?;
            let selected = source.selected(args.fingerprint.as_deref());
            println!("台帳の読みがある行 {} を分け先から除く", selected.len());
            selected.keys().map(|key| (*key).to_owned()).collect()
        }
        None => BTreeSet::new(),
    };
    let mut parts: Vec<[Vec<String>; 2]> = vec![[Vec::new(), Vec::new()]; args.parts.len()];
    for key in first_seen.iter().filter(|k| !skip.contains(*k)) {
        // 入れた後の数 / 速さ が最小の分け先 (同じなら番号の小さい方)。比べるのは
        // (n_i + 1) / v_i < (n_j + 1) / v_j を掛け算にした形。
        let load = |i: usize| (parts[i][0].len() + parts[i][1].len() + 1) as u64;
        let best = (0..parts.len())
            .min_by(|&i, &j| {
                (load(i) * u64::from(args.parts[j])).cmp(&(load(j) * u64::from(args.parts[i])))
            })
            .expect("分け先がある");
        let s = usize::from(side(key) == "w");
        parts[best][s].push(format!("sfen {key} {}", reads[key]));
    }
    let dir = args.out.join("parts");
    std::fs::create_dir(&dir)?;
    let mut counts = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let mut text = String::new();
        for (s, sfens) in ["b", "w"].iter().zip(part) {
            let Some((first, rest)) = sfens.split_first() else {
                continue;
            };
            let id = format!("{}_p{i}_{s}", args.tag);
            check_id(&id).context("--tag を短くしてください")?;
            let line = Line {
                group: None,
                id,
                root: first.clone(),
                roots: rest.to_vec(),
                own: (*s).to_owned(),
                depth: 0,
                priority: args.priority,
                hold: false,
                game: Vec::new(),
                opts: Opts::default(),
                memo: Some(format!("borrow cut の読む局面の分け先 {i} (手番 {s})")),
            };
            line.check()?;
            text.push_str(&serde_json::to_string(&line)?);
            text.push('\n');
        }
        write_atomic(&dir.join(format!("part-{i}.jsonl")), &text)?;
        counts.push(part[0].len() + part[1].len());
    }
    println!("分け先ごとの読む局面 {counts:?} (台帳にあって除いた局面 {})", skip.len());
    Ok(())
}

/// 読む局面を手番ごとに段 0 のキューの行にする (同じ行の根は同じ手番が必要)。
fn queue_lines(root: &RootInfo, tree: &Subtree, tag: &str, priority: u32) -> Result<Vec<Line>> {
    let mut lines = Vec::new();
    for s in ["b", "w"] {
        let mut keys = tree
            .nodes
            .iter()
            .filter(|(k, n)| n.read && side(k) == s)
            .map(|(k, n)| format!("sfen {k} {}", n.ply));
        let Some(first) = keys.next() else {
            continue;
        };
        let id = format!("{}_{tag}_{s}", root.id);
        check_id(&id).context("根の id か --tag を短くしてください")?;
        let line = Line {
            group: None,
            id,
            root: first,
            roots: keys.collect(),
            own: root.own.clone(),
            depth: 0,
            priority,
            hold: false,
            game: Vec::new(),
            opts: Opts::default(),
            memo: Some(format!("borrow cut {} の読む局面 (手番 {s})", root.id)),
        };
        line.check()?;
        lines.push(line);
    }
    Ok(lines)
}
