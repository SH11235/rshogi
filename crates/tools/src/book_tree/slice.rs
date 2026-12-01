//! 注目する線と、その局面で比較できる候補手を JSON に書き出す。
use super::{
    export::files,
    kif_tree::{self, ExitReason, Own},
    line_db::{self, AssemblyOptions, InvalidMove, Positions},
    master_index::MasterIndex,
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
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use rshogi_book::Book;
use rshogi_core::{position::SFEN_HIRATE, types::Color};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Target {
    Web,
    Desktop,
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
    #[arg(long, default_value_t=-70, allow_negative_numbers=true)]
    draw_value_black: i32,
    #[arg(long, default_value_t = 70, allow_negative_numbers = true)]
    draw_value_white: i32,
    /// 出力上限の組み合わせ
    #[arg(long, default_value = "web")]
    target: Target,
    #[arg(long)]
    max_positions: Option<usize>,
    #[arg(long)]
    max_exits: Option<usize>,
    #[arg(long)]
    max_bytes: Option<usize>,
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
    max_positions: usize,
    max_exits: usize,
    max_bytes: usize,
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
    kinds: BTreeMap<(usize, String, String), String>,
}

impl TreeSources {
    fn load(
        dirs: Vec<PathBuf>,
        roots: &[PathBuf],
        inputs: &mut Vec<PathBuf>,
        mut hashes: BTreeMap<PathBuf, String>,
        raw: &Positions,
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
        let mut kinds = BTreeMap::new();
        for (id, (root, path, dir)) in paths.into_iter().enumerate() {
            files.push(TreeFile {
                id,
                path,
                root,
                tree_db_sha256: hashes.remove(&dir).context("木のハッシュがありません")?,
            });
            let table = dir.join(NODE_MOVES);
            inputs.push(table.clone());
            match std::fs::read_to_string(&table) {
                Ok(text) => {
                    let mut known = BTreeSet::new();
                    for path in register::reading_files(&dir)? {
                        let reader = BufReader::new(File::open(&path)?);
                        inputs.push(path);
                        for line in reader.lines() {
                            let reading: line_db::TreeRoot = serde_json::from_str(&line?)?;
                            known.insert(strip_ply(&reading.key).to_owned());
                        }
                    }
                    for (key, node) in
                        register::parse_selected_node_moves(&text, id, Some(&known), |key, usi| {
                            raw.get(key)
                                .and_then(|p| p.moves.get(usi))
                                .and_then(|m| m.tree.as_ref())
                                .is_some_and(|(_, source)| source == &dir)
                        })?
                    {
                        for mv in node.moves {
                            kinds.insert((id, key.clone(), mv.mv), mv.value_kind);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            ids.insert(dir, id);
        }
        Ok(Self { files, ids, kinds })
    }
}

struct Database<'a> {
    raw: &'a Positions,
    propagated: Book,
    trees: &'a TreeSources,
}

impl Database<'_> {
    fn moves(&self, key: &str) -> Result<BTreeMap<String, Option<i32>>> {
        let Some(position) = self.raw.get(key) else {
            return Ok(BTreeMap::new());
        };
        let values: BTreeMap<_, _> = self
            .propagated
            .entry_moves(key)?
            .into_iter()
            .map(|mv| (mv.move_usi, mv.value))
            .collect();
        position
            .moves
            .iter()
            .map(|(usi, mv)| {
                let value = if mv.known {
                    Some(
                        *values
                            .get(usi)
                            .with_context(|| format!("伝播後の手がありません: {key} {usi}"))?,
                    )
                } else {
                    None
                };
                Ok((usi.clone(), value))
            })
            .collect()
    }

    fn position(
        &self,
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
        let mut lines: Vec<_> = rows.iter().map(Row::tsv).collect();
        lines.sort();
        let rows_sha256 =
            (!lines.is_empty()).then(|| format!("{:x}", Sha256::digest(lines.join("\n"))));
        let mover = if side(key) == "b" {
            Color::Black
        } else {
            Color::White
        };
        let mut moves = BTreeMap::new();
        for (usi, value) in self.moves(key)? {
            let selected = &self.raw[key].moves[&usi];
            let tree = selected.tree.as_ref().map(|(_, dir)| self.trees.ids[dir]);
            let row = rows
                .iter()
                .find(|r| matches!(r.get("role"), "main" | "alt") && r.get("move") == usi);
            let tree_kind = tree.map(|id| {
                self.trees
                    .kinds
                    .get(&(id, key.into(), usi.clone()))
                    .cloned()
                    .unwrap_or_else(|| "unknown".into())
            });
            let raw_black = if tree.is_some() || !prefix {
                selected.known.then(|| score_for_black(mover, selected.mv.value))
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
                    origin,
                    tree: tree.filter(|_| !prefix),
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
    exits: Vec<Exit>,
}
impl Selection {
    fn collect(tree: &kif_tree::Tree, filtered: bool) -> Result<Self> {
        let mut result = Self {
            depths: BTreeMap::new(),
            prefix: BTreeSet::new(),
            exits: Vec::new(),
        };
        if filtered && tree.children.is_empty() && tree.root_reason.is_none() {
            return Ok(result);
        }
        let mut pos = position_from_sfen(SFEN_HIRATE)?;
        for (i, played) in tree.prefix.iter().enumerate() {
            let key = strip_ply(&pos.to_sfen()).to_owned();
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
        let mut frames = vec![(tree.children.iter(), None)];
        while let Some((children, _)) = frames.last_mut() {
            if let Some(&id) = children.next() {
                let node = &tree.nodes[id];
                let played = &node.played;
                path.push(played.mv.to_usi());
                if let Some(reason) = node.exit {
                    result.add_exit(strip_ply(&pos.to_sfen()).into(), played, &path, reason);
                }
                let check = pos.gives_check(played.mv);
                pos.do_move(played.mv, check);
                let depth = path.len() as u64;
                result
                    .depths
                    .entry(strip_ply(&pos.to_sfen()).into())
                    .and_modify(|d| *d = depth.min(*d))
                    .or_insert(depth);
                frames.push((node.children.iter(), Some(played.mv)));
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

fn limit(label: &str, actual: usize, max: usize) -> Result<()> {
    ensure!(actual <= max, "{label} {actual} (上限 {max})");
    Ok(())
}

pub(super) fn run(args: SliceArgs) -> Result<()> {
    run_to(&args, &chrono::Utc::now().to_rfc3339(), &mut std::io::stdout().lock())
}

fn run_to(args: &SliceArgs, written_at: &str, stdout: &mut impl Write) -> Result<()> {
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
    let mut options = AssemblyOptions {
        slice: true,
        ..Default::default()
    };
    let (raw, root_key, used) = line_db::assemble(&args.moves, &mut index, trees, &mut options)?;
    let trees = TreeSources::load(used, &args.tree_out, &mut inputs, options.hashes, &raw)?;
    let temp = tempfile::tempdir()?;
    let draw = Draw {
        black: args.draw_value_black,
        white: args.draw_value_white,
    };
    let path = line_db::propagate(
        &raw,
        temp.path(),
        DrawValues {
            black: draw.black,
            white: draw.white,
        },
    )?;
    let db = Database {
        raw: &raw,
        propagated: Book::open_on_the_fly(&path, true)?,
        trees: &trees,
    };
    let own = args.own.color();
    let tree = kif_tree::walk(
        &args.moves,
        own,
        args.exit_at_least,
        args.include_unexpanded_replies,
        |key| Ok(db.moves(key)?.into_iter().collect()),
    )?;
    let Selection {
        depths,
        prefix,
        mut exits,
    } = Selection::collect(&tree, args.exit_at_least.is_some())?;
    let (p, e, b) = match args.target {
        Target::Web => (20_000, 5_000, 32 << 20),
        Target::Desktop => (100_000, 20_000, 128 << 20),
    };
    let rules = Rules {
        own: if own == Color::Black { "b" } else { "w" },
        exit_at_least: args.exit_at_least,
        include_unexpanded_replies: args.include_unexpanded_replies,
        max_positions: args.max_positions.unwrap_or(p),
        max_exits: args.max_exits.unwrap_or(e),
        max_bytes: args.max_bytes.unwrap_or(b),
    };
    limit("局面数", depths.len(), rules.max_positions)?;
    limit("出口の数", exits.len(), rules.max_exits)?;
    let mut positions = BTreeMap::new();
    let mut sources = BTreeSet::new();
    let mut conditions = BTreeSet::new();
    let mut n_moves = 0;
    for (key, depth) in depths {
        let position = db.position(&key, depth, prefix.contains(&key), &mut index)?;
        for mv in position.moves.values() {
            if let Metadata::Master(row) = &mv.metadata {
                sources.insert(row.source.clone());
                conditions.insert(row.cond.clone());
            }
        }
        n_moves += position.moves.len();
        positions.insert(key, position);
    }
    for exit in &mut exits {
        exit.value_kind = positions[&exit.key].moves[&exit.usi].metadata.value_kind().to_owned();
    }
    let root_values = db.moves(&root_key)?;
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
    limit("バイト数", len, slice.header.rules.max_bytes)?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let offset = b"{\n  \"content_sha256\": \"".len();
    bytes[offset..offset + 64].copy_from_slice(hash.as_bytes());
    files::write(outputs, &inputs, args.force, &[bytes])?;
    writeln!(
        stdout,
        "局面数\t{}\n手の数\t{n_moves}\n出口の数\t{}\n指せない手の数\t{}\n使った木の数\t{}\nバイト数\t{len}",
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
