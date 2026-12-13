//! 定跡の展開ループ。
//!
//! - `frontier`: book と開始局面から、次に掘る末端局面を列挙する
//! - `expand`: 末端局面を MultiPV 探索し、局面と候補手を book に追加する
//! - `run`: `frontier` → `expand` → 逆伝播 (`tools::book_backprop`) を周回する
//! - `master export`: 元データから定跡・プリセット・注釈を書き出す
//! - `master diff`: 2 つの定跡の局面と手を比較する
//! - `master audit`: 定跡の元データの読みの値を逆伝播し、main を点検する
//! - `master rejoin`: 相手の定跡に無い手で定跡に戻ると値が下がる所を一覧にする
//! - `master cycles`: 相手の合法手で定跡に戻る千日手の循環を塞ぐ手を出す
//! - `self-check`: この機械で指し手生成と局面の更新が動くかを短く確かめる

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as FmtWrite;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use rshogi_book::flip_usi_move;
use rshogi_core::movegen::{MoveList, generate_legal, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_core::types::Color;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tools::book_backprop::{BackpropOptions, DrawValues, MergeMode, backprop_file_with};
use tools::book_db::{
    BookDb, BookMove, PositionEntry, apply_usi_move, canonical_key, child_position_after_move,
    parse_position_line, position_from_sfen, strip_ply,
};
use tools::common::io::write_atomic;
use tools::king_zone::{ENTERED_TIER, classify};
use tools::progress::MultiFileProgress;
use tools::selfplay::{EngineConfig, EngineProcess};

// 元データの行・局面を文字列で大量に持って捨てるので、確保と解放の速いアロケータを使う。
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const MATE_CAP: i32 = 30_000;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Parser, Debug)]
#[command(about = "定跡の末端局面を列挙し、MultiPV 探索で展開して逆伝播を周回する")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// book と開始局面から、次に掘る末端局面を列挙する
    Frontier(FrontierArgs),
    /// 末端局面を MultiPV 探索し、局面と候補手を book に追加する
    Expand(ExpandArgs),
    /// frontier → expand → 逆伝播 を周回する
    Run(RunArgs),
    /// 独立した木を共有キューで読み、定跡の元データへの登録材料を作る
    Tree(tools::book_tree::TreeArgs),
    /// 定跡の元データの表を点検する
    Master(tools::book_tree::MasterArgs),
    /// 大きい定跡の木の形を借り、出口を自分の読みで値付けして元データに登録する
    Borrow(tools::book_tree::BorrowArgs),
    /// この機械で指し手生成と局面の更新が動くかを短く確かめる
    SelfCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SideArg {
    Black,
    White,
    Both,
}

#[derive(Args, Debug, Clone)]
struct FrontierOpts {
    /// 開始局面 (1 行 1 局面、`sfen ...` または `startpos moves ...`)
    #[arg(long)]
    roots: PathBuf,
    /// 採掘側。both は black 用と white 用を両方辿って和集合を取る
    #[arg(long, value_enum, default_value_t = SideArg::Both)]
    side: SideArg,
    /// 相手側局面で `value >= best - window` の手を辿る
    #[arg(long, default_value_t = 100)]
    window: i32,
    /// 相手側局面で count >= N の手も value に関係なく辿る。0 で無効
    #[arg(long, default_value_t = 0)]
    opp_min_count: u64,
    /// 採掘側局面で `value >= best - own_eps` の手を辿る
    #[arg(long, default_value_t = 0)]
    own_eps: i32,
    /// 局面の ply 上限
    #[arg(long, default_value_t = 260)]
    max_ply: u32,
    /// roots からの辿り手数の上限
    #[arg(long)]
    max_depth: Option<u32>,
    /// 出力件数上限 (roots からの手数昇順 → key 昇順で打ち切る)
    #[arg(long)]
    max_leaves: Option<usize>,
}

#[derive(Args, Debug)]
struct FrontierArgs {
    #[arg(long)]
    book: PathBuf,
    #[command(flatten)]
    opts: FrontierOpts,
    /// 末端局面リスト (`sfen <sfen>` を 1 行 1 局面)。入玉末端は `<out>.entered` にも出す
    #[arg(long)]
    out: PathBuf,
    #[arg(long)]
    report: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
struct EngineOpts {
    #[arg(long)]
    engine: PathBuf,
    #[arg(long = "engine-option", num_args = 1)]
    engine_options: Vec<String>,
    #[arg(long, default_value = "nodes 100000")]
    go: String,
    #[arg(long, default_value_t = 1)]
    parallel: usize,
    /// 初回 MultiPV 数
    #[arg(long, default_value_t = 4)]
    multipv: usize,
    /// 1 位と K 位の差がこの値以内なら K を増やして再探索する。0 で無効
    #[arg(long, default_value_t = 100)]
    multipv_delta: i32,
    /// MultiPV 数の上限 (合法手数も上限)
    #[arg(long, default_value_t = 16)]
    multipv_max: usize,
    /// 追加した局面から最善手を N 手辿った局面も展開する
    #[arg(long, default_value_t = 0)]
    extend_ply: u32,
}

#[derive(Args, Debug)]
struct ExpandArgs {
    #[arg(long)]
    book: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// frontier の出力
    #[arg(long)]
    leaves: PathBuf,
    #[command(flatten)]
    engine: EngineOpts,
    #[arg(long)]
    journal: PathBuf,
    #[arg(long, default_value_t = false)]
    resume: bool,
    #[arg(long)]
    report: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct RunArgs {
    #[arg(long)]
    book: PathBuf,
    /// 最終周の book の書き出し先
    #[arg(long)]
    out: PathBuf,
    #[command(flatten)]
    frontier: FrontierOpts,
    #[command(flatten)]
    engine: EngineOpts,
    #[arg(long, default_value_t = 1)]
    iterations: usize,
    /// 累計追加局面数の上限
    #[arg(long)]
    max_new_positions: Option<usize>,
    #[arg(long, value_enum, default_value_t = MergeMode::Replace)]
    merge: MergeMode,
    /// 各周の成果物を `iter-XXX/` に保存するディレクトリ
    #[arg(long)]
    work_dir: PathBuf,
    /// `--work-dir` の完了済みの周の続きから再開する
    #[arg(long, default_value_t = false)]
    resume: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Frontier(args) => cmd_frontier(&args),
        Command::Expand(args) => cmd_expand(&args),
        Command::Run(args) => cmd_run(&args),
        Command::Tree(args) => tools::book_tree::run(args),
        Command::Master(args) => tools::book_tree::run_master(args),
        Command::Borrow(args) => tools::book_tree::run_borrow(args),
        Command::SelfCheck => cmd_self_check(),
    }
}

/// 平手から 4 手の全合法手 (不成を含む) の数。YaneuraOu の perft の表と同じ値。
const SELF_CHECK_PERFT: [u64; 4] = [30, 900, 25_470, 719_731];

/// 配る前の機械で、その CPU に無い命令で build した book_mine を見分けるため、読みで使う
/// 指し手生成と局面の更新を実際に動かす。
fn cmd_self_check() -> Result<()> {
    let mut pos = Position::new();
    pos.set_hirate();
    let start = pos.to_sfen();
    for (i, &expected) in SELF_CHECK_PERFT.iter().enumerate() {
        let depth = i as u32 + 1;
        let nodes = perft_all(&mut pos, depth);
        if nodes != expected {
            bail!("平手の {depth} 手の合法手の数が {nodes} で、{expected} と合いません");
        }
    }
    if pos.to_sfen() != start {
        bail!("手を戻した後の局面が平手に戻りません");
    }
    println!("ok");
    Ok(())
}

fn perft_all(pos: &mut Position, depth: u32) -> u64 {
    let mut list = MoveList::new();
    generate_legal_all(pos, &mut list);
    if depth <= 1 {
        return list.len() as u64;
    }
    let mut nodes = 0;
    for &mv in list.iter() {
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        nodes += perft_all(pos, depth - 1);
        pos.undo_move(mv);
    }
    nodes
}

// ---------------------------------------------------------------------------
// 共通
// ---------------------------------------------------------------------------

fn validate_frontier_opts(opts: &FrontierOpts) -> Result<()> {
    if opts.window < 0 {
        bail!("--window は 0 以上を指定してください");
    }
    if opts.own_eps < 0 {
        bail!("--own-eps は 0 以上を指定してください");
    }
    Ok(())
}

fn validate_engine_opts(opts: &EngineOpts) -> Result<()> {
    let mut names = HashSet::new();
    for option in &opts.engine_options {
        let key = engine_option_key(option);
        if !names.insert(key.to_ascii_lowercase()) {
            bail!("--engine-option のオプション名が重複しています: {key}");
        }
    }
    if opts.parallel == 0 {
        bail!("--parallel は 1 以上を指定してください");
    }
    if opts.multipv == 0 {
        bail!("--multipv は 1 以上を指定してください");
    }
    if opts.multipv_max < opts.multipv {
        bail!("--multipv-max は --multipv 以上を指定してください");
    }
    if opts.multipv_delta < 0 {
        bail!("--multipv-delta は 0 以上を指定してください");
    }
    Ok(())
}

/// 全ペアで正準パスの一致を拒否する。どの組が衝突しても入力か出力を破壊するため。
fn reject_path_collisions(paths: &[(&str, &Path)]) -> Result<()> {
    for (i, (a_name, a)) in paths.iter().enumerate() {
        for (b_name, b) in &paths[i + 1..] {
            let a_canon = canonicalize_output_collision_path(a)
                .with_context(|| format!("{a_name} の正準化に失敗しました: {}", a.display()))?;
            let b_canon = canonicalize_output_collision_path(b)
                .with_context(|| format!("{b_name} の正準化に失敗しました: {}", b.display()))?;
            if a_canon == b_canon {
                bail!("{a_name} と {b_name} が同じファイルを指しています: {}", a_canon.display());
            }
        }
    }
    Ok(())
}

fn canonicalize_output_collision_path(path: &Path) -> Result<PathBuf> {
    let resolved = match std::fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent =
                path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let parent = canonicalize_output_collision_path(parent)?;
            let file_name = path
                .file_name()
                .ok_or_else(|| anyhow!("ファイル名がありません: {}", path.display()))?;
            Ok(parent.join(file_name))
        }
        Err(err) => Err(err).with_context(|| format!("正準化できません: {}", path.display())),
    }?;
    #[cfg(windows)]
    let resolved = PathBuf::from(resolved.as_os_str().to_string_lossy().to_lowercase());
    Ok(resolved)
}

fn read_book_checked(path: &Path) -> Result<BookDb> {
    rshogi_book::Book::from_path(path, true)
        .with_context(|| format!("定跡を rshogi-book で読めません: {}", path.display()))?;
    BookDb::read(path)
}

/// 内部成果物は通常ファイル・ディレクトリだけを許し、リンク先への書き込みを防ぐ。
fn reject_internal_links(path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    if metadata.file_type().is_symlink() {
        bail!("内部成果物への symlink / junction は使用できません: {}", path.display());
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            reject_internal_links(&entry?.path())?;
        }
    }
    Ok(())
}

/// work-dir の journal と各周の名前空間は内部成果物専用とする。
fn reject_internal_artifact(name: &str, path: &Path, work_dir: &Path) -> Result<()> {
    let path = canonicalize_output_collision_path(path)?;
    let work_dir = canonicalize_output_collision_path(work_dir)?;
    if work_dir.is_dir() {
        for entry in std::fs::read_dir(&work_dir)? {
            let entry = entry?;
            let file_name = entry.file_name();
            let name_text = file_name.to_string_lossy();
            #[cfg(windows)]
            let name_text = name_text.to_lowercase();
            if name_text == "journal.jsonl" || name_text.starts_with("iter-") {
                reject_internal_links(&entry.path())?;
                let artifact = canonicalize_output_collision_path(&entry.path())?;
                if path.starts_with(&artifact) {
                    bail!("{name} は --work-dir の内部成果物と衝突します: {}", path.display());
                }
            }
        }
    }
    if let Ok(relative) = path.strip_prefix(&work_dir) {
        let first = relative.components().next().map(|c| c.as_os_str().to_string_lossy());
        if first.is_none() || first.is_some_and(|s| s == "journal.jsonl" || s.starts_with("iter-"))
        {
            bail!("{name} は --work-dir の内部成果物と衝突します: {}", path.display());
        }
    }
    Ok(())
}

/// 1 行 1 局面のファイルを読む。空行と `#` 行は無視する。
fn read_position_list(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path).with_context(|| format!("開けません: {}", path.display()))?;
    let mut positions = Vec::new();
    for (line_no, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let sfen = parse_position_line(line)
            .with_context(|| format!("局面行が不正です: {}:{}", path.display(), line_no + 1))?;
        positions.push(sfen);
    }
    Ok(positions)
}

fn side_to_move(sfen: &str) -> Result<Color> {
    match sfen.split_whitespace().nth(1) {
        Some("b") => Ok(Color::Black),
        Some("w") => Ok(Color::White),
        _ => bail!("SFEN の手番が不正です: {sfen}"),
    }
}

fn legal_move_count(pos: &Position) -> usize {
    let mut list = MoveList::new();
    generate_legal(pos, &mut list);
    list.len()
}

fn mate_to_cp(mate: i32) -> i32 {
    let ply = mate.saturating_abs().min(MATE_CAP);
    if mate >= 0 {
        MATE_CAP - ply
    } else {
        -MATE_CAP + ply
    }
}

// ---------------------------------------------------------------------------
// frontier
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeafKind {
    /// 辿った手の先が book 外。
    OutOfBook,
    /// book 内だが全候補手が `value=0 depth=0` (未探索局面)。
    Unexplored,
}

#[derive(Debug, Clone)]
struct Leaf {
    sfen: String,
    depth: u32,
    kind: LeafKind,
    /// どちらかの玉が敵陣 3 段内にある。
    entered: bool,
}

#[derive(Debug, Default)]
struct FrontierStats {
    visited_nodes: usize,
    illegal_moves: BTreeSet<(String, String)>,
    pruned_ply: usize,
    pruned_depth: usize,
    leaves_before_limit: usize,
    /// `--max-leaves` 適用前の未探索局面 (全候補手 `value=0 depth=0`) の末端数。
    unexplored_before_limit: usize,
}

#[derive(Debug)]
struct FrontierResult {
    leaves: Vec<Leaf>,
    stats: FrontierStats,
}

fn compute_frontier(
    book: &BookDb,
    roots: &[String],
    opts: &FrontierOpts,
) -> Result<FrontierResult> {
    compute_frontier_excluding(book, roots, opts, &BTreeSet::new())
}

fn compute_frontier_excluding(
    book: &BookDb,
    roots: &[String],
    opts: &FrontierOpts,
    terminals: &BTreeSet<String>,
) -> Result<FrontierResult> {
    let sides: &[Color] = match opts.side {
        SideArg::Black => &[Color::Black],
        SideArg::White => &[Color::White],
        SideArg::Both => &[Color::Black, Color::White],
    };
    let mut leaves = BTreeMap::<String, Leaf>::new();
    let mut stats = FrontierStats::default();
    for &side in sides {
        traverse_side(book, roots, side, opts, terminals, &mut leaves, &mut stats)?;
    }
    for (sfen, move_usi) in &stats.illegal_moves {
        eprintln!("警告: 非合法な book 手を飛ばします: sfen={sfen} move={move_usi}");
    }
    let mut list: Vec<Leaf> = leaves.into_values().collect();
    list.sort_by(|a, b| {
        a.depth.cmp(&b.depth).then_with(|| strip_ply(&a.sfen).cmp(strip_ply(&b.sfen)))
    });
    stats.leaves_before_limit = list.len();
    stats.unexplored_before_limit = list.iter().filter(|l| l.kind == LeafKind::Unexplored).count();
    if let Some(max) = opts.max_leaves {
        list.truncate(max);
    }
    Ok(FrontierResult {
        leaves: list,
        stats,
    })
}

/// 採掘側 `side` の視点で roots から BFS し、末端を `leaves` (正準 key → 末端) に加える。
fn traverse_side(
    book: &BookDb,
    roots: &[String],
    side: Color,
    opts: &FrontierOpts,
    terminals: &BTreeSet<String>,
    leaves: &mut BTreeMap<String, Leaf>,
    stats: &mut FrontierStats,
) -> Result<()> {
    let mut visited = HashMap::<(String, bool), i32>::new();
    let mut queue = VecDeque::<(String, u32)>::new();
    for root in roots {
        if visit_at_smaller_ply(&mut visited, root, side)? {
            queue.push_back((root.clone(), 0));
        }
    }

    while let Some((sfen, depth)) = queue.pop_front() {
        if terminals.contains(strip_ply(&sfen)) {
            continue;
        }
        let Some(hit) = book.find(&sfen) else {
            add_leaf(leaves, &sfen, depth, LeafKind::OutOfBook)?;
            continue;
        };
        let entry = &book.entries[&hit.key];
        if entry.is_unexplored() {
            add_leaf(leaves, &sfen, depth, LeafKind::Unexplored)?;
            continue;
        }

        // 合法手だけで best を決める。非合法手 (book の破損) が best を押さえて
        // 合法な手を辿れなくなるのを防ぐ。
        let mut candidates = Vec::<(String, &BookMove, Position)>::new();
        for book_move in &entry.moves {
            let Some(move_usi) = book_move.move_usi.as_deref() else {
                continue;
            };
            // 反転 key でヒットした局面の手は反転座標系なので、実局面の座標へ戻す。
            let actual = if hit.flipped {
                flip_usi_move(move_usi)
            } else {
                Some(move_usi.to_string())
            };
            match actual.and_then(|m| child_position_after_move(&sfen, &m).ok().map(|c| (m, c))) {
                Some((actual, child)) => candidates.push((actual, book_move, child)),
                None => {
                    stats.illegal_moves.insert((sfen.clone(), move_usi.to_string()));
                }
            }
        }
        let Some(best) = candidates.iter().map(|(_, m, _)| m.value).max() else {
            continue;
        };
        stats.visited_nodes += 1;

        let own = side_to_move(&sfen)? == side;
        let mut selected = BTreeMap::<String, Position>::new();
        for (actual, book_move, child) in candidates {
            if should_follow(book_move, best, own, opts) {
                selected.entry(actual).or_insert(child);
            }
        }

        let next_depth = depth + 1;
        for child in selected.into_values() {
            if opts.max_depth.is_some_and(|max| next_depth > max) {
                stats.pruned_depth += 1;
                continue;
            }
            if i64::from(child.game_ply()) > i64::from(opts.max_ply) {
                stats.pruned_ply += 1;
                continue;
            }
            let child_sfen = child.to_sfen();
            if terminals.contains(strip_ply(&child_sfen))
                || !visit_at_smaller_ply(&mut visited, &child_sfen, side)?
            {
                continue;
            }
            if book.find(&child_sfen).is_some() {
                queue.push_back((child_sfen, next_depth));
            } else {
                add_leaf(leaves, &child_sfen, next_depth, LeafKind::OutOfBook)?;
            }
        }
    }
    Ok(())
}

/// BFS の深さ順を保ち、同じ役割でも残り ply 予算が増えた局面は再展開する。
fn visit_at_smaller_ply(
    visited: &mut HashMap<(String, bool), i32>,
    sfen: &str,
    side: Color,
) -> Result<bool> {
    let ply = position_from_sfen(sfen)?.game_ply();
    let key = (canonical_key(sfen), side_to_move(sfen)? == side);
    if visited.get(&key).is_some_and(|&min_ply| min_ply <= ply) {
        return Ok(false);
    }
    visited.insert(key, ply);
    Ok(true)
}

/// 候補手を辿るか。value は 0 でも通常の値として扱う (未探索判定は局面単位)。
fn should_follow(book_move: &BookMove, best: i32, own: bool, opts: &FrontierOpts) -> bool {
    if own {
        book_move.value >= best.saturating_sub(opts.own_eps)
    } else {
        book_move.value >= best.saturating_sub(opts.window)
            || (opts.opp_min_count > 0 && book_move.count >= opts.opp_min_count)
    }
}

fn add_leaf(
    leaves: &mut BTreeMap<String, Leaf>,
    sfen: &str,
    depth: u32,
    kind: LeafKind,
) -> Result<()> {
    let key = canonical_key(sfen);
    if let Some(existing) = leaves.get(&key)
        && (existing.depth, strip_ply(&existing.sfen)) <= (depth, strip_ply(sfen))
    {
        return Ok(());
    }
    let pos = position_from_sfen(sfen)?;
    leaves.insert(
        key,
        Leaf {
            sfen: sfen.to_string(),
            depth,
            kind,
            entered: classify(&pos) == ENTERED_TIER,
        },
    );
    Ok(())
}

fn entered_path(out: &Path) -> PathBuf {
    let mut path = out.as_os_str().to_os_string();
    path.push(".entered");
    PathBuf::from(path)
}

fn write_leaves(out: &Path, leaves: &[Leaf]) -> Result<()> {
    let mut all = String::new();
    let mut entered = String::new();
    for leaf in leaves {
        writeln!(all, "sfen {}", leaf.sfen)?;
        if leaf.entered {
            writeln!(entered, "sfen {}", leaf.sfen)?;
        }
    }
    write_atomic(out, &all).with_context(|| format!("書けません: {}", out.display()))?;
    let entered_out = entered_path(out);
    write_atomic(&entered_out, &entered)
        .with_context(|| format!("書けません: {}", entered_out.display()))
}

fn frontier_report(
    result: &FrontierResult,
    opts: &FrontierOpts,
    root_count: usize,
) -> Result<String> {
    let leaves = &result.leaves;
    let stats = &result.stats;
    let count_kind = |kind| leaves.iter().filter(|l| l.kind == kind).count();
    let mut out = String::new();
    writeln!(out, "# book_mine frontier report\n")?;
    writeln!(out, "## summary\n")?;
    writeln!(out, "| metric | value |")?;
    writeln!(out, "|---|---:|")?;
    writeln!(out, "| roots | {root_count} |")?;
    writeln!(out, "| side | {:?} |", opts.side)?;
    writeln!(out, "| window | {} |", opts.window)?;
    writeln!(out, "| own_eps | {} |", opts.own_eps)?;
    writeln!(out, "| opp_min_count | {} |", opts.opp_min_count)?;
    writeln!(out, "| visited book nodes | {} |", stats.visited_nodes)?;
    writeln!(out, "| leaves (before max-leaves) | {} |", stats.leaves_before_limit)?;
    writeln!(out, "| leaves | {} |", leaves.len())?;
    writeln!(out, "| out-of-book leaves | {} |", count_kind(LeafKind::OutOfBook))?;
    writeln!(out, "| unexplored book leaves | {} |", count_kind(LeafKind::Unexplored))?;
    writeln!(
        out,
        "| unexplored book nodes (before max-leaves) | {} |",
        stats.unexplored_before_limit
    )?;
    let entered = leaves.iter().filter(|l| l.entered).count();
    writeln!(out, "| entered-king leaves | {entered} |")?;
    writeln!(out, "| illegal book moves skipped | {} |", stats.illegal_moves.len())?;
    writeln!(out, "| pruned by max-ply | {} |", stats.pruned_ply)?;
    writeln!(out, "| pruned by max-depth | {} |", stats.pruned_depth)?;
    writeln!(out, "\n## depth distribution\n")?;
    writeln!(out, "| depth | leaves | entered |")?;
    writeln!(out, "|---:|---:|---:|")?;
    let mut by_depth = BTreeMap::<u32, (usize, usize)>::new();
    for leaf in leaves {
        let slot = by_depth.entry(leaf.depth).or_default();
        slot.0 += 1;
        slot.1 += usize::from(leaf.entered);
    }
    for (depth, (count, entered)) in by_depth {
        writeln!(out, "| {depth} | {count} | {entered} |")?;
    }
    Ok(out)
}

fn cmd_frontier(args: &FrontierArgs) -> Result<()> {
    validate_frontier_opts(&args.opts)?;
    let entered_out = entered_path(&args.out);
    let mut paths: Vec<(&str, &Path)> = vec![
        ("--book", args.book.as_path()),
        ("--roots", args.opts.roots.as_path()),
        ("--out", args.out.as_path()),
        ("<out>.entered", entered_out.as_path()),
    ];
    if let Some(report) = &args.report {
        paths.push(("--report", report.as_path()));
    }
    reject_path_collisions(&paths)?;

    let book = read_book_checked(&args.book)?;
    let roots = read_position_list(&args.opts.roots)?;
    let result = compute_frontier(&book, &roots, &args.opts)?;
    write_leaves(&args.out, &result.leaves)?;
    if let Some(report) = &args.report {
        write_atomic(report, &frontier_report(&result, &args.opts, roots.len())?)
            .with_context(|| format!("report を書けません: {}", report.display()))?;
    }
    eprintln!(
        "book_mine frontier: leaves={} (entered={}, before max-leaves={})",
        result.leaves.len(),
        result.leaves.iter().filter(|l| l.entered).count(),
        result.stats.leaves_before_limit
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// expand: 探索
// ---------------------------------------------------------------------------

/// MultiPV の 1 行。value は探索局面の手番側視点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PvLine {
    #[serde(rename = "move")]
    move_usi: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ponder: Option<String>,
    value: i32,
    depth: i32,
    /// score が mate 表記だった。
    #[serde(default)]
    mate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct JournalRecord {
    /// 探索局面の ply 抜き SFEN。
    key: String,
    /// 探索局面の SFEN (ply 付き)。
    sfen: String,
    go: String,
    multipv: String,
    engine_fingerprint: String,
    /// エンジンの bestmove。`go nodes` などで打ち切られた最終ブロックは MultiPV 行の深さが
    /// 揃わず、1 行目や value 最大の行が bestmove と一致しないことがあるため別に保持する。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bestmove: Option<String>,
    /// エンジンが `bestmove win` を返した (宣言勝ち可能局面)。
    #[serde(default)]
    declaration_win: bool,
    #[serde(default)]
    lines: Vec<PvLine>,
    /// 最後の探索の MultiPV 数。
    #[serde(default)]
    multipv_used: usize,
    /// MultiPV 数を増やして再探索した回数。
    #[serde(default)]
    extensions: u32,
    /// `go ... searchmoves <手>` で 1 手に限った探索の対象手 (未探索局面の既存手のラベル付け)。
    /// `None` は通常の MultiPV 探索。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    searchmove: Option<String>,
}

/// journal レコードの再利用 key。searchmoves 探索は局面 key と対象手の組。
fn journal_key(position_key: &str, searchmove: Option<&str>) -> String {
    match searchmove {
        Some(move_usi) => format!("{position_key} searchmoves {move_usi}"),
        None => position_key.to_string(),
    }
}

/// 探索設定。journal の再利用条件 (`go` / `multipv` / `engine_fingerprint`) を含む。
#[derive(Debug)]
struct SearchSettings {
    engine: PathBuf,
    engine_options: Vec<String>,
    go: String,
    multipv: usize,
    multipv_delta: i32,
    multipv_max: usize,
    multipv_spec: String,
    fingerprint: String,
}

impl SearchSettings {
    fn new(opts: &EngineOpts) -> Result<Self> {
        Ok(Self {
            engine: opts.engine.clone(),
            engine_options: opts.engine_options.clone(),
            go: opts.go.clone(),
            multipv: opts.multipv,
            multipv_delta: opts.multipv_delta,
            multipv_max: opts.multipv_max,
            multipv_spec: format!(
                "multipv={} delta={} max={}",
                opts.multipv, opts.multipv_delta, opts.multipv_max
            ),
            fingerprint: engine_fingerprint(&opts.engine, &opts.engine_options)?,
        })
    }

    /// MultiPV を 2 以上にする可能性があるか。
    fn requires_multipv(&self) -> bool {
        self.multipv > 1 || (self.multipv_delta > 0 && self.multipv_max > self.multipv)
    }

    fn matches(&self, rec: &JournalRecord) -> bool {
        rec.go == self.go
            && rec.multipv == self.multipv_spec
            && rec.engine_fingerprint == self.fingerprint
    }

    /// journal と同じ探索条件を、終端・収束キャッシュにも記録する。
    fn cache_fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        for part in [&self.go, &self.multipv_spec, &self.fingerprint] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }
}

fn engine_fingerprint(engine_path: &Path, engine_options: &[String]) -> Result<String> {
    tools::book_fingerprint::ensure_no_engine_options(engine_path)?;
    let engine_name =
        engine_path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let engine_bytes = std::fs::read(engine_path)
        .with_context(|| format!("engine binary を読めません: {}", engine_path.display()))?;
    let engine_sha256 = Sha256::digest(&engine_bytes);
    // SearchSettings はコマンド開始時に一度だけ作り、全 worker・周回で共有する。
    // 同じファイルを複数オプションが参照しても内容は一度だけ読む。
    let mut hashes = HashMap::new();
    let mut normalized_options = Vec::new();
    let mut has_model_option = false;
    for option in engine_options {
        let normalized = if let Some((key, value)) = option.split_once('=') {
            let path = Path::new(value.trim());
            let key_lower = key.trim().to_ascii_lowercase();
            let file_option = ["file", "dir", "path", "coeff"]
                .iter()
                .any(|suffix| key_lower.ends_with(suffix));
            has_model_option |= matches!(key_lower.as_str(), "evalfile" | "evaldir");
            if file_option && (path.is_file() || path.is_dir()) {
                format!("{key}=sha256:{}", model_content_hash(path, &mut hashes)?)
            } else {
                option.clone()
            }
        } else {
            option.clone()
        };
        normalized_options.push(normalized);
    }
    if !has_model_option {
        static NONCE: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
        let nonce = NONCE.get_or_init(|| {
            eprintln!(
                "警告: model=unidentified: EvalFile / EvalDir が明示されていません; \
                 journal reuse across resumes is disabled for this configuration. \
                 再開時に journal・終端・収束キャッシュを再利用するには \
                 --engine-option EvalFile=<path> \
                 (YaneuraOu は --engine-option EvalDir=<path>) を指定してください"
            );
            rand::random()
        });
        normalized_options.push(format!("model=unidentified;nonce={nonce:032x}"));
    }
    normalized_options
        .sort_by(|a, b| engine_option_key(a).cmp(engine_option_key(b)).then_with(|| a.cmp(b)));
    Ok(format!(
        "content-v1\t{engine_name}\tsha256={engine_sha256:x}\t{}",
        normalized_options.join("\n")
    ))
}

fn model_content_hash(path: &Path, cache: &mut HashMap<PathBuf, String>) -> Result<String> {
    let path = std::fs::canonicalize(path)?;
    if let Some(hash) = cache.get(&path) {
        return Ok(hash.clone());
    }
    let mut hash = Sha256::new();
    if path.is_dir() {
        let mut entries = std::fs::read_dir(&path)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            // リンクされたモデルも内容で識別し、壊れたリンクはエラーにする。
            let metadata = std::fs::metadata(entry.path())?;
            if metadata.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                hash.update(metadata.len().to_le_bytes());
                hash.update(model_content_hash(&entry.path(), cache)?.as_bytes());
            }
        }
    } else {
        let mut file = File::open(&path)?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
    }
    let digest = format!("{:x}", hash.finalize());
    cache.insert(path, digest.clone());
    Ok(digest)
}

fn engine_option_key(option: &str) -> &str {
    option.split_once('=').map_or(option, |(key, _)| key).trim()
}

/// コマンド終了時は明示的に unlock し、fork 直後の子の複製に解放を依存させない。
struct LockedJournal {
    file: File,
}

impl LockedJournal {
    fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("journal を開けません: {}", path.display()))?;
        file.try_lock().map_err(|err| {
            anyhow!(
                "another book_mine process is using this journal (ロック取得失敗): {}: {err}",
                path.display()
            )
        })?;
        Ok(Self { file })
    }
}

impl Drop for LockedJournal {
    fn drop(&mut self) {
        // CLOEXEC は exec 時にしか効かない。別スレッドの fork が同じ open file
        // description を保持していても、unlock は共有されたロックを解放する。
        if let Err(err) = self.file.unlock() {
            eprintln!("journal のロック解放に失敗しました: {err}");
        }
    }
}

fn load_journal(
    path: &Path,
    settings: &SearchSettings,
    locked: &LockedJournal,
) -> Result<HashMap<String, JournalRecord>> {
    let mut loaded = HashMap::new();
    let mut file = locked.file.try_clone()?;
    file.rewind()?;
    let mut reader = BufReader::new(file);
    let mut offset = 0u64;
    let mut line_no = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line)?;
        if bytes == 0 {
            break;
        }
        line_no += 1;
        let start = offset;
        offset += bytes as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let last = reader.fill_buf()?.is_empty();
        let parsed = serde_json::from_slice::<JournalRecord>(&line);
        if last && (parsed.is_err() || !line.ends_with(b"\n")) {
            eprintln!("警告: journal の未完了の最終行を破棄します: {}:{line_no}", path.display());
            locked.file.set_len(start)?;
            break;
        }
        let rec = parsed
            .with_context(|| format!("journal JSON が不正です: {}:{line_no}", path.display()))?;
        if settings.matches(&rec) {
            loaded.insert(journal_key(&rec.key, rec.searchmove.as_deref()), rec);
        }
    }
    Ok(loaded)
}

/// info 行から (multipv 番号, 行) を取り出す。bound 付き・score/pv 欠落の行は無視する。
fn parse_multipv_info(line: &str) -> Option<(u32, PvLine)> {
    let tokens: Vec<&str> = line.split_whitespace().take_while(|t| *t != "string").collect();
    if tokens.first() != Some(&"info") {
        return None;
    }
    let mut multipv = 1u32;
    let mut depth = 0i32;
    let mut score: Option<(i32, bool)> = None;
    let mut bound = false;
    let mut pv: &[&str] = &[];
    let mut i = 1;
    while i < tokens.len() {
        match tokens[i] {
            "multipv" => {
                multipv = tokens.get(i + 1)?.parse().ok()?;
                i += 1;
            }
            "depth" => {
                depth = tokens.get(i + 1)?.parse().ok()?;
                i += 1;
            }
            "score" => {
                let value = tokens.get(i + 2)?;
                score = match *tokens.get(i + 1)? {
                    "cp" => Some((value.parse::<i32>().ok()?.clamp(-MATE_CAP, MATE_CAP), false)),
                    "mate" => Some((mate_to_cp(value.parse::<i32>().ok()?), true)),
                    _ => return None,
                };
                i += 2;
            }
            "lowerbound" | "upperbound" => bound = true,
            "pv" => {
                pv = &tokens[i + 1..];
                break;
            }
            _ => {}
        }
        i += 1;
    }
    if bound {
        return None;
    }
    let (value, mate) = score?;
    let first = *pv.first()?;
    Some((
        multipv,
        PvLine {
            move_usi: first.to_string(),
            ponder: pv.get(1).map(|s| s.to_string()),
            value,
            // depth 欠落・0 は 1 にする。`value=0 depth=0` は未探索の印なので、
            // expand が書く手をそれと取り違えないようにする。
            depth: depth.max(1),
            mate,
        },
    ))
}

/// MultiPV 番号ごとに最後の確定行を保持する。
#[derive(Debug, Default)]
struct MultiPvCollector {
    lines: BTreeMap<u32, PvLine>,
}

impl MultiPvCollector {
    fn update(&mut self, line: &str) {
        if let Some((index, pv_line)) = parse_multipv_info(line) {
            self.lines.insert(index, pv_line);
        }
    }

    /// multipv 番号順。同じ手が複数行に現れた場合は番号の小さい行を残す。
    fn into_lines(self) -> Vec<PvLine> {
        let mut seen = HashSet::new();
        self.lines
            .into_values()
            .filter(|line| seen.insert(line.move_usi.clone()))
            .collect()
    }
}

#[derive(Debug, Clone)]
struct SearchTask {
    key: String,
    sfen: String,
    legal_moves: usize,
    /// `Some` なら `searchmoves` でこの手に限って探索する。
    searchmove: Option<String>,
}

#[derive(Debug)]
enum WorkerMessage {
    Task(Result<JournalRecord>),
    Fatal(anyhow::Error),
}

fn search_task(
    engine: &mut EngineProcess,
    task: &SearchTask,
    settings: &SearchSettings,
) -> Result<JournalRecord> {
    match task.searchmove.as_deref() {
        Some(move_usi) => search_single_move(engine, task, settings, move_usi),
        None => search_multipv(engine, task, settings),
    }
}

/// `go <go 引数> searchmoves <手>` で 1 手に限って探索し、その手の value/depth を得る。
///
/// searchmoves を解釈しないエンジンは通常の最善手を返すため、PV 初手が対象手でない場合や
/// bestmove が対象手 (または `resign`) でない場合はエラーにする。
fn search_single_move(
    engine: &mut EngineProcess,
    task: &SearchTask,
    settings: &SearchSettings,
    move_usi: &str,
) -> Result<JournalRecord> {
    engine.set_option_if_available("MultiPV", "1")?;
    let go = format!("{} searchmoves {move_usi}", settings.go.trim());
    let mut collector = MultiPvCollector::default();
    let outcome = {
        let mut on_info = |line: &str| collector.update(line);
        let callback: &mut dyn FnMut(&str) = &mut on_info;
        engine.search_raw_go(&task.sfen, &go, SEARCH_TIMEOUT, Some(callback))?
    };
    if outcome.timed_out {
        bail!("探索がタイムアウトしました: {} searchmoves {move_usi}", task.key);
    }
    let bestmove = outcome.bestmove.unwrap_or_default();
    if bestmove != move_usi && bestmove != "resign" {
        bail!(
            "searchmoves {move_usi} を指定した探索で別の手 (bestmove {bestmove}) が返りました。\
             エンジンが searchmoves に対応していない可能性があります: {}",
            task.key
        );
    }
    let line = collector.into_lines().into_iter().find(|l| l.move_usi == move_usi);
    let Some(line) = line else {
        bail!(
            "searchmoves {move_usi} の探索結果に読み筋が無い (探索量が小さすぎる / 合法手が無い等): {}",
            task.key
        );
    };
    Ok(JournalRecord {
        key: task.key.clone(),
        sfen: task.sfen.clone(),
        go: settings.go.clone(),
        multipv: settings.multipv_spec.clone(),
        engine_fingerprint: settings.fingerprint.clone(),
        bestmove: Some(bestmove),
        declaration_win: false,
        lines: vec![line],
        multipv_used: 1,
        extensions: 0,
        searchmove: Some(move_usi.to_string()),
    })
}

fn search_multipv(
    engine: &mut EngineProcess,
    task: &SearchTask,
    settings: &SearchSettings,
) -> Result<JournalRecord> {
    let cap = settings.multipv_max.min(task.legal_moves).max(1);
    let mut k = settings.multipv.min(cap);
    let mut extensions = 0u32;
    loop {
        engine.set_option_if_available("MultiPV", &k.to_string())?;
        let mut collector = MultiPvCollector::default();
        let outcome = {
            let mut on_info = |line: &str| collector.update(line);
            let callback: &mut dyn FnMut(&str) = &mut on_info;
            engine.search_raw_go(&task.sfen, &settings.go, SEARCH_TIMEOUT, Some(callback))?
        };
        if outcome.timed_out {
            bail!("探索がタイムアウトしました: {}", task.key);
        }
        let bestmove = outcome
            .bestmove
            .ok_or_else(|| anyhow!("bestmove が得られませんでした: {}", task.key))?;
        let mut record = JournalRecord {
            key: task.key.clone(),
            sfen: task.sfen.clone(),
            go: settings.go.clone(),
            multipv: settings.multipv_spec.clone(),
            engine_fingerprint: settings.fingerprint.clone(),
            declaration_win: bestmove == "win",
            bestmove: Some(bestmove),
            lines: Vec::new(),
            multipv_used: k,
            extensions,
            searchmove: None,
        };
        if record.declaration_win {
            return Ok(record);
        }
        let lines = collector.into_lines();
        if lines.is_empty() {
            bail!("MultiPV の info score/pv が得られませんでした: {}", task.key);
        }
        // K 行が最大値から delta 以内に収まるなら、まだ良い手が漏れている
        // 可能性があるので K を増やす。打ち切られた最終ブロックは行ごとに深さが揃わず
        // 番号順が value 順と一致しないため、番号でなく value の最大・最小で判定する。
        let max_value = lines.iter().map(|l| l.value).max().unwrap_or(0);
        let min_value = lines.iter().map(|l| l.value).min().unwrap_or(0);
        if settings.multipv_delta > 0
            && k < cap
            && lines.len() >= k
            && max_value - min_value <= settings.multipv_delta
        {
            k = (k + settings.multipv).min(cap);
            extensions += 1;
            continue;
        }
        record.lines = lines;
        return Ok(record);
    }
}

fn worker_loop(
    worker_id: usize,
    settings: &SearchSettings,
    task_rx: crossbeam_channel::Receiver<SearchTask>,
    result_tx: crossbeam_channel::Sender<WorkerMessage>,
) {
    let cfg = EngineConfig {
        path: settings.engine.clone(),
        args: Vec::new(),
        threads: 1,
        hash_mb: 256,
        network_delay: None,
        network_delay2: None,
        minimum_thinking_time: None,
        slowmover: None,
        ponder: false,
        usi_options: settings.engine_options.clone(),
    };
    let mut engine = match EngineProcess::spawn(&cfg, format!("book_mine-{worker_id}")) {
        Ok(engine) => engine,
        Err(err) => {
            let _ = result_tx.send(WorkerMessage::Fatal(
                err.context(format!("worker {worker_id}: engine 起動に失敗しました")),
            ));
            return;
        }
    };
    if settings.requires_multipv() && !engine.advertises_option("MultiPV") {
        let _ = result_tx.send(WorkerMessage::Fatal(anyhow!(
            "worker {worker_id}: エンジンが USI option `MultiPV` を持っていません。\
             MultiPV 非対応エンジンでは `--multipv 1 --multipv-delta 0` (または `--multipv-max 1`) を指定してください"
        )));
        return;
    }
    for task in task_rx {
        let result = search_task(&mut engine, &task, settings)
            .with_context(|| format!("worker {worker_id}: 探索に失敗しました: {}", task.sfen));
        // 失敗後は応答の対応関係を保証できないため、この engine を再利用しない。
        let failed = result.is_err();
        if result_tx.send(WorkerMessage::Task(result)).is_err() || failed {
            break;
        }
    }
}

/// 常駐 USI エンジン群。`run` の周をまたいで使い回す。
struct EnginePool {
    task_tx: Option<crossbeam_channel::Sender<SearchTask>>,
    task_rx: crossbeam_channel::Receiver<SearchTask>,
    result_rx: crossbeam_channel::Receiver<WorkerMessage>,
    handles: Vec<JoinHandle<()>>,
}

impl EnginePool {
    fn spawn(parallel: usize, settings: &Arc<SearchSettings>) -> Self {
        let (task_tx, task_rx) = crossbeam_channel::unbounded::<SearchTask>();
        let (result_tx, result_rx) = crossbeam_channel::unbounded::<WorkerMessage>();
        let handles = (0..parallel)
            .map(|worker_id| {
                let task_rx = task_rx.clone();
                let result_tx = result_tx.clone();
                let settings = Arc::clone(settings);
                std::thread::spawn(move || worker_loop(worker_id, &settings, task_rx, result_tx))
            })
            .collect();
        Self {
            task_tx: Some(task_tx),
            task_rx,
            result_rx,
            handles,
        }
    }

    /// 全タスクを探索し、結果を journal へ追記して `journal` に反映する。
    ///
    /// 失敗時は未着手タスクを捨て、実行中のタスクの結果を journal に回収してからエラーを返す。
    fn run(
        &self,
        tasks: Vec<SearchTask>,
        journal_path: &Path,
        locked: &LockedJournal,
        journal: &mut HashMap<String, JournalRecord>,
    ) -> Result<()> {
        let task_count = tasks.len();
        let task_tx =
            self.task_tx.as_ref().ok_or_else(|| anyhow!("内部エラー: pool は停止済み"))?;
        for task in tasks {
            task_tx.send(task)?;
        }
        let progress = MultiFileProgress::new(task_count as u64, 1, "book_mine");
        let file_progress = progress.start_file("expand", 1, task_count as u64);
        let outcome = (|| -> Result<()> {
            let mut file = locked.file.try_clone()?;
            file.seek(std::io::SeekFrom::End(0))?;
            let mut writer = BufWriter::new(file);
            let mut first_error: Option<anyhow::Error> = None;
            let mut outstanding = task_count;
            while outstanding > 0 {
                let Ok(message) = self.result_rx.recv() else {
                    break;
                };
                let error = match message {
                    WorkerMessage::Task(Ok(record)) => {
                        outstanding -= 1;
                        file_progress.inc(1);
                        serde_json::to_writer(&mut writer, &record)?;
                        writer.write_all(b"\n")?;
                        writer.flush()?;
                        journal
                            .insert(journal_key(&record.key, record.searchmove.as_deref()), record);
                        None
                    }
                    WorkerMessage::Task(Err(err)) => {
                        outstanding -= 1;
                        file_progress.inc(1);
                        Some(err)
                    }
                    WorkerMessage::Fatal(err) => Some(err),
                };
                if let Some(err) = error
                    && first_error.is_none()
                {
                    first_error = Some(err);
                    let drained = self.task_rx.try_iter().count();
                    outstanding = outstanding.saturating_sub(drained);
                }
            }
            if let Some(err) = first_error {
                return Err(err.context(format!(
                    "探索中にエラーが発生しました。journal には途中結果が追記済みのため --resume で再開できます: {}",
                    journal_path.display()
                )));
            }
            if outstanding > 0 {
                bail!(
                    "全 worker が終了し探索タスクが {outstanding}/{task_count} 件未完了です。--resume で再開できます: {}",
                    journal_path.display()
                );
            }
            Ok(())
        })();
        match &outcome {
            Ok(()) => file_progress.finish_with_message("完了"),
            Err(_) => file_progress.abandon_with_message("中断"),
        }
        progress.finish();
        outcome
    }
}

impl Drop for EnginePool {
    fn drop(&mut self) {
        self.task_tx.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// expand: book への反映
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Expanded {
    sfen: String,
    record: JournalRecord,
    /// 未探索局面の既存手を searchmoves で探索した行。
    extra_lines: Vec<PvLine>,
    /// `--extend-ply` で辿った局面。
    from_extend_ply: bool,
}

#[derive(Debug, Default)]
struct ExpandStats {
    leaves: usize,
    searched: usize,
    journal_reused: usize,
    new_positions: usize,
    extend_ply_positions: usize,
    positions_with_added_moves: usize,
    positions_without_new_moves: usize,
    added_moves: usize,
    /// 未探索局面の既存手へ value/depth を埋めた手数と局面数。
    filled_moves: usize,
    positions_with_filled_moves: usize,
    /// 未探索局面の既存手を searchmoves で探索した数と journal 再利用数。
    searchmove_searched: usize,
    searchmove_reused: usize,
    /// 未探索局面の既存手のうち非合法でラベル付けできなかった手数。
    unlabeled_illegal_moves: usize,
    multipv_extended_positions: usize,
    multipv_extensions: u64,
    mate_lines: usize,
    illegal_lines: usize,
    /// bestmove の行が value 最大の行でなかった局面数 (打ち切りで深さの揃わない最終ブロック)。
    bestmove_not_top: usize,
    declarations: Vec<String>,
    no_legal_moves: Vec<String>,
}

/// 展開の実行文脈。journal と engine pool を `run` の周をまたいで保持する。
struct Expander<'a> {
    settings: Arc<SearchSettings>,
    parallel: usize,
    extend_ply: u32,
    journal_path: &'a Path,
    // フィールド順で drop されるため、worker の終了を待ってからロックを解放する。
    pool: Option<EnginePool>,
    locked: LockedJournal,
    journal: HashMap<String, JournalRecord>,
}

impl Expander<'_> {
    /// journal に無いタスクを engine pool で探索し、結果を journal に加える。
    fn run_tasks(&mut self, tasks: Vec<SearchTask>) -> Result<()> {
        if tasks.is_empty() {
            return Ok(());
        }
        let parallel = self.parallel;
        let settings = &self.settings;
        let pool = self.pool.get_or_insert_with(|| EnginePool::spawn(parallel, settings));
        pool.run(tasks, self.journal_path, &self.locked, &mut self.journal)
    }

    fn record(&self, position_key: &str, searchmove: Option<&str>) -> Result<&JournalRecord> {
        self.journal.get(&journal_key(position_key, searchmove)).ok_or_else(|| {
            anyhow!("内部エラー: journal に探索結果がありません: {position_key} {searchmove:?}")
        })
    }

    fn expand(&mut self, book: &BookDb, leaves: &[String]) -> Result<(BookDb, ExpandStats)> {
        let mut stats = ExpandStats {
            leaves: leaves.len(),
            ..ExpandStats::default()
        };
        let mut expanded = BTreeMap::<String, Expanded>::new();
        let mut round: Vec<String> = leaves.to_vec();
        for ply in 0..=self.extend_ply {
            let mut tasks = Vec::new();
            let mut items = Vec::<(String, String)>::new();
            let mut seen = HashSet::new();
            for sfen in &round {
                let canonical = canonical_key(sfen);
                if expanded.contains_key(&canonical) || !seen.insert(canonical.clone()) {
                    continue;
                }
                let legal_moves = legal_move_count(&position_from_sfen(sfen)?);
                if legal_moves == 0 {
                    stats.no_legal_moves.push(sfen.clone());
                    continue;
                }
                let key = strip_ply(sfen).to_string();
                if self.journal.contains_key(&key) {
                    stats.journal_reused += 1;
                } else {
                    stats.searched += 1;
                    tasks.push(SearchTask {
                        key,
                        sfen: sfen.clone(),
                        legal_moves,
                        searchmove: None,
                    });
                }
                items.push((canonical, sfen.clone()));
            }
            self.run_tasks(tasks)?;

            // 未探索局面は既存手を全てラベル付けする。MultiPV 行に無い既存手は
            // searchmoves で 1 手ずつ探索する (0/0 の手を残すと値 0 の手として best になりうる)。
            let mut uncovered = Vec::with_capacity(items.len());
            let mut move_tasks = Vec::new();
            for (_, sfen) in &items {
                let key = strip_ply(sfen);
                let record = self.record(key, None)?;
                let moves = if record.declaration_win {
                    Vec::new()
                } else {
                    uncovered_existing_moves(book, sfen, record, &mut stats)
                };
                for move_usi in &moves {
                    if self.journal.contains_key(&journal_key(key, Some(move_usi))) {
                        stats.searchmove_reused += 1;
                    } else {
                        stats.searchmove_searched += 1;
                        move_tasks.push(SearchTask {
                            key: key.to_string(),
                            sfen: sfen.clone(),
                            legal_moves: 1,
                            searchmove: Some(move_usi.clone()),
                        });
                    }
                }
                uncovered.push(moves);
            }
            self.run_tasks(move_tasks)?;

            let mut next = Vec::new();
            for ((canonical, sfen), moves) in items.into_iter().zip(uncovered) {
                let key = strip_ply(&sfen);
                let record = self.record(key, None)?.clone();
                let mut extra_lines = Vec::with_capacity(moves.len());
                for move_usi in &moves {
                    extra_lines.extend(self.record(key, Some(move_usi))?.lines.iter().cloned());
                }
                if ply < self.extend_ply
                    && let Some(child) = extend_child(&sfen, &record)
                {
                    let child_sfen = child.to_sfen();
                    if book.find(&child_sfen).is_none() {
                        next.push(child_sfen);
                    }
                }
                expanded.insert(
                    canonical,
                    Expanded {
                        sfen,
                        record,
                        extra_lines,
                        from_extend_ply: ply > 0,
                    },
                );
            }
            if next.is_empty() {
                break;
            }
            round = next;
        }
        let out = apply_expansions(book, &expanded, &mut stats);
        Ok((out, stats))
    }
}

/// `--extend-ply` で辿る子局面。
///
/// エンジンの bestmove が採取した MultiPV 行にあり合法ならそれを、無ければ合法な行のうち
/// value 最大 (同値は USI 昇順) の手を辿る。行の無い手を辿ると book に親の手が無い孤立局面になる。
fn extend_child(sfen: &str, record: &JournalRecord) -> Option<Position> {
    if record.declaration_win {
        return None;
    }
    if let Some(bestmove) = record.bestmove.as_deref()
        && record.lines.iter().any(|l| l.move_usi == bestmove)
        && let Ok(child) = child_position_after_move(sfen, bestmove)
    {
        return Some(child);
    }
    let mut lines: Vec<&PvLine> = record.lines.iter().collect();
    lines.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.move_usi.cmp(&b.move_usi)));
    lines
        .into_iter()
        .find_map(|l| child_position_after_move(sfen, &l.move_usi).ok())
}

/// 入力 book の未探索局面について、MultiPV 行に無い合法な既存手を実局面の座標で返す。
fn uncovered_existing_moves(
    book: &BookDb,
    sfen: &str,
    record: &JournalRecord,
    stats: &mut ExpandStats,
) -> Vec<String> {
    let Some(hit) = book.find(sfen) else {
        return Vec::new();
    };
    let entry = &book.entries[&hit.key];
    if !entry.is_unexplored() {
        return Vec::new();
    }
    let covered: HashSet<&str> = record.lines.iter().map(|l| l.move_usi.as_str()).collect();
    let mut moves = BTreeSet::new();
    for book_move in &entry.moves {
        let Some(move_usi) = book_move.move_usi.as_deref() else {
            stats.unlabeled_illegal_moves += 1;
            continue;
        };
        let actual = if hit.flipped {
            flip_usi_move(move_usi)
        } else {
            Some(move_usi.to_string())
        };
        match actual.filter(|m| child_position_after_move(sfen, m).is_ok()) {
            Some(actual) if !covered.contains(actual.as_str()) => {
                moves.insert(actual);
            }
            Some(_) => {}
            None => stats.unlabeled_illegal_moves += 1,
        }
    }
    moves.into_iter().collect()
}

/// bestmove の行が value 最大の行でないか。
fn bestmove_is_not_top(record: &JournalRecord) -> bool {
    let (Some(bestmove), Some(max)) =
        (record.bestmove.as_deref(), record.lines.iter().map(|l| l.value).max())
    else {
        return false;
    };
    record
        .lines
        .iter()
        .find(|l| l.move_usi == bestmove)
        .is_none_or(|l| l.value < max)
}

/// 合法な指し手と、子局面で合法な場合だけの ponder を返す。
fn validated_move(
    parent_sfen: &str,
    move_usi: &str,
    ponder: Option<&str>,
) -> Option<(String, Option<String>)> {
    let mut child = child_position_after_move(parent_sfen, move_usi).ok()?;
    let ponder = match ponder {
        Some(ponder) if apply_usi_move(&mut child, ponder).is_ok() => Some(ponder.to_string()),
        _ => None,
    };
    Some((move_usi.to_string(), ponder))
}

/// 探索結果を book に反映する。
///
/// 新しい手は `count=0` で追加する。既存局面の既存手は value/depth を変更しない (既存ラベルの由来を
/// 混ぜない)。ただし未探索局面 (全候補手が `value=0 depth=0`) の既存手はラベルを持たないため、
/// 探索で得た手と一致すれば value/depth を埋める (count/ponder は保持)。
fn apply_expansions(
    book: &BookDb,
    expanded: &BTreeMap<String, Expanded>,
    stats: &mut ExpandStats,
) -> BookDb {
    let mut out = book.clone();
    for item in expanded.values() {
        let record = &item.record;
        if record.extensions > 0 {
            stats.multipv_extended_positions += 1;
            stats.multipv_extensions += u64::from(record.extensions);
        }
        stats.mate_lines += record.lines.iter().filter(|line| line.mate).count();
        if record.declaration_win {
            stats.declarations.push(item.sfen.clone());
            continue;
        }
        if bestmove_is_not_top(record) {
            stats.bestmove_not_top += 1;
        }
        match out.find(&item.sfen) {
            Some(hit) => {
                let Some(entry) = out.entries.get_mut(&hit.key) else {
                    continue;
                };
                let fill = entry.is_unexplored();
                let mut added = 0;
                let mut filled = 0;
                for line in record.lines.iter().chain(&item.extra_lines) {
                    // 反転 key でヒットしたエントリへは反転座標系で書く。
                    let (move_usi, ponder) = if hit.flipped {
                        match flip_usi_move(&line.move_usi) {
                            Some(m) => (m, line.ponder.as_deref().and_then(flip_usi_move)),
                            None => {
                                stats.illegal_lines += 1;
                                continue;
                            }
                        }
                    } else {
                        (line.move_usi.clone(), line.ponder.clone())
                    };
                    let mut found = false;
                    for existing in entry
                        .moves
                        .iter_mut()
                        .filter(|m| m.move_usi.as_deref() == Some(move_usi.as_str()))
                    {
                        found = true;
                        if fill {
                            existing.value = line.value;
                            existing.depth = line.depth;
                            filled += 1;
                        }
                    }
                    if found {
                        continue;
                    }
                    let Some((move_usi, ponder)) =
                        validated_move(&entry.sfen, &move_usi, ponder.as_deref())
                    else {
                        stats.illegal_lines += 1;
                        continue;
                    };
                    entry.moves.push(BookMove {
                        move_usi: Some(move_usi),
                        ponder_usi: ponder,
                        value: line.value,
                        depth: line.depth,
                        count: 0,
                    });
                    added += 1;
                }
                stats.added_moves += added;
                stats.filled_moves += filled;
                if added > 0 {
                    stats.positions_with_added_moves += 1;
                }
                if filled > 0 {
                    stats.positions_with_filled_moves += 1;
                }
                if added == 0 && filled == 0 {
                    stats.positions_without_new_moves += 1;
                }
            }
            None => {
                let mut moves = Vec::new();
                for line in &record.lines {
                    match validated_move(&item.sfen, &line.move_usi, line.ponder.as_deref()) {
                        Some((move_usi, ponder)) => moves.push(BookMove {
                            move_usi: Some(move_usi),
                            ponder_usi: ponder,
                            value: line.value,
                            depth: line.depth,
                            count: 0,
                        }),
                        None => stats.illegal_lines += 1,
                    }
                }
                if moves.is_empty() {
                    continue;
                }
                stats.added_moves += moves.len();
                stats.new_positions += 1;
                if item.from_extend_ply {
                    stats.extend_ply_positions += 1;
                }
                out.entries.insert(
                    strip_ply(&item.sfen).to_string(),
                    PositionEntry {
                        sfen: item.sfen.clone(),
                        moves,
                    },
                );
            }
        }
    }
    out
}

fn expand_report(stats: &ExpandStats, settings: &SearchSettings) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "# book_mine expand report\n")?;
    writeln!(out, "## summary\n")?;
    writeln!(out, "| metric | value |")?;
    writeln!(out, "|---|---:|")?;
    writeln!(out, "| go | `{}` |", settings.go)?;
    writeln!(out, "| multipv | `{}` |", settings.multipv_spec)?;
    writeln!(out, "| leaves | {} |", stats.leaves)?;
    writeln!(out, "| searched positions | {} |", stats.searched)?;
    writeln!(out, "| journal reused positions | {} |", stats.journal_reused)?;
    writeln!(out, "| new positions | {} |", stats.new_positions)?;
    writeln!(out, "| new positions via extend-ply | {} |", stats.extend_ply_positions)?;
    writeln!(
        out,
        "| existing positions with added moves | {} |",
        stats.positions_with_added_moves
    )?;
    writeln!(
        out,
        "| existing positions without new or filled moves | {} |",
        stats.positions_without_new_moves
    )?;
    writeln!(out, "| added moves | {} |", stats.added_moves)?;
    writeln!(out, "| filled unlabeled moves | {} |", stats.filled_moves)?;
    writeln!(
        out,
        "| unexplored positions with filled moves | {} |",
        stats.positions_with_filled_moves
    )?;
    writeln!(out, "| searchmoves searches | {} |", stats.searchmove_searched)?;
    writeln!(out, "| searchmoves journal reused | {} |", stats.searchmove_reused)?;
    writeln!(
        out,
        "| illegal existing moves left unlabeled | {} |",
        stats.unlabeled_illegal_moves
    )?;
    writeln!(out, "| multipv extended positions | {} |", stats.multipv_extended_positions)?;
    writeln!(out, "| multipv extensions | {} |", stats.multipv_extensions)?;
    writeln!(out, "| mate lines | {} |", stats.mate_lines)?;
    writeln!(out, "| bestmove not max-value line | {} |", stats.bestmove_not_top)?;
    writeln!(out, "| illegal engine moves skipped | {} |", stats.illegal_lines)?;
    writeln!(out, "| declaration-win positions | {} |", stats.declarations.len())?;
    writeln!(out, "| no-legal-move positions | {} |", stats.no_legal_moves.len())?;
    writeln!(out, "\n## declaration-win positions\n")?;
    writeln!(out, "宣言勝ち可能局面は候補手を追加しない (値は mate 1 相当、手番側視点)。\n")?;
    writeln!(out, "| value | sfen |")?;
    writeln!(out, "|---:|---|")?;
    for sfen in &stats.declarations {
        writeln!(out, "| {} | `{sfen}` |", mate_to_cp(1))?;
    }
    if !stats.no_legal_moves.is_empty() {
        writeln!(out, "\n## no-legal-move positions\n")?;
        for sfen in &stats.no_legal_moves {
            writeln!(out, "- `{sfen}`")?;
        }
    }
    Ok(out)
}

fn cmd_expand(args: &ExpandArgs) -> Result<()> {
    validate_engine_opts(&args.engine)?;
    let mut paths: Vec<(&str, &Path)> = vec![
        ("--book", args.book.as_path()),
        ("--out", args.out.as_path()),
        ("--leaves", args.leaves.as_path()),
        ("--journal", args.journal.as_path()),
    ];
    if let Some(report) = &args.report {
        paths.push(("--report", report.as_path()));
    }
    reject_path_collisions(&paths)?;

    let book = read_book_checked(&args.book)?;
    let leaves = read_position_list(&args.leaves)?;
    let settings = Arc::new(SearchSettings::new(&args.engine)?);
    let locked = LockedJournal::open(&args.journal)?;
    let journal = if args.resume {
        load_journal(&args.journal, &settings, &locked)?
    } else {
        HashMap::new()
    };
    let mut expander = Expander {
        settings: Arc::clone(&settings),
        parallel: args.engine.parallel,
        extend_ply: args.engine.extend_ply,
        journal_path: &args.journal,
        locked,
        journal,
        pool: None,
    };
    let (out, stats) = expander.expand(&book, &leaves)?;
    out.write(&args.out)?;
    if let Some(report) = &args.report {
        write_atomic(report, &expand_report(&stats, &settings)?)
            .with_context(|| format!("report を書けません: {}", report.display()))?;
    }
    eprintln!(
        "book_mine expand: new_positions={} added_moves={} filled_moves={} declarations={}",
        stats.new_positions,
        stats.added_moves,
        stats.filled_moves,
        stats.declarations.len()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

/// 周回結果を左右する設定。各周の `summary.json` に記録し、`--resume` 時に一致を検査する。
///
/// 探索設定 (`--go` / MultiPV / エンジン) は journal の再利用条件で別途検査される。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RunConfig {
    book: String,
    book_sha256: String,
    roots: String,
    roots_sha256: String,
    side: String,
    window: i32,
    opp_min_count: u64,
    own_eps: i32,
    max_ply: u32,
    max_depth: Option<u32>,
    max_leaves: Option<usize>,
    merge: String,
}

impl RunConfig {
    /// 再開可能か。パスは記録用で、同じ内容のファイルを別パスに置いても再開できるよう比較しない。
    fn same_run(&self, other: &Self) -> bool {
        let without_paths = |config: &Self| Self {
            book: String::new(),
            roots: String::new(),
            ..config.clone()
        };
        without_paths(self) == without_paths(other)
    }

    fn new(args: &RunArgs) -> Result<Self> {
        let (book, book_sha256) = path_and_sha256(&args.book)?;
        let (roots, roots_sha256) = path_and_sha256(&args.frontier.roots)?;
        let opts = &args.frontier;
        Ok(Self {
            book,
            book_sha256,
            roots,
            roots_sha256,
            side: format!("{:?}", opts.side),
            window: opts.window,
            opp_min_count: opts.opp_min_count,
            own_eps: opts.own_eps,
            max_ply: opts.max_ply,
            max_depth: opts.max_depth,
            max_leaves: opts.max_leaves,
            merge: format!("{:?}", args.merge),
        })
    }
}

fn path_and_sha256(path: &Path) -> Result<(String, String)> {
    let canonical = std::fs::canonicalize(path)
        .with_context(|| format!("正準化できません: {}", path.display()))?;
    let bytes = std::fs::read(path).with_context(|| format!("読めません: {}", path.display()))?;
    Ok((canonical.display().to_string(), format!("{:x}", Sha256::digest(&bytes))))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IterationSummary {
    iteration: usize,
    leaves: usize,
    new_positions: usize,
    added_moves: usize,
    #[serde(default)]
    filled_moves: usize,
    /// 全非終端末端を処理したか。旧 summary は安全側で未完了とみなす。
    #[serde(default)]
    all_leaves_processed: bool,
    /// この周で判明した終端の実局面キー (ply 除外、先後は保持)。
    #[serde(default)]
    terminal_keys: BTreeSet<String>,
    /// terminal_keys と収束判定を生成した探索条件。旧形式には存在しない。
    #[serde(default)]
    search_settings_fingerprint: Option<String>,
    /// 旧形式 (設定の記録が無い) の summary.json では `None`。
    #[serde(default)]
    config: Option<RunConfig>,
}

impl IterationSummary {
    /// 次の周が同じ結果になる (掘る末端が無い、または何も追加・更新されなかった)。
    fn converged(&self) -> bool {
        self.all_leaves_processed
            && (self.new_positions == 0 && self.added_moves == 0 && self.filled_moves == 0)
    }
}

fn iter_dir(work_dir: &Path, iteration: usize) -> PathBuf {
    work_dir.join(format!("iter-{iteration:03}"))
}

/// `iter-001` から連続する完了済みの周 (`summary.json` と `book.db` がある) を返す。
fn completed_iterations(work_dir: &Path) -> Result<Vec<IterationSummary>> {
    let mut done = Vec::new();
    for iteration in 1.. {
        let dir = iter_dir(work_dir, iteration);
        let summary_path = dir.join("summary.json");
        if !summary_path.exists() || !dir.join("book.db").exists() {
            break;
        }
        let text = std::fs::read_to_string(&summary_path)
            .with_context(|| format!("読めません: {}", summary_path.display()))?;
        let summary: IterationSummary = serde_json::from_str(&text)
            .with_context(|| format!("summary.json が不正です: {}", summary_path.display()))?;
        done.push(summary);
    }
    Ok(done)
}

fn has_previous_run(work_dir: &Path, journal_path: &Path) -> Result<bool> {
    if journal_path.exists() {
        return Ok(true);
    }
    for entry in std::fs::read_dir(work_dir)
        .with_context(|| format!("読めません: {}", work_dir.display()))?
    {
        if entry?.file_name().to_string_lossy().starts_with("iter-") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn cmd_run(args: &RunArgs) -> Result<()> {
    validate_frontier_opts(&args.frontier)?;
    validate_engine_opts(&args.engine)?;
    if args.iterations == 0 {
        bail!("--iterations は 1 以上を指定してください");
    }
    for (name, path) in [
        ("--book", args.book.as_path()),
        ("--out", args.out.as_path()),
        ("--roots", args.frontier.roots.as_path()),
        ("--engine", args.engine.engine.as_path()),
    ] {
        reject_internal_artifact(name, path, &args.work_dir)?;
    }
    reject_path_collisions(&[
        ("--book", args.book.as_path()),
        ("--out", args.out.as_path()),
        ("--roots", args.frontier.roots.as_path()),
    ])?;
    std::fs::create_dir_all(&args.work_dir)
        .with_context(|| format!("作成できません: {}", args.work_dir.display()))?;
    let journal_path = args.work_dir.join("journal.jsonl");
    let previous_run = has_previous_run(&args.work_dir, &journal_path)?;
    let locked = LockedJournal::open(&journal_path)?;
    if !args.resume && previous_run {
        bail!(
            "--work-dir に前回の実行結果があります。続きから再開するには --resume を付けてください: {}",
            args.work_dir.display()
        );
    }

    let mut completed = completed_iterations(&args.work_dir)?;
    read_book_checked(&args.book)?;
    let config = RunConfig::new(args)?;
    for summary in &completed {
        let Some(recorded) = &summary.config else {
            bail!(
                "--work-dir の iter-{:03}/summary.json は旧形式 (実行設定の記録なし) のため再開できません。新しい --work-dir で開始してください",
                summary.iteration
            );
        };
        if !recorded.same_run(&config) {
            bail!(
                "--work-dir の iter-{:03} は異なる設定で実行されています。同じ内容の --book / --roots と同じ frontier 設定・--merge で再開するか、別の --work-dir を指定してください\n  記録: {}\n  今回: {}",
                summary.iteration,
                serde_json::to_string(recorded)?,
                serde_json::to_string(&config)?
            );
        }
    }
    let roots = read_position_list(&args.frontier.roots)?;
    let settings = Arc::new(SearchSettings::new(&args.engine)?);
    let search_settings_fingerprint = settings.cache_fingerprint();
    for summary in &mut completed {
        let matches = match &summary.search_settings_fingerprint {
            Some(recorded) => recorded == &search_settings_fingerprint,
            None => summary.terminal_keys.is_empty(),
        };
        if !matches {
            eprintln!(
                "book_mine run: iter-{:03} の探索設定が不一致のため終端キーと収束判定を無視し、未完了の末端を再計算します",
                summary.iteration
            );
            summary.terminal_keys.clear();
            summary.all_leaves_processed = false;
        }
    }
    let mut expander = Expander {
        journal: load_journal(&journal_path, &settings, &locked)?,
        locked,
        settings: Arc::clone(&settings),
        parallel: args.engine.parallel,
        extend_ply: args.engine.extend_ply,
        journal_path: &journal_path,
        pool: None,
    };

    let mut cumulative: usize = completed.iter().map(|s| s.new_positions).sum();
    let mut current_book = match completed.last() {
        Some(last) => iter_dir(&args.work_dir, last.iteration).join("book.db"),
        None => args.book.clone(),
    };
    let mut converged = completed.last().is_some_and(IterationSummary::converged);
    let mut terminals: BTreeSet<String> =
        completed.iter().flat_map(|s| s.terminal_keys.iter().cloned()).collect();
    terminals.extend(
        expander
            .journal
            .values()
            .filter(|r| r.declaration_win)
            .map(|r| strip_ply(&r.sfen).to_string()),
    );
    if completed.last().is_some_and(|summary| summary.all_leaves_processed) {
        // 旧版で誤収束した summary も、保存済み book に末端があれば続行する。
        converged = compute_frontier_excluding(
            &BookDb::read(&current_book)?,
            &roots,
            &args.frontier,
            &terminals,
        )?
        .stats
        .leaves_before_limit
            == 0;
    }
    if !completed.is_empty() {
        eprintln!("book_mine run: 完了済みの {} 周から再開します", completed.len());
    }

    for iteration in completed.len() + 1..=args.iterations {
        if converged {
            eprintln!("book_mine run: 追加が無くなったため周回を終了します");
            break;
        }
        let mut frontier_opts = args.frontier.clone();
        if let Some(max) = args.max_new_positions {
            if cumulative >= max {
                eprintln!(
                    "book_mine run: 累計追加局面数が --max-new-positions ({max}) に達しました"
                );
                break;
            }
            // 残り予算で末端数を打ち切る。--extend-ply で辿った局面の分は超過しうる。
            let remaining = max - cumulative;
            frontier_opts.max_leaves =
                Some(frontier_opts.max_leaves.map_or(remaining, |m| m.min(remaining)));
        }

        let dir = iter_dir(&args.work_dir, iteration);
        reject_internal_links(&dir)?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("作成できません: {}", dir.display()))?;
        let book = BookDb::read(&current_book)?;
        let frontier = compute_frontier_excluding(&book, &roots, &frontier_opts, &terminals)?;
        write_leaves(&dir.join("leaves.txt"), &frontier.leaves)?;
        write_atomic(
            &dir.join("frontier.md"),
            &frontier_report(&frontier, &frontier_opts, roots.len())?,
        )?;

        let leaf_sfens: Vec<String> = frontier.leaves.iter().map(|l| l.sfen.clone()).collect();
        let (expanded, stats) = expander.expand(&book, &leaf_sfens)?;
        let expanded_path = dir.join("expanded.db");
        expanded.write(&expanded_path)?;
        write_atomic(&dir.join("expand.md"), &expand_report(&stats, &settings)?)?;

        let book_path = dir.join("book.db");
        // 非合法手や none 行 (ラベル付けできず 0/0 のまま残った手を含む) を best に入れない。
        backprop_file_with(
            &expanded_path,
            &book_path,
            Some(&dir.join("backprop.md")),
            DrawValues::default(),
            args.merge,
            BackpropOptions {
                skip_unusable_moves: true,
                skip_unsearched_children: true,
                ..BackpropOptions::default()
            },
        )?;

        let mut summary = IterationSummary {
            all_leaves_processed: frontier.leaves.len() == frontier.stats.leaves_before_limit,
            terminal_keys: stats
                .declarations
                .iter()
                .chain(&stats.no_legal_moves)
                .map(|sfen| strip_ply(sfen).to_string())
                .collect(),
            search_settings_fingerprint: Some(search_settings_fingerprint.clone()),
            iteration,
            leaves: frontier.leaves.len(),
            new_positions: stats.new_positions,
            added_moves: stats.added_moves,
            filled_moves: stats.filled_moves,
            config: Some(config.clone()),
        };
        terminals.extend(summary.terminal_keys.iter().cloned());
        if summary.converged() {
            // 逆伝播による最善手の変更や終端の除外で、新たな末端が現れうる。
            let remaining = compute_frontier_excluding(
                &BookDb::read(&book_path)?,
                &roots,
                &frontier_opts,
                &terminals,
            )?;
            summary.all_leaves_processed = remaining.stats.leaves_before_limit == 0;
        }
        // summary.json は周の完了印なので最後に書く。
        write_atomic(&dir.join("summary.json"), &(serde_json::to_string_pretty(&summary)? + "\n"))?;
        cumulative += summary.new_positions;
        converged = summary.converged();
        current_book = book_path;
        eprintln!(
            "book_mine run: iter {iteration}: leaves={} new_positions={} added_moves={} filled_moves={} (累計追加局面 {cumulative})",
            summary.leaves, summary.new_positions, summary.added_moves, summary.filled_moves
        );
    }

    let text = std::fs::read_to_string(&current_book)
        .with_context(|| format!("読めません: {}", current_book.display()))?;
    write_atomic(&args.out, &text)
        .with_context(|| format!("書けません: {}", args.out.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";
    const KINGS: &str = "4k4/9/9/9/9/9/9/9/4K4 b - 1";

    #[test]
    fn self_check_は平手の合法手の数を確かめて通る() {
        cmd_self_check().unwrap();
    }

    type FixtureMove<'a> = (&'a str, i32, i32, u64);
    type FixtureEntry<'a> = (&'a str, &'a [FixtureMove<'a>]);

    fn after(start: &str, moves: &[&str]) -> String {
        let mut sfen = start.to_string();
        for move_usi in moves {
            sfen = child_position_after_move(&sfen, move_usi).unwrap().to_sfen();
        }
        sfen
    }

    fn flipped(sfen: &str) -> String {
        rshogi_book::flipped_key(sfen).unwrap()
    }

    #[test]
    fn review2_frontier_revisits_smaller_ply() {
        let db = book(&[(START, &[("7g7f", 50, 10, 1)])]);
        let high = format!("{} 259", strip_ply(START));
        let roots = vec![high, START.to_string()];
        let options = FrontierOpts {
            max_ply: 259,
            ..opts(SideArg::Black)
        };
        let result = compute_frontier(&db, &roots, &options).unwrap();
        assert_eq!(result.leaves.len(), 1);
        assert_eq!(result.leaves[0].sfen, after(START, &["7g7f"]));
        let again = compute_frontier(&db, &roots, &options).unwrap();
        assert_eq!(result.leaves[0].sfen, again.leaves[0].sfen);
    }

    fn book_text(entries: &[FixtureEntry<'_>]) -> String {
        let mut out = String::from(tools::book_db::BOOK_HEADER);
        out.push('\n');
        for (sfen, moves) in entries {
            out.push_str(&format!("sfen {sfen}\n"));
            for (move_usi, value, depth, count) in *moves {
                out.push_str(&format!("{move_usi} none {value} {depth} {count}\n"));
            }
        }
        out
    }

    fn book(entries: &[FixtureEntry<'_>]) -> BookDb {
        BookDb::from_reader(book_text(entries).as_bytes()).unwrap()
    }

    fn opts(side: SideArg) -> FrontierOpts {
        FrontierOpts {
            roots: PathBuf::new(),
            side,
            window: 100,
            opp_min_count: 0,
            own_eps: 0,
            max_ply: 260,
            max_depth: None,
            max_leaves: None,
        }
    }

    fn frontier(book: &BookDb, roots: &[&str], opts: &FrontierOpts) -> FrontierResult {
        let roots: Vec<String> = roots.iter().map(|s| s.to_string()).collect();
        compute_frontier(book, &roots, opts).unwrap()
    }

    fn leaf_set(result: &FrontierResult) -> BTreeSet<String> {
        result.leaves.iter().map(|l| l.sfen.clone()).collect()
    }

    #[test]
    fn review_frontier_mirrored_roots_keep_mining_role() {
        let book = book(&[(START, &[("7g7f", 100, 10, 1), ("2g2f", 50, 10, 1)])]);
        let twin = flipped(START);
        for roots in [[START, twin.as_str()], [twin.as_str(), START]] {
            let result = frontier(&book, &roots, &opts(SideArg::Black));
            let keys: BTreeSet<_> = result.leaves.iter().map(|l| canonical_key(&l.sfen)).collect();
            assert_eq!(
                keys,
                [
                    canonical_key(&after(START, &["7g7f"])),
                    canonical_key(&after(START, &["2g2f"]))
                ]
                .into()
            );
        }
    }

    fn set<const N: usize>(items: [String; N]) -> BTreeSet<String> {
        items.into_iter().collect()
    }

    #[test]
    fn frontier_own_side_follows_best_only_with_ties_and_own_eps() {
        let db = book(&[(
            START,
            &[
                ("7g7f", 50, 10, 1),
                ("5i5h", 50, 10, 1),
                ("2g2f", 30, 10, 9),
            ],
        )]);
        let a = after(START, &["7g7f"]);
        let b = after(START, &["5i5h"]);
        let c = after(START, &["2g2f"]);

        let result = frontier(&db, &[START], &opts(SideArg::Black));
        assert_eq!(leaf_set(&result), set([a.clone(), b.clone()]));
        assert!(result.leaves.iter().all(|l| l.depth == 1 && l.kind == LeafKind::OutOfBook));

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                own_eps: 20,
                ..opts(SideArg::Black)
            },
        );
        assert_eq!(leaf_set(&result), set([a, b, c]));
    }

    #[test]
    fn frontier_opponent_side_uses_window() {
        let db = book(&[(
            START,
            &[
                ("7g7f", 50, 10, 1),
                ("2g2f", -30, 10, 1),
                ("5i5h", -60, 10, 1),
            ],
        )]);
        let a = after(START, &["7g7f"]);
        let b = after(START, &["2g2f"]);

        let result = frontier(&db, &[START], &opts(SideArg::White));
        assert_eq!(leaf_set(&result), set([a.clone(), b]));

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                window: 20,
                ..opts(SideArg::White)
            },
        );
        assert_eq!(leaf_set(&result), set([a]));
    }

    #[test]
    fn frontier_opp_min_count_follows_frequent_moves_regardless_of_value() {
        let db = book(&[(
            START,
            &[
                ("7g7f", 50, 10, 1),
                ("2g2f", -300, 10, 10),
                ("5i5h", 0, 0, 7),
                ("1g1f", -300, 10, 2),
            ],
        )]);
        let base = FrontierOpts {
            window: 0,
            ..opts(SideArg::White)
        };

        let result = frontier(&db, &[START], &base);
        assert_eq!(leaf_set(&result), set([after(START, &["7g7f"])]));

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                opp_min_count: 5,
                ..base
            },
        );
        assert_eq!(
            leaf_set(&result),
            set([
                after(START, &["7g7f"]),
                after(START, &["2g2f"]),
                after(START, &["5i5h"])
            ])
        );
    }

    #[test]
    fn frontier_follows_book_position_found_by_flipped_key() {
        let child = after(START, &["7g7f"]);
        // 反転局面では後手の 3c3d が先手の 7g7f になる。
        let db = book(&[
            (START, &[("7g7f", 50, 10, 1)]),
            (&flipped(&child), &[("7g7f", 20, 10, 1)]),
        ]);

        let result = frontier(&db, &[START], &opts(SideArg::Black));

        assert_eq!(leaf_set(&result), set([after(START, &["7g7f", "3c3d"])]));
        assert_eq!(result.leaves[0].depth, 2);
    }

    #[test]
    fn frontier_terminates_on_cycles() {
        let a = KINGS.to_string();
        let b = after(&a, &["5i5h"]);
        let c = after(&a, &["5i5h", "5a5b"]);
        let d = after(&a, &["5i5h", "5a5b", "5h5i"]);
        for (exit_value, expected) in [(-500, 0usize), (20, 1)] {
            let db = book(&[
                (&a, &[("5i5h", 0, 1, 3)]),
                (&b, &[("5a5b", 0, 1, 3), ("5a4a", exit_value, 1, 2)]),
                (&c, &[("5h5i", 0, 1, 3)]),
                (&d, &[("5b5a", 0, 1, 3)]),
            ]);
            let result = frontier(&db, &[&a], &opts(SideArg::Both));
            assert_eq!(result.leaves.len(), expected, "exit={exit_value}");
            if expected == 1 {
                assert_eq!(result.leaves[0].sfen, after(&a, &["5i5h", "5a4a"]));
            }
        }
    }

    #[test]
    fn frontier_respects_max_ply_and_max_depth() {
        let c1 = after(START, &["7g7f"]);
        let leaf = after(START, &["7g7f", "3c3d"]);
        let db = book(&[
            (START, &[("7g7f", 50, 10, 1)]),
            (&c1, &[("3c3d", 10, 10, 1)]),
        ]);

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                max_ply: 3,
                ..opts(SideArg::Both)
            },
        );
        assert_eq!(leaf_set(&result), set([leaf.clone()]));
        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                max_ply: 2,
                ..opts(SideArg::Both)
            },
        );
        assert!(result.leaves.is_empty());
        assert!(result.stats.pruned_ply > 0);

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                max_depth: Some(2),
                ..opts(SideArg::Both)
            },
        );
        assert_eq!(leaf_set(&result), set([leaf]));
        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                max_depth: Some(1),
                ..opts(SideArg::Both)
            },
        );
        assert!(result.leaves.is_empty());
        assert!(result.stats.pruned_depth > 0);
    }

    #[test]
    fn frontier_max_leaves_keeps_shallowest_then_key_order() {
        let c1 = after(START, &["7g7f"]);
        let db = book(&[
            (
                START,
                &[
                    ("7g7f", 50, 10, 1),
                    ("2g2f", 50, 10, 1),
                    ("5i5h", 50, 10, 1),
                ],
            ),
            (&c1, &[("3c3d", 10, 10, 1)]),
        ]);
        let mut shallow = [after(START, &["2g2f"]), after(START, &["5i5h"])];
        shallow.sort_by(|a, b| strip_ply(a).cmp(strip_ply(b)));
        let deep = after(START, &["7g7f", "3c3d"]);

        let result = frontier(&db, &[START], &opts(SideArg::Black));
        let all: Vec<String> = result.leaves.iter().map(|l| l.sfen.clone()).collect();
        assert_eq!(all, vec![shallow[0].clone(), shallow[1].clone(), deep]);

        let result = frontier(
            &db,
            &[START],
            &FrontierOpts {
                max_leaves: Some(1),
                ..opts(SideArg::Black)
            },
        );
        assert_eq!(result.leaves.len(), 1);
        assert_eq!(result.leaves[0].sfen, shallow[0]);
        assert_eq!(result.stats.leaves_before_limit, 3);
    }

    #[test]
    fn frontier_treats_unlabeled_book_position_as_leaf() {
        let db = book(&[(START, &[("7g7f", 0, 0, 5)])]);
        let result = frontier(&db, &[START], &opts(SideArg::Both));
        assert_eq!(result.leaves.len(), 1);
        assert_eq!(result.leaves[0].sfen, START);
        assert_eq!(result.leaves[0].depth, 0);
        assert_eq!(result.leaves[0].kind, LeafKind::Unexplored);
        assert_eq!(result.stats.unexplored_before_limit, 1);
    }

    #[test]
    fn frontier_treats_value_zero_moves_normally_in_explored_position() {
        // 静的評価 (depth 0) の手や評価値 0 の手が混ざる局面は探索済みで、value 0 の手も best 候補。
        let db = book(&[(START, &[("7g7f", 0, 0, 1), ("2g2f", -30, 0, 1)])]);
        let result = frontier(&db, &[START], &opts(SideArg::Black));
        assert_eq!(leaf_set(&result), set([after(START, &["7g7f"])]));
        assert_eq!(result.stats.unexplored_before_limit, 0);
    }

    #[test]
    fn frontier_skips_illegal_book_moves_before_choosing_best() {
        // 非合法手の value が best を押さえても、合法手の中の best を辿る。
        let db = book(&[(START, &[("9a9b", 100, 10, 1), ("7g7f", 50, 10, 1)])]);
        let result = frontier(&db, &[START], &opts(SideArg::Black));
        assert_eq!(leaf_set(&result), set([after(START, &["7g7f"])]));
        assert_eq!(result.stats.illegal_moves.len(), 1);
    }

    #[test]
    fn frontier_command_writes_leaves_entered_file_and_report() {
        let dir = tempfile::tempdir().unwrap();
        let book_path = dir.path().join("book.db");
        std::fs::write(&book_path, book_text(&[])).unwrap();
        let entered_root = "4k4/9/4K4/9/9/9/9/9/9 b - 1";
        let roots_path = dir.path().join("roots.txt");
        std::fs::write(&roots_path, format!("startpos\n# comment\nsfen {entered_root}\n")).unwrap();
        let out = dir.path().join("leaves.txt");
        let report = dir.path().join("frontier.md");

        cmd_frontier(&FrontierArgs {
            book: book_path,
            opts: FrontierOpts {
                roots: roots_path,
                ..opts(SideArg::Both)
            },
            out: out.clone(),
            report: Some(report.clone()),
        })
        .unwrap();

        let leaves = std::fs::read_to_string(&out).unwrap();
        assert_eq!(leaves.lines().count(), 2);
        assert!(leaves.contains(&format!("sfen {START}\n")));
        let entered = std::fs::read_to_string(entered_path(&out)).unwrap();
        assert_eq!(entered, format!("sfen {entered_root}\n"));
        let report = std::fs::read_to_string(report).unwrap();
        assert!(report.contains("| entered-king leaves | 1 |"));
    }

    #[test]
    fn multipv_info_parsing_skips_bounds_and_converts_mate() {
        let (idx, line) = parse_multipv_info(
            "info depth 12 seldepth 20 multipv 3 score cp 45 nodes 100 pv 7g7f 3c3d 2g2f",
        )
        .unwrap();
        assert_eq!(idx, 3);
        assert_eq!(line.move_usi, "7g7f");
        assert_eq!(line.ponder.as_deref(), Some("3c3d"));
        assert_eq!((line.value, line.depth, line.mate), (45, 12, false));

        let (idx, line) = parse_multipv_info("info depth 5 score mate -3 pv 5a4a").unwrap();
        assert_eq!(idx, 1);
        assert_eq!((line.value, line.ponder.clone(), line.mate), (-29_997, None, true));

        assert!(
            parse_multipv_info("info depth 9 multipv 1 score cp 50 lowerbound pv 2g2f").is_none()
        );
        assert!(parse_multipv_info("info depth 9 nodes 100").is_none());
        assert!(parse_multipv_info("info string multipv 1 score cp 1 pv 2g2f").is_none());
        let (_, line) = parse_multipv_info("info depth 3 score cp 99999 pv 2g2f").unwrap();
        assert_eq!(line.value, MATE_CAP);

        // depth 欠落・0 は 1 として記録し、未探索の印 `value=0 depth=0` と区別する。
        let (idx, line) = parse_multipv_info("info multipv 2 score cp 0 pv 2g2f").unwrap();
        assert_eq!((idx, line.value, line.depth), (2, 0, 1));
        let (_, line) = parse_multipv_info("info depth 0 score cp 0 pv 2g2f").unwrap();
        assert_eq!(line.depth, 1);
    }

    #[test]
    fn collector_keeps_last_exact_line_per_index_and_dedups_moves() {
        let mut collector = MultiPvCollector::default();
        for line in [
            "info depth 1 multipv 1 score cp 10 pv 7g7f",
            "info depth 1 multipv 2 score cp 5 pv 2g2f",
            "info depth 2 multipv 1 score cp 30 upperbound pv 7g7f",
            "info depth 2 multipv 1 score cp 20 pv 2g2f",
            "info depth 2 multipv 2 score cp 15 pv 7g7f",
        ] {
            collector.update(line);
        }
        let lines = collector.into_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].move_usi.as_str(), lines[0].value), ("2g2f", 20));
        assert_eq!((lines[1].move_usi.as_str(), lines[1].value), ("7g7f", 15));
    }

    mod engine {
        use super::*;
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt as _;

        type Response<'a> = (&'a str, &'a str, &'a [&'a str]);

        /// 局面ごとの固定 MultiPV 応答を返す mock USI エンジン。
        ///
        /// `table.tsv` の行は `<sfen>\t<bestmove>\t<info 本体>|<info 本体>|...`。
        /// `setoption name MultiPV` の値までの行を返し、go ごとに `<multipv> <sfen>` を `log.txt` へ追記する。
        /// `info ` で始まる行はそのまま出力する (深さの揃わない最終ブロックの再現用)。
        /// `go ... searchmoves <手>` には、その手を PV 初手に持つ table の行を返す
        /// (log には `<multipv> <sfen> searchmoves <手>` を書く)。
        pub(super) struct MockEngine {
            pub(super) dir: tempfile::TempDir,
            pub(super) path: PathBuf,
        }

        impl MockEngine {
            pub(super) fn new(responses: &[Response<'_>]) -> Self {
                Self::build(responses, true, true)
            }

            /// `MultiPV` オプションを広告しない mock。
            pub(super) fn without_multipv(responses: &[Response<'_>]) -> Self {
                Self::build(responses, false, true)
            }

            /// `searchmoves` を無視して通常の最善手を返す mock。
            pub(super) fn without_searchmoves(responses: &[Response<'_>]) -> Self {
                Self::build(responses, true, false)
            }

            fn build(
                responses: &[Response<'_>],
                advertise_multipv: bool,
                searchmoves: bool,
            ) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let mut table = String::new();
                for (sfen, bestmove, lines) in responses {
                    table.push_str(&format!("{sfen}\t{bestmove}\t{}\n", lines.join("|")));
                }
                std::fs::write(dir.path().join("table.tsv"), table).unwrap();
                #[cfg(windows)]
                let path = {
                    static MOCK: std::sync::OnceLock<tempfile::TempDir> =
                        std::sync::OnceLock::new();
                    let compiled = MOCK.get_or_init(|| {
                        let dir = tempfile::tempdir().unwrap();
                        let src = dir.path().join("mock.rs");
                        std::fs::write(
                            &src,
                            include_str!("../../tests/fixtures/book_mine_mock.rs"),
                        )
                        .unwrap();
                        let result = std::process::Command::new("rustc")
                            .args(["--edition=2024", "--crate-name", "book_mine_mock"])
                            .arg(&src)
                            .arg("-o")
                            .arg(dir.path().join("mock.exe"))
                            .output()
                            .unwrap();
                        assert!(
                            result.status.success(),
                            "{}",
                            String::from_utf8_lossy(&result.stderr)
                        );
                        dir
                    });
                    let path = dir.path().join("engine.exe");
                    std::fs::copy(compiled.path().join("mock.exe"), &path).unwrap();
                    std::fs::write(
                        dir.path().join("config.txt"),
                        format!("{advertise_multipv} {searchmoves}"),
                    )
                    .unwrap();
                    path
                };
                #[cfg(unix)]
                let path = dir.path().join("engine.sh");
                #[cfg(unix)]
                {
                    let option = if advertise_multipv {
                        "option name MultiPV type spin default 1 min 1 max 800"
                    } else {
                        "option name USI_Hash type spin default 256 min 1 max 1024"
                    };
                    let script = r#"#!/bin/sh
dir=$(dirname "$0")
mpv=1
pos=
while IFS= read -r line; do
  case "$line" in
    usi) printf 'id name mock\n__OPTION__\nusiok\n' ;;
    isready) printf 'readyok\n' ;;
    "setoption name MultiPV value "*) mpv=${line##* } ;;
    "position sfen "*) pos=${line#position sfen } ;;
    *" searchmoves "*)
      sm=${line##* searchmoves }
      printf '%s %s searchmoves %s\n' "$mpv" "$pos" "$sm" >> "$dir/log.txt"
      if [ "__SEARCHMOVES__" = yes ]; then
        awk -F '\t' -v p="$pos" -v m="$sm" '
          $1 == p {
            n = split($3, a, "|")
            for (i = 1; i <= n; i++) if (index(a[i] " ", " pv " m " ") > 0) {
              if (a[i] ~ /^info /) print a[i]
              else printf "info depth 10 multipv 1 %s\n", a[i]
              printf "bestmove %s\n", m
              found = 1
              exit
            }
          }
          END { if (!found) print "bestmove resign" }' "$dir/table.tsv"
      else
        awk -F '\t' -v p="$pos" '
          $1 == p { split($3, a, "|"); printf "info depth 10 multipv 1 %s\nbestmove %s\n", a[1], $2; found = 1; exit }
          END { if (!found) print "bestmove resign" }' "$dir/table.tsv"
      fi
      ;;
    go*)
      printf '%s %s\n' "$mpv" "$pos" >> "$dir/log.txt"
      awk -F '\t' -v p="$pos" -v k="$mpv" '
        $1 == p {
          n = split($3, a, "|")
          for (i = 1; i <= n && i <= k; i++) {
            if (a[i] ~ /^info /) print a[i]
            else if (a[i] != "") printf "info depth 10 multipv %d %s\n", i, a[i]
          }
          printf "bestmove %s\n", $2
          found = 1
          exit
        }
        END { if (!found) print "bestmove resign" }' "$dir/table.tsv"
      ;;
    quit) exit 0 ;;
  esac
done
"#;
                    let script = script
                        .replace("__OPTION__", option)
                        .replace("__SEARCHMOVES__", if searchmoves { "yes" } else { "no" });
                    std::fs::write(&path, script).unwrap();
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                        .unwrap();
                }
                Self { dir, path }
            }

            pub(super) fn log(&self) -> Vec<String> {
                std::fs::read_to_string(self.dir.path().join("log.txt"))
                    .map(|text| text.lines().map(str::to_string).collect())
                    .unwrap_or_default()
            }
        }

        pub(super) fn engine_opts(engine: &MockEngine) -> EngineOpts {
            EngineOpts {
                engine: engine.path.clone(),
                engine_options: Vec::new(),
                go: "depth 10".to_string(),
                parallel: 1,
                multipv: 2,
                multipv_delta: 0,
                multipv_max: 16,
                extend_ply: 0,
            }
        }

        struct ExpandRun {
            out: String,
            report: String,
        }

        fn run_expand(
            dir: &Path,
            db: &str,
            leaves: &[&str],
            engine: EngineOpts,
            resume: bool,
            out_name: &str,
        ) -> Result<ExpandRun> {
            let book_path = dir.join("book.db");
            std::fs::write(&book_path, db).unwrap();
            let leaves_path = dir.join("leaves.txt");
            let text: String = leaves.iter().map(|s| format!("sfen {s}\n")).collect();
            std::fs::write(&leaves_path, text).unwrap();
            let out = dir.join(out_name);
            let report = dir.join(format!("{out_name}.md"));
            cmd_expand(&ExpandArgs {
                book: book_path,
                out: out.clone(),
                leaves: leaves_path,
                engine,
                journal: dir.join("journal.jsonl"),
                resume,
                report: Some(report.clone()),
            })?;
            Ok(ExpandRun {
                out: std::fs::read_to_string(out).unwrap(),
                report: std::fs::read_to_string(report).unwrap(),
            })
        }

        fn entry_block(db_text: &str, sfen: &str) -> Option<String> {
            let header = format!("sfen {sfen}\n");
            let start = db_text.find(&header)? + header.len();
            let rest = &db_text[start..];
            let end = rest.find("sfen ").unwrap_or(rest.len());
            Some(rest[..end].to_string())
        }

        #[test]
        fn expand_adds_new_position_with_multipv_moves_and_zero_count() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(
                &leaf,
                "3c3d",
                &[
                    "score cp 30 pv 3c3d 2g2f",
                    "score cp 10 pv 8c8d",
                    "score cp 5 pv 4a3b",
                ],
            )]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);

            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();

            assert_eq!(
                entry_block(&run.out, &leaf).unwrap(),
                "3c3d 2g2f 30 10 0\n8c8d none 10 10 0\n"
            );
            assert_eq!(entry_block(&run.out, START).unwrap(), "7g7f none 50 10 3\n");
            assert_eq!(engine.log(), vec![format!("2 {leaf}")]);
            assert!(run.report.contains("| new positions | 1 |"));
            rshogi_book::Book::from_bytes(run.out.as_bytes(), true).unwrap();
        }

        #[test]
        fn expand_keeps_existing_moves_of_explored_book_position_unchanged() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(
                &leaf,
                "3c3d",
                &[
                    "score cp 30 pv 3c3d",
                    "score cp 20 pv 4a3b",
                    "score cp 10 pv 8c8d",
                ],
            )]);
            let dir = tempfile::tempdir().unwrap();
            // 探索済み局面の手は value 0 / depth 0 でも更新しない。
            let db = book_text(&[(&leaf, &[("3c3d", 12, 7, 5), ("4a3b", 0, 0, 2)])]);
            let opts = EngineOpts {
                multipv: 3,
                ..engine_opts(&engine)
            };

            let run = run_expand(dir.path(), &db, &[&leaf], opts, false, "out.db").unwrap();

            assert_eq!(
                entry_block(&run.out, &leaf).unwrap(),
                "3c3d none 12 7 5\n8c8d none 10 10 0\n4a3b none 0 0 2\n"
            );
            assert!(run.report.contains("| existing positions with added moves | 1 |"));
            assert!(run.report.contains("| filled unlabeled moves | 0 |"));
        }

        #[test]
        fn expand_fills_unlabeled_moves_of_unexplored_book_position() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(
                &leaf,
                "3c3d",
                &["score cp 30 pv 3c3d 2g2f", "score cp 10 pv 8c8d"],
            )]);
            let dir = tempfile::tempdir().unwrap();
            // MultiPV の手が全て既存の未ラベル手と重なっても、次の frontier で再び未探索にならない。
            let db = book_text(&[(&leaf, &[("3c3d", 0, 0, 5), ("8c8d", 0, 0, 2)])]);

            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();

            // count と ponder は保持し、value/depth だけ埋める。
            assert_eq!(
                entry_block(&run.out, &leaf).unwrap(),
                "3c3d none 30 10 5\n8c8d none 10 10 2\n"
            );
            assert!(run.report.contains("| filled unlabeled moves | 2 |"));
            assert!(run.report.contains("| added moves | 0 |"));
            let out = BookDb::from_reader(run.out.as_bytes()).unwrap();
            let result = frontier(&out, &[&leaf], &opts(SideArg::Both));
            assert_eq!(result.stats.unexplored_before_limit, 0);
        }

        #[test]
        fn review_duplicate_existing_rows_all_get_labels() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(&leaf, "3c3d", &["score cp -50 pv 3c3d"])]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(&leaf, &[("3c3d", 0, 0, 5)]), (&leaf, &[("3c3d", 0, 0, 2)])]);
            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();
            let output = BookDb::from_reader(run.out.as_bytes()).unwrap();
            let rows = &output.entries[strip_ply(&leaf)].moves;
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|m| m.value == -50 && m.depth == 10));
            assert_eq!(rows.iter().map(|m| m.count).sum::<u64>(), 7);
        }

        #[test]
        fn review_journal_recovers_only_invalid_last_line() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(&leaf, "3c3d", &["score cp -50 pv 3c3d"])]);
            let dir = tempfile::tempdir().unwrap();
            run_expand(
                dir.path(),
                &book_text(&[]),
                &[&leaf],
                engine_opts(&engine),
                false,
                "out.db",
            )
            .unwrap();
            let path = dir.path().join("journal.jsonl");
            let valid = std::fs::read(&path).unwrap();
            let settings = SearchSettings::new(&engine_opts(&engine)).unwrap();
            for tail in [
                b"{\"key\":\"partial".as_slice(),
                b"invalid\n",
                b"\xff",
                &valid[..valid.len() - 1],
            ] {
                let mut bytes = valid.clone();
                bytes.extend_from_slice(tail);
                std::fs::write(&path, bytes).unwrap();
                assert_eq!(
                    load_journal(&path, &settings, &LockedJournal::open(&path).unwrap())
                        .unwrap()
                        .len(),
                    1
                );
                assert_eq!(std::fs::read(&path).unwrap(), valid);
                assert_eq!(
                    load_journal(&path, &settings, &LockedJournal::open(&path).unwrap())
                        .unwrap()
                        .len(),
                    1
                );
            }
            let mut corrupt = b"invalid\n".to_vec();
            corrupt.extend_from_slice(&valid);
            std::fs::write(&path, &corrupt).unwrap();
            assert!(load_journal(&path, &settings, &LockedJournal::open(&path).unwrap()).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), corrupt);
        }

        /// 既存手 3 手が全て未ラベルの局面。MultiPV 2 行は 3c3d と新手 4a3b。
        fn unexplored_fixture() -> (String, String, [&'static str; 4]) {
            let leaf = after(START, &["7g7f"]);
            let db =
                book_text(&[(&leaf, &[("3c3d", 0, 0, 5), ("8c8d", 0, 0, 2), ("9c9d", 0, 0, 1)])]);
            let lines = [
                "score cp -10 pv 3c3d",
                "score cp -20 pv 4a3b",
                "score cp -40 pv 8c8d",
                "score cp -300 pv 9c9d",
            ];
            (leaf, db, lines)
        }

        #[test]
        fn expand_labels_every_existing_move_of_unexplored_position_via_searchmoves() {
            let (leaf, db, lines) = unexplored_fixture();
            let engine = MockEngine::new(&[(&leaf, "3c3d", &lines)]);
            let dir = tempfile::tempdir().unwrap();

            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();

            // MultiPV に入らなかった既存手 8c8d / 9c9d は searchmoves で 1 手ずつ探索する。
            assert_eq!(
                engine.log(),
                vec![
                    format!("2 {leaf}"),
                    format!("1 {leaf} searchmoves 8c8d"),
                    format!("1 {leaf} searchmoves 9c9d"),
                ]
            );
            let block = entry_block(&run.out, &leaf).unwrap();
            assert_eq!(
                block,
                "3c3d none -10 10 5\n4a3b none -20 10 0\n8c8d none -40 10 2\n9c9d none -300 10 1\n"
            );
            assert!(!block.contains(" 0 0 "));
            assert!(run.report.contains("| searchmoves searches | 2 |"));

            // 0/0 の手が残らないので、frontier の best は実ラベル (-10) から決まる。
            let out = BookDb::from_reader(run.out.as_bytes()).unwrap();
            let result = frontier(&out, &[&leaf], &opts(SideArg::White));
            assert_eq!(leaf_set(&result), set([after(&leaf, &["3c3d"])]));

            // searchmoves の結果も journal から再利用する。
            let again =
                run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), true, "again.db")
                    .unwrap();
            assert_eq!(engine.log().len(), 3);
            assert_eq!(again.out, run.out);
            assert!(again.report.contains("| searchmoves journal reused | 2 |"));
        }

        #[test]
        fn expand_fails_when_engine_ignores_searchmoves() {
            let (leaf, db, lines) = unexplored_fixture();
            let engine = MockEngine::without_searchmoves(&[(&leaf, "3c3d", &lines)]);
            let dir = tempfile::tempdir().unwrap();

            let err = match run_expand(
                dir.path(),
                &db,
                &[&leaf],
                engine_opts(&engine),
                false,
                "out.db",
            ) {
                Ok(_) => panic!("searchmoves を無視したエンジンの結果が採用された"),
                Err(err) => format!("{err:#}"),
            };
            assert!(err.contains("searchmoves"), "{err}");
            assert!(!dir.path().join("out.db").exists());
        }

        #[test]
        fn expand_reports_searchmoves_result_without_pv_separately() {
            let (leaf, db, lines) = unexplored_fixture();
            // 9c9d の行が無いため、searchmoves 9c9d には info 無しの bestmove resign が返る。
            let engine = MockEngine::new(&[(&leaf, "3c3d", &lines[..3])]);
            let dir = tempfile::tempdir().unwrap();

            let err = match run_expand(
                dir.path(),
                &db,
                &[&leaf],
                engine_opts(&engine),
                false,
                "out.db",
            ) {
                Ok(_) => panic!("読み筋の無い searchmoves 結果が採用された"),
                Err(err) => format!("{err:#}"),
            };
            assert!(err.contains("読み筋が無い"), "{err}");
            assert!(!err.contains("対応していない"), "{err}");
        }

        #[test]
        fn expand_extend_ply_ignores_bestmove_without_collected_line() {
            let leaf = after(START, &["7g7f"]);
            let next = after(START, &["7g7f", "3c3d"]);
            // bestmove 9c9d の行が無い。value 最大の 3c3d を辿る。
            let engine = MockEngine::new(&[
                (&leaf, "9c9d", &["score cp 30 pv 3c3d", "score cp 10 pv 8c8d"]),
                (&next, "2g2f", &["score cp 40 pv 2g2f"]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);
            let opts = EngineOpts {
                extend_ply: 1,
                ..engine_opts(&engine)
            };

            let run = run_expand(dir.path(), &db, &[&leaf], opts, false, "out.db").unwrap();

            assert_eq!(engine.log(), vec![format!("2 {leaf}"), format!("2 {next}")]);
            assert!(entry_block(&run.out, &next).is_some());
            assert!(entry_block(&run.out, &after(START, &["7g7f", "9c9d"])).is_none());
        }

        #[test]
        fn expand_writes_moves_in_flipped_frame_for_flipped_book_hit() {
            let leaf = after(START, &["7g7f"]);
            let flipped_leaf = flipped(&leaf);
            let engine = MockEngine::new(&[(
                &leaf,
                "3c3d",
                &["score cp 30 pv 3c3d", "score cp 10 pv 8c8d"],
            )]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(&flipped_leaf, &[("7g7f", 0, 0, 5)])]);

            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();

            assert_eq!(
                entry_block(&run.out, &flipped_leaf).unwrap(),
                "7g7f none 30 10 5\n2g2f none 10 10 0\n"
            );
            assert!(entry_block(&run.out, &leaf).is_none());
        }

        #[test]
        fn expand_increases_multipv_while_kth_line_is_within_delta() {
            let leaf = after(START, &["7g7f"]);
            let lines = [
                "score cp 30 pv 3c3d",
                "score cp 20 pv 8c8d",
                "score cp 10 pv 4a3b",
                "score cp -200 pv 9c9d",
            ];
            let engine = MockEngine::new(&[(&leaf, "3c3d", &lines)]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);
            let opts = EngineOpts {
                multipv_delta: 100,
                ..engine_opts(&engine)
            };

            let run = run_expand(dir.path(), &db, &[&leaf], opts, false, "out.db").unwrap();

            assert_eq!(engine.log(), vec![format!("2 {leaf}"), format!("4 {leaf}")]);
            assert_eq!(entry_block(&run.out, &leaf).unwrap().lines().count(), 4);
            assert!(run.report.contains("| multipv extensions | 1 |"));
        }

        #[test]
        fn expand_handles_mixed_depth_final_multipv_block() {
            // go nodes で打ち切られ、1 行目だけ次の深さで更新された最終ブロック。
            // 番号順の 1 行目は bestmove だが value 最大ではない。
            let leaf = after(START, &["7g7f"]);
            let next = after(START, &["7g7f", "8c8d"]);
            let engine = MockEngine::new(&[
                (
                    &leaf,
                    "8c8d",
                    &[
                        "info depth 11 multipv 1 score cp -200 pv 8c8d",
                        "info depth 10 multipv 2 score cp 30 pv 3c3d",
                    ],
                ),
                (&next, "2g2f", &["score cp 5 pv 2g2f"]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);
            let opts = EngineOpts {
                multipv_delta: 100,
                extend_ply: 1,
                ..engine_opts(&engine)
            };

            let run = run_expand(dir.path(), &db, &[&leaf], opts, false, "out.db").unwrap();

            // 最大 30 と最小 -200 の差は delta を超えるので MultiPV を増やさない。
            assert_eq!(engine.log(), vec![format!("2 {leaf}"), format!("2 {next}")]);
            assert_eq!(
                entry_block(&run.out, &leaf).unwrap(),
                "3c3d none 30 10 0\n8c8d none -200 11 0\n"
            );
            // --extend-ply は value 最大の 3c3d ではなく bestmove の 8c8d を辿る。
            assert_eq!(entry_block(&run.out, &next).unwrap(), "2g2f none 5 10 0\n");
            assert!(run.report.contains("| bestmove not max-value line | 1 |"));
            let journal = std::fs::read_to_string(dir.path().join("journal.jsonl")).unwrap();
            assert!(journal.contains("\"bestmove\":\"8c8d\""));
        }

        #[test]
        fn expand_requires_multipv_option_unless_single_pv() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::without_multipv(&[(&leaf, "3c3d", &["score cp 30 pv 3c3d"])]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);

            let err = match run_expand(
                dir.path(),
                &db,
                &[&leaf],
                engine_opts(&engine),
                false,
                "out.db",
            ) {
                Ok(_) => panic!("MultiPV 非対応エンジンで --multipv 2 が通ってしまった"),
                Err(err) => format!("{err:#}"),
            };
            assert!(err.contains("MultiPV"), "{err}");
            assert!(engine.log().is_empty());

            let single = EngineOpts {
                multipv: 1,
                multipv_max: 1,
                ..engine_opts(&engine)
            };
            let run = run_expand(dir.path(), &db, &[&leaf], single, false, "single.db").unwrap();
            assert_eq!(entry_block(&run.out, &leaf).unwrap(), "3c3d none 30 10 0\n");
        }

        fn check_explicit_model_resume(test_name: &str, option: Option<&str>) {
            const CHILD: &str = "BOOK_MINE_DEFAULT_MODEL_CHILD";
            let identified = option == Some("eVaLdIr=eval");
            if let Some(engine_path) = std::env::var_os(CHILD) {
                let opts = EngineOpts {
                    engine: engine_path.into(),
                    engine_options: option.into_iter().map(str::to_string).collect(),
                    go: "depth 10".into(),
                    parallel: 1,
                    multipv: 2,
                    multipv_delta: 0,
                    multipv_max: 16,
                    extend_ply: 0,
                };
                let cwd = std::env::current_dir().unwrap();
                // 同一プロセスで設定を再作成しても警告は一度だけ出す。
                SearchSettings::new(&opts).unwrap();
                run_expand(&cwd, &book_text(&[]), &[START], opts, true, "out.db").unwrap();
                return;
            }
            let engine = MockEngine::new(&[(START, "7g7f", &["score cp 30 pv 7g7f"])]);
            let dir = tempfile::tempdir().unwrap();
            // 親テストの cwd は変更せず、各子プロセスに同じ作業ディレクトリを指定する。
            // cwd にモデルが存在しても、明示指定がなければ識別しない。
            std::fs::create_dir(dir.path().join("eval")).unwrap();
            std::fs::write(dir.path().join("eval/nn.bin"), "first").unwrap();
            for run in 0..3 {
                if run == 2 {
                    std::fs::write(dir.path().join("eval/nn.bin"), "other").unwrap();
                }
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", test_name, "--nocapture"])
                    .env(CHILD, &engine.path)
                    .current_dir(dir.path())
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(
                    output.status.success(),
                    "{}\n{stderr}",
                    String::from_utf8_lossy(&output.stdout)
                );
                assert_eq!(
                    stderr.matches("journal reuse across resumes is disabled").count(),
                    usize::from(!identified),
                    "{stderr}"
                );
                if !identified {
                    assert!(stderr.contains("--engine-option EvalFile=<path>"), "{stderr}");
                    assert!(stderr.contains("--engine-option EvalDir=<path>"), "{stderr}");
                }
                let expected = if identified { [1, 1, 2][run] } else { run + 1 };
                assert_eq!(engine.log().len(), expected, "run={run}");
                let journal = std::fs::read_to_string(dir.path().join("journal.jsonl")).unwrap();
                assert_eq!(journal.contains("model=unidentified;nonce="), !identified);
            }
        }

        #[test]
        fn explicit_eval_dir_content_controls_resume() {
            check_explicit_model_resume(
                "tests::engine::explicit_eval_dir_content_controls_resume",
                Some("eVaLdIr=eval"),
            );
        }

        #[test]
        fn implicit_model_never_reuses_and_warns_even_with_cwd_model() {
            check_explicit_model_resume(
                "tests::engine::implicit_model_never_reuses_and_warns_even_with_cwd_model",
                None,
            );
        }

        #[test]
        fn book_file_without_model_never_reuses_and_warns() {
            check_explicit_model_resume(
                "tests::engine::book_file_without_model_never_reuses_and_warns",
                Some("BookFile=no_book"),
            );
        }

        #[test]
        fn expand_resume_reuses_journal_and_output_is_bit_identical() {
            let l1 = after(START, &["7g7f"]);
            let l2 = after(START, &["2g2f"]);
            let engine = MockEngine::new(&[
                (&l1, "3c3d", &["score cp 30 pv 3c3d", "score cp 10 pv 8c8d"]),
                (&l2, "8c8d", &["score cp 15 pv 8c8d", "score cp -5 pv 3c3d"]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3), ("2g2f", 40, 10, 2)])]);
            let opts = EngineOpts {
                parallel: 2,
                ..engine_opts(&engine)
            };

            let first =
                run_expand(dir.path(), &db, &[&l2, &l1], opts.clone(), false, "a.db").unwrap();
            assert_eq!(engine.log().len(), 2);
            let second =
                run_expand(dir.path(), &db, &[&l1, &l2], opts.clone(), true, "b.db").unwrap();
            assert_eq!(engine.log().len(), 2, "journal 再利用時は探索しない");
            assert_eq!(first.out, second.out);
            assert!(second.report.contains("| journal reused positions | 2 |"));

            // 探索設定が変われば journal を再利用しない。
            let changed = EngineOpts {
                go: "depth 11".to_string(),
                ..opts
            };
            run_expand(dir.path(), &db, &[&l1, &l2], changed, true, "c.db").unwrap();
            assert_eq!(engine.log().len(), 4);
        }

        #[test]
        fn expand_records_declaration_win_without_adding_moves() {
            let leaf = after(START, &["7g7f"]);
            let engine = MockEngine::new(&[(&leaf, "win", &[])]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);

            let run = run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db")
                .unwrap();

            assert!(entry_block(&run.out, &leaf).is_none());
            assert!(run.report.contains("| declaration-win positions | 1 |"));
            assert!(run.report.contains(&format!("| 29999 | `{leaf}` |")));
        }

        #[test]
        fn expand_extend_ply_follows_best_move_into_new_positions() {
            let leaf = after(START, &["7g7f"]);
            let next = after(START, &["7g7f", "3c3d"]);
            let engine = MockEngine::new(&[
                (&leaf, "3c3d", &["score cp 30 pv 3c3d", "score cp 10 pv 8c8d"]),
                (&next, "2g2f", &["score cp 40 pv 2g2f"]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);
            let opts = EngineOpts {
                extend_ply: 1,
                ..engine_opts(&engine)
            };

            let run = run_expand(dir.path(), &db, &[&leaf], opts, false, "out.db").unwrap();

            assert!(entry_block(&run.out, &leaf).is_some());
            assert_eq!(entry_block(&run.out, &next).unwrap(), "2g2f none 40 10 0\n");
            assert!(run.report.contains("| new positions via extend-ply | 1 |"));
        }

        #[test]
        fn expand_search_failure_is_an_error() {
            let leaf = after(START, &["7g7f"]);
            // table に無い局面は info 無しで bestmove resign を返す。
            let engine = MockEngine::new(&[]);
            let dir = tempfile::tempdir().unwrap();
            let db = book_text(&[(START, &[("7g7f", 50, 10, 3)])]);

            let result =
                run_expand(dir.path(), &db, &[&leaf], engine_opts(&engine), false, "out.db");

            assert!(result.is_err());
            assert!(!dir.path().join("out.db").exists());
        }
    }

    mod run {
        use super::engine::{MockEngine, engine_opts};
        use super::*;

        const WHITE_27: &str =
            "K+P7/L+N+P3P2/8+P/B8/9/4s1g2/p+ns3g1+n/2l5+p/1+r2r1+b1k w 2GSNL9Psl3p 1";

        #[test]
        fn review2_declaration_does_not_exclude_colour_twin() {
            use rshogi_core::types::{EnteringKingRule, Move};
            let twin = flipped(WHITE_27);
            assert_eq!(
                position_from_sfen(WHITE_27).unwrap().declaration_win(EnteringKingRule::Point27),
                Move::WIN
            );
            assert_eq!(
                position_from_sfen(&twin).unwrap().declaration_win(EnteringKingRule::Point27),
                Move::NONE
            );
            let engine = MockEngine::new(&[(WHITE_27, "win", &[])]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\n")).unwrap();
            let args = run_args(dir.path(), &engine, 1, false);
            cmd_run(&args).unwrap();
            let summaries = completed_iterations(&args.work_dir).unwrap();
            let terminals = &summaries[0].terminal_keys;
            let result = compute_frontier_excluding(
                &book(&[]),
                &[WHITE_27.into(), twin.clone()],
                &opts(SideArg::Black),
                terminals,
            )
            .unwrap();
            assert_eq!(result.leaves.len(), 1);
            assert_eq!(strip_ply(&result.leaves[0].sfen), strip_ply(&twin));
            let mut legal = MoveList::new();
            generate_legal(&position_from_sfen(&twin).unwrap(), &mut legal);
            let mv = legal.iter().next().unwrap().to_usi();
            let twin_engine = MockEngine::new(&[(&twin, &mv, &[&format!("score cp 12 pv {mv}")])]);
            let leaves = dir.path().join("twin.txt");
            write_leaves(&leaves, &result.leaves).unwrap();
            let out = dir.path().join("twin.db");
            cmd_expand(&ExpandArgs {
                book: args.book,
                out: out.clone(),
                leaves,
                engine: engine_opts(&twin_engine),
                journal: args.work_dir.join("journal.jsonl"),
                resume: true,
                report: None,
            })
            .unwrap();
            assert_eq!(twin_engine.log().len(), 1);
            assert!(BookDb::read(&out).unwrap().find(&twin).is_some());

            // 両方を roots に置いた場合も、最初の周の反転重複排除で隠れた側を
            // 次の周で展開する。終端だけを処理した周の収束判定も検査する。
            let engine = MockEngine::new(&[
                (WHITE_27, "win", &[]),
                (&twin, &mv, &[&format!("score cp 12 pv {mv}")]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\nsfen {twin}\n"))
                .unwrap();
            let args = run_args(dir.path(), &engine, 2, false);
            cmd_run(&args).unwrap();
            assert_eq!(engine.log().len(), 2);
            assert!(BookDb::read(&args.out).unwrap().find(&twin).is_some());
        }

        #[test]
        fn review2_terminal_settings_change_researches_leaf() {
            let engine = MockEngine::new(&[(WHITE_27, "win", &[])]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\n")).unwrap();
            let mut args = run_args(dir.path(), &engine, 1, false);
            args.engine.engine_options.push("EnteringKingRule=CSARule27".into());
            cmd_run(&args).unwrap();
            assert_eq!(engine.log().len(), 1);
            args.resume = true;
            args.iterations = 2;
            args.engine.engine_options = vec!["EnteringKingRule=NoEnteringKing".into()];
            // 同じ mock binary が、宣言を無効にした次の探索では合法手を返す。
            let mut legal = MoveList::new();
            generate_legal(&position_from_sfen(WHITE_27).unwrap(), &mut legal);
            let mv = legal.iter().next().unwrap().to_usi();
            std::fs::write(
                engine.path.parent().unwrap().join("table.tsv"),
                format!("{WHITE_27}\t{mv}\tscore cp 12 pv {mv}\n"),
            )
            .unwrap();
            cmd_run(&args).unwrap();
            assert_eq!(engine.log().len(), 2, "旧設定の終端と収束を再利用しない");
            assert!(BookDb::read(&args.out).unwrap().find(WHITE_27).is_some());
        }

        #[test]
        fn review2_run_rejects_internal_output_before_search() {
            for (name, existing_parent) in [
                ("journal.jsonl", true),
                ("iter-001/summary.json", true),
                ("journal.jsonl", false),
                ("iter-001/summary.json", false),
                ("iter-001/nested/report.md", false),
            ] {
                let engine = MockEngine::new(&[]);
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
                std::fs::write(dir.path().join("roots.txt"), "").unwrap();
                let mut args = run_args(dir.path(), &engine, 1, false);
                args.out = args.work_dir.join(name);
                if existing_parent {
                    std::fs::create_dir_all(args.out.parent().unwrap()).unwrap();
                }
                args.resume = true;
                let err = cmd_run(&args).expect_err("内部成果物の上書きを拒否する");
                assert!(format!("{err:#}").contains("内部成果物"), "{err:#}");
                assert!(engine.log().is_empty());
                assert!(!args.out.exists());
                if !existing_parent {
                    assert!(!args.work_dir.exists());
                }
            }
        }

        #[test]
        fn review2_old_summary_rechecks_terminal_cache_and_frontier() {
            for carries_terminal in [false, true] {
                let engine = MockEngine::new(&[(WHITE_27, "win", &[])]);
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
                std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\n")).unwrap();
                let mut args = run_args(dir.path(), &engine, 1, false);
                cmd_run(&args).unwrap();
                let path = args.work_dir.join("iter-001/summary.json");
                let mut summary: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                summary.as_object_mut().unwrap().remove("search_settings_fingerprint");
                summary["terminal_keys"] = serde_json::json!(if carries_terminal {
                    vec![canonical_key(WHITE_27)]
                } else {
                    vec![]
                });
                std::fs::write(path, serde_json::to_vec(&summary).unwrap()).unwrap();
                std::fs::write(args.work_dir.join("journal.jsonl"), "").unwrap();
                args.resume = true;
                args.iterations = 2;
                cmd_run(&args).unwrap();
                // 終端キーがなくても、journal を失った旧収束判定は frontier で再検査する。
                assert_eq!(engine.log().len(), 2);
            }
        }

        #[test]
        fn review2_journal_live_writer_is_not_recovered() {
            let engine = MockEngine::new(&[]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), "").unwrap();
            let args = run_args(dir.path(), &engine, 1, true);
            std::fs::create_dir_all(&args.work_dir).unwrap();
            let path = args.work_dir.join("journal.jsonl");
            std::fs::write(&path, b"{\"key\":\"partial").unwrap();
            let held = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            held.try_lock().unwrap();
            let err = cmd_run(&args).expect_err("稼働中の writer を排他する");
            assert!(
                format!("{err:#}").contains("another book_mine process is using this journal"),
                "{err:#}"
            );
            assert_eq!(held.metadata().unwrap().len(), 15);
            held.unlock().unwrap();
            drop(held);
            cmd_run(&args).unwrap();
            assert!(std::fs::read(&path).unwrap().is_empty());
            let locked = LockedJournal::open(&path).unwrap();
            let second = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            assert!(second.try_lock().is_err(), "book_mine のロック中は別ハンドルも拒否する");
            drop(locked);
            second.try_lock().unwrap();
        }

        fn run_args(dir: &Path, engine: &MockEngine, iterations: usize, resume: bool) -> RunArgs {
            RunArgs {
                book: dir.join("book.db"),
                out: dir.join("final.db"),
                frontier: FrontierOpts {
                    roots: dir.join("roots.txt"),
                    ..opts(SideArg::Black)
                },
                engine: engine_opts(engine),
                iterations,
                max_new_positions: None,
                merge: MergeMode::Replace,
                work_dir: dir.join("work"),
                resume,
            }
        }

        #[test]
        fn review4_internal_file_links_are_rejected() {
            let engine = MockEngine::new(&[]);
            for artifact in [
                "iter-001/book.db",
                "journal.jsonl",
                "iter-001/expanded.db",
                "iter-001/summary.json",
                "iter-001/leaves.txt",
                "iter-001/leaves.txt.entered",
                "iter-001/frontier.md",
                "iter-001/expand.md",
                "iter-001/backprop.md",
            ] {
                let dir = tempfile::tempdir().unwrap();
                let args = run_args(dir.path(), &engine, 1, true);
                let original = book_text(&[]);
                std::fs::write(&args.book, &original).unwrap();
                std::fs::write(&args.frontier.roots, "").unwrap();
                let link = args.work_dir.join(artifact);
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                if !file_symlink(&args.book, &link) {
                    return;
                }
                let result = cmd_run(&args);
                assert_eq!(std::fs::read_to_string(&args.book).unwrap(), original, "{artifact}");
                let err = result.expect_err(artifact);
                assert!(format!("{err:#}").contains("内部成果物"), "{artifact}: {err:#}");
            }
        }

        fn file_symlink(target: &Path, link: &Path) -> bool {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, link).unwrap();
                true
            }
            #[cfg(windows)]
            {
                let output = std::process::Command::new("cmd")
                    .args(["/c", "mklink"])
                    .arg(link)
                    .arg(target)
                    .output()
                    .unwrap();
                if !output.status.success() {
                    eprintln!(
                        "SKIP: file symlink を作成できません: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                output.status.success()
            }
        }

        #[test]
        fn review4_eval_dir_symlink_content_and_broken_link() {
            let engine = MockEngine::new(&[]);
            let dir = tempfile::tempdir().unwrap();
            let model = dir.path().join("model");
            let eval = dir.path().join("eval");
            std::fs::create_dir(&eval).unwrap();
            std::fs::write(&model, "first").unwrap();
            if !file_symlink(&model, &eval.join("nn.bin")) {
                return;
            }
            let options = vec![format!("EvalDir={}", eval.display())];
            let before = engine_fingerprint(&engine.path, &options).unwrap();
            std::fs::write(&model, "other").unwrap();
            assert_ne!(before, engine_fingerprint(&engine.path, &options).unwrap());
            std::fs::remove_file(&model).unwrap();
            assert!(engine_fingerprint(&engine.path, &options).is_err());
        }

        #[test]
        fn engine_options_next_to_engine_is_rejected() {
            let engine = MockEngine::new(&[]);
            let model = engine.path.with_file_name("model");
            std::fs::write(&model, "model").unwrap();
            let options = vec![format!("EvalFile={}", model.display())];
            assert!(engine_fingerprint(&engine.path, &options).is_ok());
            std::fs::write(engine.path.with_file_name("engine_options.txt"), "USI_Hash 16")
                .unwrap();
            assert!(engine_fingerprint(&engine.path, &options).is_err());
        }

        #[test]
        fn review4_numeric_options_keep_text() {
            const CHILD: &str = "BOOK_MINE_NUMERIC_OPTIONS_CHILD";
            if std::env::var_os(CHILD).is_some() {
                let engine = std::env::current_exe().unwrap();
                assert_ne!(
                    engine_fingerprint(&engine, &["Threads=1".into()]).unwrap(),
                    engine_fingerprint(&engine, &["Threads=2".into()]).unwrap()
                );
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            for name in ["1", "2"] {
                std::fs::write(dir.path().join(name), "same").unwrap();
            }
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::run::review4_numeric_options_keep_text",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        #[test]
        fn review4_old_converged_summary_repairs_cycle_exit() {
            let b = after(KINGS, &["5i6i"]);
            let c = after(&b, &["5a6a"]);
            let d = after(&c, &["6i5i"]);
            let exit = after(KINGS, &["5i4i"]);
            let engine = MockEngine::new(&[(&exit, "5a4a", &["score cp 20 pv 5a4a"])]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("book.db"),
                book_text(&[
                    (KINGS, &[("5i6i", 100, 10, 1), ("5i4i", 50, 10, 1)]),
                    (&b, &[("5a6a", 100, 10, 1)]),
                    (&c, &[("6i5i", 100, 10, 1)]),
                    (&d, &[("6a5a", 100, 10, 1)]),
                ]),
            )
            .unwrap();
            std::fs::write(dir.path().join("roots.txt"), format!("sfen {KINGS}\n")).unwrap();
            let mut args = run_args(dir.path(), &engine, 1, false);
            cmd_run(&args).unwrap();
            let path = args.work_dir.join("iter-001/summary.json");
            let mut summary: IterationSummary =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            summary.all_leaves_processed = true;
            assert!(summary.converged());
            std::fs::write(path, serde_json::to_vec(&summary).unwrap()).unwrap();
            args.resume = true;
            args.iterations = 2;
            cmd_run(&args).unwrap();
            assert!(BookDb::read(&args.out).unwrap().find(&exit).is_some());
            assert_eq!(engine.log().len(), 1);
        }

        #[test]
        fn review4_journal_drop_unlocks_shared_description() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal.jsonl");
            let locked = LockedJournal::open(&path).unwrap();
            // fork から exec まで子が持つ open file description の複製を再現する。
            let inherited = locked.file.try_clone().unwrap();
            assert!(LockedJournal::open(&path).is_err());
            drop(locked);
            let reopened = LockedJournal::open(&path).unwrap();
            drop(inherited);
            assert!(LockedJournal::open(&path).is_err());
            drop(reopened);
            LockedJournal::open(&path).unwrap();
        }

        #[test]
        fn review4_resume_researches_pre_content_hash_journal() {
            let engine = MockEngine::new(&[(WHITE_27, "win", &[])]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\n")).unwrap();
            let mut args = run_args(dir.path(), &engine, 1, false);
            cmd_run(&args).unwrap();
            let path = args.work_dir.join("journal.jsonl");
            let mut record: JournalRecord =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            record.engine_fingerprint =
                record.engine_fingerprint.strip_prefix("content-v1\t").unwrap().to_owned();
            std::fs::write(&path, format!("{}\n", serde_json::to_string(&record).unwrap()))
                .unwrap();
            let summary_path = args.work_dir.join("iter-001/summary.json");
            let mut summary: IterationSummary =
                serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
            let mut old = SearchSettings::new(&args.engine).unwrap();
            old.fingerprint = record.engine_fingerprint;
            summary.search_settings_fingerprint = Some(old.cache_fingerprint());
            std::fs::write(summary_path, serde_json::to_vec(&summary).unwrap()).unwrap();
            args.resume = true;
            args.iterations = 2;
            cmd_run(&args).unwrap();
            assert_eq!(engine.log().len(), 2);
        }

        #[test]
        fn review3_cycle_exit_is_searched_in_run_and_resume() {
            for resume in [false, true] {
                let b = after(KINGS, &["5i6i"]);
                let c = after(&b, &["5a6a"]);
                let d = after(&c, &["6i5i"]);
                let exit = after(KINGS, &["5i4i"]);
                let engine = MockEngine::new(&[(&exit, "5a4a", &["score cp 20 pv 5a4a"])]);
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(
                    dir.path().join("book.db"),
                    book_text(&[
                        (KINGS, &[("5i6i", 100, 10, 1), ("5i4i", 50, 10, 1)]),
                        (&b, &[("5a6a", 100, 10, 1)]),
                        (&c, &[("6i5i", 100, 10, 1)]),
                        (&d, &[("6a5a", 100, 10, 1)]),
                    ]),
                )
                .unwrap();
                std::fs::write(dir.path().join("roots.txt"), format!("sfen {KINGS}\n")).unwrap();
                let mut args = run_args(dir.path(), &engine, if resume { 1 } else { 2 }, false);
                cmd_run(&args).unwrap();
                if resume {
                    args.resume = true;
                    args.iterations = 2;
                    cmd_run(&args).unwrap();
                }
                assert!(BookDb::read(&args.out).unwrap().find(&exit).is_some(), "resume={resume}");
                assert_eq!(engine.log().len(), 1);
            }
        }

        #[test]
        fn review3_model_content_controls_resume() {
            for key in ["EvalFile", "EvalDir", "LS_PROGRESS_COEFF"] {
                let engine = MockEngine::new(&[(WHITE_27, "win", &[])]);
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
                std::fs::write(dir.path().join("roots.txt"), format!("sfen {WHITE_27}\n")).unwrap();
                let mut args = run_args(dir.path(), &engine, 1, false);
                let mut paths = Vec::new();
                for name in ["model-a", "model-b"] {
                    let path = dir.path().join(name);
                    std::fs::create_dir(&path).unwrap();
                    std::fs::write(path.join("net"), b"first net").unwrap();
                    paths.push(if key == "EvalDir" {
                        path
                    } else {
                        path.join("net")
                    });
                }
                args.engine.engine_options = vec![format!("{key}={}", paths[0].display())];
                let original = SearchSettings::new(&args.engine).unwrap();
                cmd_run(&args).unwrap();
                args.engine.engine_options = vec![format!("{key}={}", paths[1].display())];
                assert_eq!(
                    original.fingerprint,
                    SearchSettings::new(&args.engine).unwrap().fingerprint
                );
                args.resume = true;
                args.iterations = 2;
                cmd_run(&args).unwrap();
                assert_eq!(engine.log().len(), 1);
                let file = if key == "EvalDir" {
                    paths[1].join("net")
                } else {
                    paths[1].clone()
                };
                std::fs::write(file, b"other net").unwrap();
                assert_ne!(
                    original.fingerprint,
                    SearchSettings::new(&args.engine).unwrap().fingerprint
                );
                cmd_run(&args).unwrap();
                assert_eq!(engine.log().len(), 2, "{key}: journal と収束キャッシュを無効化する");
            }
        }

        #[test]
        fn review3_duplicate_engine_options_are_rejected() {
            let engine = MockEngine::new(&[]);
            for values in [
                ["NoEnteringKing", "CSARule27"],
                ["CSARule27", "NoEnteringKing"],
            ] {
                for second_key in ["EnteringKingRule", "enteringkingrule"] {
                    let mut options = engine_opts(&engine);
                    options.engine_options = vec![
                        format!("EnteringKingRule={}", values[0]),
                        format!("{second_key}={}", values[1]),
                    ];
                    let err = validate_engine_opts(&options).expect_err("重複キーを拒否する");
                    assert!(err.to_string().to_lowercase().contains("enteringkingrule"));
                }
            }
        }

        #[cfg(windows)]
        #[test]
        fn review3_output_collision_ignores_windows_case() {
            let dir = tempfile::tempdir().unwrap();
            assert!(
                reject_path_collisions(&[
                    ("--out", &dir.path().join("result.db")),
                    ("--report", &dir.path().join("RESULT.DB"))
                ])
                .is_err()
            );
        }

        #[test]
        fn review3_internal_directory_link_is_rejected() {
            let dir = tempfile::tempdir().unwrap();
            let work = dir.path().join("work");
            let external = dir.path().join("external");
            std::fs::create_dir(&work).unwrap();
            std::fs::create_dir(&external).unwrap();
            let link = work.join("iter-001");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&external, &link).unwrap();
            #[cfg(windows)]
            {
                let output = std::process::Command::new("cmd")
                    .args(["/c", "mklink", "/J"])
                    .arg(&link)
                    .arg(&external)
                    .output()
                    .unwrap();
                if !output.status.success() {
                    eprintln!("SKIP: directory junction を作成できません: {output:?}");
                    return;
                }
            }
            for output in [
                link.join("summary.json"),
                external.join("summary.json"),
                external.join("nested/report.md"),
            ] {
                assert!(
                    reject_internal_artifact("--out", &output, &work).is_err(),
                    "{}",
                    output.display()
                );
            }
        }

        #[test]
        fn review_terminal_leaf_does_not_block_limited_run_or_resume() {
            let mated = "4k4/4G4/4K4/9/9/9/9/9/9 w - 1";
            assert_eq!(legal_move_count(&position_from_sfen(mated).unwrap()), 0);
            for terminal in [KINGS, mated] {
                for limit_new in [false, true] {
                    for resume in [false, true] {
                        let engine = MockEngine::new(&[
                            (terminal, "win", &[]),
                            (START, "7g7f", &["score cp 50 pv 7g7f"]),
                        ]);
                        let dir = tempfile::tempdir().unwrap();
                        std::fs::write(dir.path().join("book.db"), book_text(&[])).unwrap();
                        std::fs::write(
                            dir.path().join("roots.txt"),
                            format!("sfen {terminal}\nsfen {START}\n"),
                        )
                        .unwrap();
                        let mut args =
                            run_args(dir.path(), &engine, if resume { 1 } else { 2 }, false);
                        if limit_new {
                            args.max_new_positions = Some(1);
                        } else {
                            args.frontier.max_leaves = Some(1);
                        }
                        cmd_run(&args).unwrap();
                        if resume {
                            args.resume = true;
                            args.iterations = 2;
                            cmd_run(&args).unwrap();
                        }
                        let output = BookDb::read(&args.out).unwrap();
                        assert!(
                            output.find(START).is_some(),
                            "limit_new={limit_new}, resume={resume}"
                        );
                        let leaves =
                            std::fs::read_to_string(args.work_dir.join("iter-002/leaves.txt"))
                                .unwrap();
                        assert_eq!(leaves, format!("sfen {START}\n"));
                        assert_eq!(engine.log().len(), if terminal == mated { 1 } else { 2 });
                    }
                }
            }
        }

        #[test]
        fn run_two_iterations_writes_iter_dirs_and_resumes() {
            let l1 = after(START, &["7g7f"]);
            let l2a = after(START, &["7g7f", "3c3d"]);
            let l2b = after(START, &["7g7f", "8c8d"]);
            let engine = MockEngine::new(&[
                (&l1, "3c3d", &["score cp 20 pv 3c3d", "score cp -10 pv 8c8d"]),
                (&l2a, "2g2f", &["score cp 5 pv 2g2f"]),
                (&l2b, "2g2f", &["score cp 7 pv 2g2f"]),
            ]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("book.db"),
                book_text(&[(START, &[("7g7f", 50, 10, 1)])]),
            )
            .unwrap();
            std::fs::write(dir.path().join("roots.txt"), "startpos\n").unwrap();
            let work = dir.path().join("work");

            cmd_run(&run_args(dir.path(), &engine, 1, false)).unwrap();
            let iter1 = work.join("iter-001");
            for name in [
                "leaves.txt",
                "leaves.txt.entered",
                "frontier.md",
                "expanded.db",
                "expand.md",
                "book.db",
                "backprop.md",
                "summary.json",
            ] {
                assert!(iter1.join(name).exists(), "{name}");
            }
            assert!(!work.join("iter-002").exists());
            assert_eq!(
                std::fs::read_to_string(iter1.join("leaves.txt")).unwrap(),
                format!("sfen {l1}\n")
            );
            // replace 逆伝播で START の 7g7f は -best(l1) = -20 になる。
            let book1 = std::fs::read_to_string(iter1.join("book.db")).unwrap();
            assert!(book1.contains("7g7f none -20 10 1\n"));
            assert_eq!(engine.log().len(), 1);

            // --resume 無しで既存 work-dir は拒否する。
            assert!(cmd_run(&run_args(dir.path(), &engine, 2, false)).is_err());

            cmd_run(&run_args(dir.path(), &engine, 2, true)).unwrap();
            let iter2 = work.join("iter-002");
            let leaves2 = std::fs::read_to_string(iter2.join("leaves.txt")).unwrap();
            assert_eq!(leaves2.lines().count(), 2);
            assert!(leaves2.contains(&l2a) && leaves2.contains(&l2b));
            // 1 周目は再実行しない。
            assert_eq!(engine.log().len(), 3);
            let summary: IterationSummary =
                serde_json::from_str(&std::fs::read_to_string(iter2.join("summary.json")).unwrap())
                    .unwrap();
            assert_eq!(
                (summary.iteration, summary.leaves, summary.new_positions, summary.added_moves),
                (2, 2, 2, 2)
            );
            assert_eq!(summary.filled_moves, 0);
            assert_eq!(
                summary.config,
                Some(RunConfig::new(&run_args(dir.path(), &engine, 2, true)).unwrap())
            );
            let final_db = std::fs::read(dir.path().join("final.db")).unwrap();
            assert_eq!(final_db, std::fs::read(iter2.join("book.db")).unwrap());

            // 完了済みなら探索せずに同じ最終 book を書く。
            std::fs::remove_file(dir.path().join("final.db")).unwrap();
            cmd_run(&run_args(dir.path(), &engine, 2, true)).unwrap();
            assert_eq!(engine.log().len(), 3);
            assert_eq!(std::fs::read(dir.path().join("final.db")).unwrap(), final_db);
        }

        #[test]
        fn run_resume_rejects_changed_settings_or_input_book() {
            let l1 = after(START, &["7g7f"]);
            let engine =
                MockEngine::new(&[(&l1, "3c3d", &["score cp 20 pv 3c3d", "score cp -10 pv 8c8d"])]);
            let dir = tempfile::tempdir().unwrap();
            let book_path = dir.path().join("book.db");
            std::fs::write(&book_path, book_text(&[(START, &[("7g7f", 50, 10, 1)])])).unwrap();
            std::fs::write(dir.path().join("roots.txt"), "startpos\n").unwrap();
            cmd_run(&run_args(dir.path(), &engine, 1, false)).unwrap();

            let changed_window = RunArgs {
                frontier: FrontierOpts {
                    window: 50,
                    ..run_args(dir.path(), &engine, 2, true).frontier
                },
                ..run_args(dir.path(), &engine, 2, true)
            };
            let err = format!("{:#}", cmd_run(&changed_window).unwrap_err());
            assert!(err.contains("異なる設定"), "{err}");

            let changed_merge = RunArgs {
                merge: MergeMode::Min,
                ..run_args(dir.path(), &engine, 2, true)
            };
            assert!(cmd_run(&changed_merge).is_err());

            // 同じ内容の book を別パスに置いても再開できる (パスは比較しない)。
            let copied = dir.path().join("book_copy.db");
            std::fs::copy(&book_path, &copied).unwrap();
            let moved = RunArgs {
                book: copied,
                ..run_args(dir.path(), &engine, 1, true)
            };
            cmd_run(&moved).unwrap();

            std::fs::write(&book_path, book_text(&[(START, &[("7g7f", 40, 10, 1)])])).unwrap();
            assert!(cmd_run(&run_args(dir.path(), &engine, 2, true)).is_err());
            assert_eq!(engine.log().len(), 1);
            assert!(!dir.path().join("work/iter-002").exists());
        }

        #[test]
        fn run_resume_rejects_old_format_summary() {
            let engine = MockEngine::new(&[]);
            let dir = tempfile::tempdir().unwrap();
            let book = book_text(&[(START, &[("7g7f", 50, 10, 1)])]);
            std::fs::write(dir.path().join("book.db"), &book).unwrap();
            std::fs::write(dir.path().join("roots.txt"), "startpos\n").unwrap();
            let iter1 = dir.path().join("work/iter-001");
            std::fs::create_dir_all(&iter1).unwrap();
            std::fs::write(iter1.join("book.db"), &book).unwrap();
            std::fs::write(
                iter1.join("summary.json"),
                r#"{"iteration":1,"leaves":1,"new_positions":1,"added_moves":2}"#,
            )
            .unwrap();

            let err =
                format!("{:#}", cmd_run(&run_args(dir.path(), &engine, 2, true)).unwrap_err());
            assert!(err.contains("旧形式"), "{err}");
            assert!(engine.log().is_empty());
        }

        #[test]
        fn run_backprop_ignores_illegal_zero_rows_for_node_best() {
            let c1 = after(START, &["7g7f"]);
            let l2 = after(START, &["7g7f", "3c3d"]);
            let engine = MockEngine::new(&[(&l2, "2g2f", &["score cp 20 pv 2g2f"])]);
            let dir = tempfile::tempdir().unwrap();
            // c1 の非合法手 5e5d (0/0) が best に入ると START の 7g7f が 0 に潰れる。
            std::fs::write(
                dir.path().join("book.db"),
                book_text(&[
                    (START, &[("7g7f", 50, 10, 1)]),
                    (&c1, &[("3c3d", -50, 10, 3), ("5e5d", 0, 0, 1)]),
                ]),
            )
            .unwrap();
            std::fs::write(dir.path().join("roots.txt"), "startpos\n").unwrap();

            cmd_run(&run_args(dir.path(), &engine, 1, false)).unwrap();

            let book = std::fs::read_to_string(dir.path().join("work/iter-001/book.db")).unwrap();
            // l2 の best 20 → c1 の 3c3d は -20 → START の 7g7f は 20。
            assert!(book.contains("3c3d none -20 10 3\n"), "{book}");
            assert!(book.contains("7g7f none 20 10 1\n"), "{book}");
            // 非合法行は値を変えずに残す。
            assert!(book.contains("5e5d none 0 0 1\n"), "{book}");
        }

        #[test]
        fn run_stops_at_max_new_positions() {
            let l1 = after(START, &["7g7f"]);
            let engine =
                MockEngine::new(&[(&l1, "3c3d", &["score cp 20 pv 3c3d", "score cp -10 pv 8c8d"])]);
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("book.db"),
                book_text(&[(START, &[("7g7f", 50, 10, 1)])]),
            )
            .unwrap();
            std::fs::write(dir.path().join("roots.txt"), "startpos\n").unwrap();

            let args = RunArgs {
                max_new_positions: Some(1),
                ..run_args(dir.path(), &engine, 3, false)
            };
            cmd_run(&args).unwrap();

            assert!(dir.path().join("work/iter-001/summary.json").exists());
            assert!(!dir.path().join("work/iter-002").exists());
            assert_eq!(engine.log().len(), 1);
        }
    }
}
