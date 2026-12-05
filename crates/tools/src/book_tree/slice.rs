//! 注目する線と、その局面で比較できる候補手を JSON に書き出す。
use super::{
    export::files,
    kif_tree::{self, ExitReason, Own},
    line_db::{self, AssemblyOptions, InvalidMove, Positions},
    master_index::{DiskIndex, MasterIndex},
    master_table::Row,
    model::side,
    output::NODE_MOVES,
    register,
    schema::{self, Schema},
};
use crate::{
    book_backprop::DrawValues,
    book_db::{position_from_sfen, strip_ply},
    kif::score_for_black,
};
use anyhow::{Context, Result};
use clap::Args;
use rshogi_book::Book;
use rshogi_core::{position::SFEN_HIRATE, types::Color};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

pub(super) fn rows_sha256(rows: &[Row]) -> Option<String> {
    let mut lines: Vec<_> = rows.iter().map(Row::tsv).collect();
    lines.sort();
    (!lines.is_empty()).then(|| format!("{:x}", Sha256::digest(lines.join("\n"))))
}

#[derive(Debug, Args)]
pub(super) struct SliceArgs {
    /// 定跡の元データ (13 列 TSV)
    #[arg(long)]
    master: PathBuf,
    /// 条件・出所・来歴の表を置いたディレクトリ
    #[arg(long)]
    schema: PathBuf,
    /// 元データの版の名前
    #[arg(long)]
    master_name: String,
    /// 初期局面から根までの USI 手順
    #[arg(long)]
    moves: String,
    /// DONE の木を探すディレクトリ (複数指定可)
    #[arg(long, num_args=1.., required=true)]
    tree_out: Vec<PathBuf>,
    /// 自分の側
    #[arg(long)]
    own: Own,
    /// 自分の側から見た出口の値の下限
    #[arg(long, allow_negative_numbers = true)]
    exit_at_least: Option<i64>,
    /// 未展開の相手の応手も出口に含める
    #[arg(long)]
    include_unexpanded_replies: bool,
    /// 先手を自分として解くときの千日手の値 (手番側から)
    #[arg(long, default_value_t=-70, allow_negative_numbers=true)]
    draw_value_black: i32,
    /// 後手を自分として解くときの千日手の値 (手番側から)
    #[arg(long, default_value_t = 70, allow_negative_numbers = true)]
    draw_value_white: i32,
    /// 初期局面と根までの手順を含む、研究ノートのノード数の上限
    #[arg(long, default_value_t = kif_tree::DEFAULT_MAX_NODES)]
    max_nodes: usize,
    /// JSON の出力先
    #[arg(long)]
    out: PathBuf,
    /// 既存の出力を置き換える
    #[arg(long)]
    force: bool,
}

#[derive(Serialize)]
struct Master<'a> {
    name: &'a str,
    sha256: String,
}
#[derive(Serialize)]
struct TreeFile {
    id: usize,
    path: String,
    root: usize,
    tree_db_sha256: String,
}
#[derive(Serialize)]
struct Draw {
    black: i32,
    white: i32,
}
#[derive(Serialize)]
struct Rules {
    own: &'static str,
    exit_at_least: Option<i64>,
    include_unexpanded_replies: bool,
    max_nodes: usize,
}
#[derive(Serialize)]
struct Header<'a> {
    master: Master<'a>,
    trees: Vec<TreeFile>,
    conditions_sha256: String,
    draw: Draw,
    start_sfen: &'static str,
    root_moves: Vec<&'a str>,
    root_key: String,
    rules: Rules,
    written_at: &'a str,
}
#[derive(Serialize)]
struct Slice<'a> {
    content_sha256: String,
    format: &'static str,
    version: u8,
    header: Header<'a>,
    sources: BTreeMap<String, String>,
    conditions: BTreeMap<String, BTreeMap<String, String>>,
    positions: BTreeMap<String, Position>,
    exits: Vec<Exit>,
    errors: Vec<InvalidMove>,
}
#[derive(Serialize)]
struct Position {
    ply: Box<serde_json::value::RawValue>,
    rows_sha256: Option<String>,
    moves: BTreeMap<String, Candidate>,
}

#[derive(Serialize)]
struct Candidate {
    #[serde(skip_serializing_if = "Option::is_none")]
    line_rank: Option<usize>,
    origin: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<usize>,
    value_black: Option<i64>,
    raw_black: Option<i64>,
    #[serde(flatten)]
    metadata: Metadata,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Metadata {
    Master(Box<MasterMove>),
    Tree { value_kind: String },
    RootPath {},
}

impl Metadata {
    fn value_kind(&self) -> &str {
        match self {
            Self::Master(row) => &row.value_kind,
            Self::Tree { value_kind } => value_kind,
            Self::RootPath {} => "unknown",
        }
    }
}

#[derive(Serialize)]
struct MasterMove {
    role: String,
    source: String,
    nodes: String,
    cond: String,
    value_kind: String,
    lineage: Vec<String>,
    tier: String,
    since: String,
    note: String,
    evals_black: Vec<i128>,
}

impl MasterMove {
    fn from_row(row: &Row, mover: Color) -> Result<Self> {
        let field = |name| row.get(name).to_owned();
        let mut evals_black = Vec::new();
        if !row.get("evals").is_empty() {
            for token in row.get("evals").split(',') {
                let value = i128::from(token.parse::<i64>()?);
                evals_black.push(if mover == Color::Black { value } else { -value });
            }
        }
        Ok(Self {
            role: field("role"),
            source: field("source"),
            nodes: field("nodes"),
            cond: field("cond"),
            value_kind: field("value_kind"),
            lineage: row
                .get("lineage")
                .split(',')
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect(),
            tier: field("tier"),
            since: field("since"),
            note: field("note"),
            evals_black,
        })
    }
}

#[derive(Serialize)]
struct Exit {
    key: String,
    #[serde(rename = "move")]
    usi: String,
    path: Vec<String>,
    value_black: Option<i64>,
    value_kind: String,
    mover: String,
    reason: ExitReason,
}

struct TreeSources {
    files: Vec<TreeFile>,
    ids: BTreeMap<PathBuf, usize>,
}

impl TreeSources {
    fn load(
        dirs: Vec<PathBuf>,
        roots: &[PathBuf],
        mut hashes: BTreeMap<PathBuf, String>,
    ) -> Result<Self> {
        let roots = roots.iter().map(|r| r.canonicalize()).collect::<std::io::Result<Vec<_>>>()?;
        let mut paths = Vec::new();
        for dir in dirs {
            let (root, relative) = roots
                .iter()
                .enumerate()
                .find_map(|(i, r)| dir.strip_prefix(r).ok().map(|p| (i, p)))
                .context("木の相対パスを求められません")?;
            let path = relative
                .to_str()
                .context("木のパスは UTF-8 で指定してください")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            paths.push((root, if path.is_empty() { ".".into() } else { path }, dir));
        }
        paths.sort();
        let mut files = Vec::new();
        let mut ids = BTreeMap::new();
        for (id, (root, path, dir)) in paths.into_iter().enumerate() {
            files.push(TreeFile {
                id,
                path,
                root,
                tree_db_sha256: hashes.remove(&dir).context("木のハッシュがありません")?,
            });
            ids.insert(dir, id);
        }
        Ok(Self { files, ids })
    }
}

fn fill_tree_kinds(
    trees: &TreeSources,
    positions: &mut BTreeMap<String, Position>,
    prefix: &BTreeSet<String>,
    inputs: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut selected = BTreeMap::<usize, BTreeMap<String, BTreeSet<String>>>::new();
    for (key, position) in positions.iter_mut() {
        for (usi, mv) in &mut position.moves {
            if let Some(id) = mv.tree {
                selected
                    .entry(id)
                    .or_default()
                    .entry(key.clone())
                    .or_default()
                    .insert(usi.clone());
                if prefix.contains(key) {
                    mv.tree = None;
                }
            }
        }
    }
    for (dir, id) in &trees.ids {
        let table = dir.join(NODE_MOVES);
        let readings = register::reading_files(dir)?;
        inputs.push(table.clone());
        inputs.extend(readings.iter().cloned());
        let Some(moves) = selected.remove(id) else {
            continue;
        };
        let file = match File::open(&table) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mut destinations = BTreeSet::new();
        for (key, candidates) in &moves {
            for usi in candidates {
                destinations.insert(super::model::child(key, usi)?);
            }
        }
        let mut remaining = BTreeMap::<String, usize>::new();
        let mut edges = Vec::new();
        let mut lines = BufReader::new(file).lines();
        anyhow::ensure!(
            lines.next().transpose()?.as_deref() == Some(super::output::NODE_MOVES_HEADER),
            "{NODE_MOVES} の見出しが違います"
        );
        for line in lines {
            let line = line?;
            let key = line.split('\t').next().unwrap_or_default();
            if !destinations.contains(key) && !moves.contains_key(key) {
                continue;
            }
            let cells: Vec<_> = line.split('\t').collect();
            anyhow::ensure!(cells.len() == 9, "{NODE_MOVES} の列の数が違います: {line}");
            if destinations.contains(key) {
                remaining.insert(key.into(), cells[3].parse()?);
            }
            let usi = cells[5];
            if moves.get(key).is_some_and(|m| m.contains(usi)) {
                anyhow::ensure!(
                    matches!(cells[7], "0" | "1"),
                    "{NODE_MOVES}: expanded は 0 / 1 にしてください"
                );
                edges.push((
                    key.to_owned(),
                    usi.to_owned(),
                    super::model::child(key, usi)?,
                    cells[4].parse::<u64>()?,
                    cells[7] == "1",
                ));
            }
        }
        let mut missing: BTreeSet<_> = edges
            .iter()
            .filter_map(|(_, _, dest, _, _)| {
                (!remaining.contains_key(dest)).then_some(dest.as_str())
            })
            .collect();
        let mut known = BTreeSet::new();
        for path in readings {
            if missing.is_empty() {
                break;
            }
            for line in BufReader::new(File::open(path)?).lines() {
                let reading: line_db::TreeRoot = serde_json::from_str(&line?)?;
                let key = strip_ply(&reading.key);
                if missing.remove(key) {
                    known.insert(key.to_owned());
                    if missing.is_empty() {
                        break;
                    }
                }
            }
        }
        for (key, usi, dest, nodes, expanded) in edges {
            let mv = positions
                .get_mut(&key)
                .and_then(|p| p.moves.get_mut(&usi))
                .context("木の候補手がありません")?;
            let kind = register::tree_value_kind(
                remaining.get(&dest).copied(),
                nodes,
                Some(known.contains(&dest)),
                expanded,
            )?;
            match &mut mv.metadata {
                Metadata::Master(row) => row.value_kind = kind,
                Metadata::Tree { value_kind } => *value_kind = kind,
                Metadata::RootPath {} => anyhow::bail!("木の候補手の出所がありません"),
            }
        }
    }
    Ok(())
}

#[derive(serde::Deserialize, Serialize)]
struct Selected {
    raw: Option<i32>,
    tree: Option<usize>,
}

type SelectedMoves = BTreeMap<String, Selected>;

fn index_selected(positions: &Positions, trees: &TreeSources) -> Result<DiskIndex> {
    DiskIndex::build(
        positions.iter().map(|(key, position)| {
            let moves = position
                .moves
                .iter()
                .map(|(usi, mv)| {
                    let tree = mv
                        .tree
                        .as_ref()
                        .map(|(_, dir)| trees.ids.get(dir).copied().context("木の ID がありません"))
                        .transpose()?;
                    Ok((
                        usi,
                        Selected {
                            raw: mv.known.then_some(mv.mv.value),
                            tree,
                        },
                    ))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            Ok(format!("{key}\t{}", serde_json::to_string(&moves)?))
        }),
        positions.len(),
    )
}

struct Database {
    selected: DiskIndex,
    propagated: Book,
}

impl Database {
    fn selected(&mut self, key: &str) -> Result<SelectedMoves> {
        let records = self.selected.records(key)?;
        match records.as_slice() {
            [] => Ok(BTreeMap::new()),
            [row] => {
                Ok(serde_json::from_str(row.split_once('\t').context("候補手の索引が不正です")?.1)?)
            }
            _ => anyhow::bail!("候補手の局面が重複しています: {key}"),
        }
    }

    fn moves(&self, key: &str, selected: &SelectedMoves) -> Result<BTreeMap<String, Option<i32>>> {
        let values: BTreeMap<_, _> = self
            .propagated
            .entry_moves(key)?
            .into_iter()
            .map(|mv| (mv.move_usi, mv.value))
            .collect();
        selected
            .iter()
            .map(|(usi, mv)| {
                let value = mv
                    .raw
                    .map(|_| {
                        values
                            .get(usi)
                            .copied()
                            .with_context(|| format!("伝播後の手がありません: {key} {usi}"))
                    })
                    .transpose()?;
                Ok((usi.clone(), value))
            })
            .collect()
    }

    fn position(
        &mut self,
        key: &str,
        depth: u64,
        prefix: bool,
        index: &mut MasterIndex,
    ) -> Result<Position> {
        let rows = index.rows(key)?;
        let mut min_ply: Option<num_bigint::BigUint> = None;
        for row in &rows {
            if !row.get("ply").is_empty() {
                let n = row.get("ply").parse()?;
                if min_ply.as_ref().is_none_or(|old| n < *old) {
                    min_ply = Some(n);
                }
            }
        }
        let ply = serde_json::value::RawValue::from_string(
            min_ply.unwrap_or_else(|| depth.into()).to_string(),
        )?;
        let rows_sha256 = rows_sha256(&rows);
        let mover = if side(key) == "b" {
            Color::Black
        } else {
            Color::White
        };
        let mut moves = BTreeMap::new();
        let selected = self.selected(key)?;
        for (usi, value) in self.moves(key, &selected)? {
            let mv = selected.get(&usi).context("候補手がありません")?;
            let tree = mv.tree;
            let row = rows
                .iter()
                .find(|r| matches!(r.get("role"), "main" | "alt") && r.get("move") == usi);
            let tree_kind = tree.map(|_| String::from("unknown"));
            let raw_black = if tree.is_some() || !prefix {
                mv.raw.map(|v| score_for_black(mover, v))
            } else {
                row.map(Row::first_eval)
                    .transpose()?
                    .flatten()
                    .map(|v| score_for_black(mover, v))
            };
            let metadata = if let Some(row) = row {
                let mut fields = MasterMove::from_row(row, mover)?;
                if let Some(kind) = tree_kind {
                    fields.value_kind = kind;
                }
                Metadata::Master(Box::new(fields))
            } else if let Some(value_kind) = tree_kind {
                Metadata::Tree { value_kind }
            } else {
                Metadata::RootPath {}
            };
            let origin = if prefix {
                "root_path"
            } else if tree.is_some() {
                "tree"
            } else {
                "master"
            };
            moves.insert(
                usi,
                Candidate {
                    line_rank: None,
                    origin,
                    tree,
                    value_black: value.map(|v| score_for_black(mover, v)),
                    raw_black,
                    metadata,
                },
            );
        }
        Ok(Position {
            ply,
            rows_sha256,
            moves,
        })
    }
}

struct Selection {
    // 同じ出口に別の手順で到達できるため、局面の最小手数と出口の手順を別々に保持する。
    depths: BTreeMap<String, u64>,
    prefix: BTreeSet<String>,
    ranks: BTreeMap<String, BTreeMap<String, usize>>,
    exits: Vec<Exit>,
}
impl Selection {
    fn collect(tree: &kif_tree::Tree) -> Result<Self> {
        let mut result = Self {
            depths: BTreeMap::new(),
            prefix: BTreeSet::new(),
            ranks: BTreeMap::new(),
            exits: Vec::new(),
        };
        let mut pos = position_from_sfen(SFEN_HIRATE)?;
        for (i, played) in tree.prefix.iter().enumerate() {
            let key = strip_ply(&pos.to_sfen()).to_owned();
            result.ranks.entry(key.clone()).or_default().insert(played.mv.to_usi(), 0);
            result.prefix.insert(key.clone());
            result.depths.insert(key.clone(), i as u64);
            if i + 1 == tree.prefix.len()
                && let Some(reason) = tree.root_reason
            {
                result.add_exit(key, played, &[], reason);
            }
            let check = pos.gives_check(played.mv);
            pos.do_move(played.mv, check);
        }
        result.depths.insert(strip_ply(&pos.to_sfen()).into(), 0);
        let mut path = Vec::new();
        let mut frames = vec![(tree.children.iter().enumerate(), None)];
        while let Some((children, _)) = frames.last_mut() {
            if let Some((rank, &id)) = children.next() {
                let node = tree.nodes.get(id).context("木のノードがありません")?;
                let played = &node.played;
                let key = strip_ply(&pos.to_sfen()).to_owned();
                result.ranks.entry(key.clone()).or_default().insert(played.mv.to_usi(), rank);
                path.push(played.mv.to_usi());
                if let Some(reason) = node.exit {
                    result.add_exit(key, played, &path, reason);
                }
                let check = pos.gives_check(played.mv);
                pos.do_move(played.mv, check);
                let depth = path.len() as u64;
                result
                    .depths
                    .entry(strip_ply(&pos.to_sfen()).into())
                    .and_modify(|d| *d = depth.min(*d))
                    .or_insert(depth);
                frames.push((node.children.iter().enumerate(), Some(played.mv)));
            } else {
                if let Some((_, Some(mv))) = frames.pop() {
                    path.pop();
                    pos.undo_move(mv);
                }
            }
        }
        result.exits.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }
    fn add_exit(
        &mut self,
        key: String,
        played: &kif_tree::Played,
        path: &[String],
        reason: ExitReason,
    ) {
        self.exits.push(Exit {
            mover: side(&key).into(),
            key,
            usi: played.mv.to_usi(),
            path: path.to_vec(),
            value_black: played.value_black,
            value_kind: String::new(),
            reason,
        });
    }
}

pub(super) fn run(args: SliceArgs) -> Result<()> {
    run_to(&args, &chrono::Utc::now().to_rfc3339(), &mut std::io::stdout().lock())
}

fn run_to(args: &SliceArgs, written_at: &str, stdout: &mut impl Write) -> Result<()> {
    let mut stage = std::time::Instant::now();
    let mut timing = |name: &str| {
        eprintln!("slice timing: {name}={:.3}s", stage.elapsed().as_secs_f64());
        stage = std::time::Instant::now();
    };
    let outputs = std::slice::from_ref(&args.out);
    let mut inputs = vec![args.master.clone()];
    inputs.extend(schema::paths(&args.schema));
    let trees = line_db::discover(&args.tree_out, &mut inputs)?;
    files::guard(outputs, &inputs, args.force)?;
    let path = args.schema.join("conditions.tsv");
    let conditions_text = std::fs::read_to_string(&path)
        .with_context(|| format!("読めません: {}", path.display()))?;
    let conditions_sha256 = format!("{:x}", Sha256::digest(&conditions_text));
    let schema = Schema::with_conditions(&args.schema, &conditions_text)?;
    let (mut index, sha256) = MasterIndex::open_hashed(&args.master, &schema)?;
    timing("index");
    let mut options = AssemblyOptions {
        slice: true,
        ..Default::default()
    };
    let (raw, root_key, used) = line_db::assemble(&args.moves, &mut index, trees, &mut options)?;
    let trees = TreeSources::load(used, &args.tree_out, options.hashes)?;
    let selected = index_selected(&raw, &trees)?;
    timing("assemble");
    let temp = tempfile::tempdir()?;
    let draw = Draw {
        black: args.draw_value_black,
        white: args.draw_value_white,
    };
    let path = line_db::propagate(
        raw,
        temp.path(),
        DrawValues {
            black: draw.black,
            white: draw.white,
        },
    )?;
    let mut db = Database {
        selected,
        propagated: Book::open_on_the_fly(&path, true)?,
    };
    timing("propagate");
    let own = args.own.color();
    let tree = kif_tree::walk(
        &args.moves,
        own,
        args.exit_at_least,
        args.include_unexpanded_replies,
        |key| {
            let selected = db.selected(key)?;
            Ok(db.moves(key, &selected)?.into_iter().collect())
        },
    )?;
    tree.check_limits(args.max_nodes)?;
    let node_count = tree.node_count();
    let Selection {
        depths,
        prefix,
        ranks,
        mut exits,
    } = Selection::collect(&tree)?;
    drop(tree);
    timing("walk");
    let rules = Rules {
        own: if own == Color::Black { "b" } else { "w" },
        exit_at_least: args.exit_at_least,
        include_unexpanded_replies: args.include_unexpanded_replies,
        max_nodes: args.max_nodes,
    };
    let mut positions = BTreeMap::new();
    let mut sources = BTreeSet::new();
    let mut conditions = BTreeSet::new();
    let mut n_moves = 0;
    for (key, depth) in depths {
        let mut position = db.position(&key, depth, prefix.contains(&key), &mut index)?;
        if let Some(edges) = ranks.get(&key) {
            for (usi, rank) in edges {
                position.moves.get_mut(usi).context("木の指し手がありません")?.line_rank =
                    Some(*rank);
            }
        }
        for mv in position.moves.values() {
            if let Metadata::Master(row) = &mv.metadata {
                sources.insert(row.source.clone());
                conditions.insert(row.cond.clone());
            }
        }
        n_moves += position.moves.len();
        positions.insert(key, position);
    }
    fill_tree_kinds(&trees, &mut positions, &prefix, &mut inputs)?;
    for exit in &mut exits {
        exit.value_kind = positions
            .get(&exit.key)
            .and_then(|p| p.moves.get(&exit.usi))
            .context("出口の手がありません")?
            .metadata
            .value_kind()
            .to_owned();
    }
    let selected = db.selected(&root_key)?;
    let root_values = db.moves(&root_key, &selected)?;
    timing("metadata");
    let root_side = if side(&root_key) == "b" {
        Color::Black
    } else {
        Color::White
    };
    let header = Header {
        master: Master {
            name: &args.master_name,
            sha256,
        },
        trees: trees.files,
        conditions_sha256,
        draw,
        start_sfen: SFEN_HIRATE,
        root_moves: args.moves.split_whitespace().collect(),
        root_key,
        rules,
        written_at,
    };
    let slice = Slice {
        content_sha256: "0".repeat(64),
        format: "rshogi-book-slice",
        version: 1,
        header,
        sources: schema.sources.into_iter().filter(|(k, _)| sources.contains(k)).collect(),
        conditions: schema
            .condition_details
            .into_iter()
            .filter(|(k, _)| conditions.contains(k))
            .collect(),
        positions,
        exits,
        errors: options.errors,
    };
    let mut bytes = serde_json::to_vec_pretty(&slice)?;
    bytes.push(b'\n');
    let len = bytes.len();
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let offset = b"{\n  \"content_sha256\": \"".len();
    bytes[offset..offset + 64].copy_from_slice(hash.as_bytes());
    let parent = args
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&bytes)?;
    staged.flush()?;
    files::guard(outputs, &inputs, args.force)?;
    if args.force {
        staged.persist(&args.out)?;
    } else {
        staged.persist_noclobber(&args.out)?;
    }
    timing("serialize");
    writeln!(
        stdout,
        "ノード数 (初期局面を含む)\t{node_count}\n局面数\t{}\n手の数\t{n_moves}\n出口の数\t{}\n指せない手の数\t{}\n使った木の数\t{}\nバイト数\t{len}",
        slice.positions.len(),
        slice.exits.len(),
        slice.errors.len(),
        slice.header.trees.len()
    )?;
    for (usi, value) in root_values {
        let value = value
            .map(|v| score_for_black(root_side, v).to_string())
            .unwrap_or_else(|| "null".into());
        writeln!(stdout, "根\t{usi}\t{value}")?;
    }
    writeln!(stdout, "content_sha256\t{hash}")?;
    Ok(())
}

#[cfg(test)]
mod tests;
