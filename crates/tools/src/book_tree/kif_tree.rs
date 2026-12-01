use super::export::files;
use crate::book_db::{legal_usi_move, strip_ply};
use crate::kif::{HIRATE_HEADER, eval_score_comment, move_text, score_for_black};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use rshogi_book::Book;
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::PathBuf;

pub(super) const DEFAULT_MAX_NODES: usize = 2000;
const MAX_PLY: usize = 1024;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum Own {
    B,
    W,
}

impl Own {
    pub(super) fn color(self) -> Color {
        match self {
            Self::B => Color::Black,
            Self::W => Color::White,
        }
    }
}

#[derive(Args, Debug)]
pub(super) struct KifTreeArgs {
    /// 手数を除いた SFEN 順に並んだ YaneuraOu 形式の定跡 DB
    #[arg(long)]
    db: PathBuf,
    /// 初期局面から根までの手順 (USI を空白区切り)
    #[arg(long)]
    moves: String,
    /// 自分の側
    #[arg(long, value_enum)]
    own: Own,
    /// 残す出口の値の下限 (自分の側から)
    #[arg(long, allow_negative_numbers = true)]
    exit_at_least: i64,
    /// 行き先が DB に無い相手の候補手も出口に含める
    #[arg(long)]
    include_unexpanded_replies: bool,
    /// 初期局面と根までの手順を含む、出力ノード数の上限
    #[arg(long, default_value_t = DEFAULT_MAX_NODES)]
    max_nodes: usize,
    /// UTF-8 の変化つき KIF の出力先
    #[arg(long)]
    out: PathBuf,
    /// 既存の出力を置き換える
    #[arg(long)]
    force: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Played {
    pub(super) mv: Move,
    pub(super) value_black: Option<i64>,
}

pub(super) struct Node {
    pub(super) played: Played,
    pub(super) children: Vec<usize>,
    pub(super) exit: Option<ExitReason>,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ExitReason {
    OwnLeaf,
    OpponentNoContinuation,
    UnexpandedReply,
}

struct Frame {
    played: Option<Played>,
    pending: std::vec::IntoIter<(String, Option<i32>)>,
    children: Vec<usize>,
    has_candidates: bool,
    followed_move: bool,
}

impl Frame {
    fn new(mut moves: Vec<(String, Option<i32>)>, own_turn: bool, played: Option<Played>) -> Self {
        moves.sort_unstable_by(|(usi_a, value_a), (usi_b, value_b)| {
            value_b.cmp(value_a).then_with(|| usi_a.cmp(usi_b))
        });
        // 手数違いの SFEN を統合した DB では、同じ出口の手が重複し得る。
        let mut seen = HashSet::new();
        moves.retain(|(usi, _)| seen.insert(usi.clone()));
        if own_turn {
            moves.truncate(1);
        }
        Self {
            played,
            has_candidates: !moves.is_empty(),
            followed_move: false,
            pending: moves.into_iter(),
            children: Vec::new(),
        }
    }
}

pub(super) struct Tree {
    pub(super) prefix: Vec<Played>,
    pub(super) children: Vec<usize>,
    pub(super) nodes: Vec<Node>,
    exit_counts: BTreeMap<i64, usize>,
    root_exit: Option<i64>,
    pub(super) root_reason: Option<ExitReason>,
    longest: usize,
}

fn hirate() -> Position {
    let mut pos = Position::new();
    pos.set_hirate();
    pos
}

fn play(pos: &mut Position, mv: Move) {
    let gives_check = pos.gives_check(mv);
    pos.do_move(mv, gives_check);
}

pub(super) fn checked_move(pos: &Position, usi: &str) -> Result<Move> {
    let mv = legal_usi_move(pos, usi)?;
    ensure!(!mv.is_pass(), "パスは指し手にできません: {usi}");
    Ok(mv)
}

fn collect_tree(
    db: &Book,
    moves: &str,
    own: Color,
    at_least: i64,
    include_unexpanded_replies: bool,
) -> Result<Tree> {
    walk(moves, own, Some(at_least), include_unexpanded_replies, |key| {
        Ok(db
            .entry_moves(key)?
            .into_iter()
            .map(|mv| (mv.move_usi, Some(mv.value)))
            .collect())
    })
}

pub(super) fn walk(
    moves: &str,
    own: Color,
    at_least: Option<i64>,
    include_unexpanded_replies: bool,
    mut lookup: impl FnMut(&str) -> Result<Vec<(String, Option<i32>)>>,
) -> Result<Tree> {
    let mut pos = hirate();
    let mut key = strip_ply(&pos.to_sfen()).to_owned();
    let mut seen = HashSet::new();
    let mut prefix = Vec::new();
    for (i, usi) in moves.split_whitespace().enumerate() {
        let ply = i + 1;
        ensure!(seen.insert(key.clone()), "--moves の {ply} 手目の前に同じ局面へ戻りました");
        let mv = checked_move(&pos, usi).with_context(|| format!("--moves の {ply} 手目"))?;
        let value = lookup(&key)?
            .into_iter()
            .filter(|(candidate, _)| candidate == usi)
            .map(|(_, value)| value)
            .max()
            .with_context(|| format!("--moves の {ply} 手目 {usi} の評価値が DB にありません"))?;
        prefix.push(Played {
            mv,
            value_black: value.map(|v| score_for_black(pos.side_to_move(), v)),
        });
        play(&mut pos, mv);
        key = strip_ply(&pos.to_sfen()).to_owned();
    }
    let own_root = pos.side_to_move() == own;
    let root = Frame::new(lookup(&key)?, own_root, None);
    if root.has_candidates {
        ensure!(seen.insert(key), "--moves の根が途中の局面と重複しています");
    }

    // 絞り込み前の手順も深くなり得るため、呼び出しスタックに依存しない。
    let mut frames = vec![root];
    let mut nodes = Vec::new();
    let mut exit_counts = BTreeMap::new();
    let mut root_exit = None;
    let mut root_reason = None;
    let mut longest = prefix.len();
    let children = loop {
        let ply = prefix.len() + frames.len();
        let frame = frames.last_mut().context("探索する局面がありません")?;
        if let Some((usi, value)) = frame.pending.next() {
            let mv =
                checked_move(&pos, &usi).with_context(|| format!("DB の {ply} 手目: {usi}"))?;
            let mover = pos.side_to_move();
            let played = Played {
                mv,
                value_black: value.map(|v| score_for_black(mover, v)),
            };
            play(&mut pos, mv);
            let sfen = pos.to_sfen();
            let key = strip_ply(&sfen);
            let entries = lookup(key)?;
            // 次に辿れる手がないので、指し手のない登録局面も未登録と同じ扱いにする。
            if entries.is_empty() && mover != own && !include_unexpanded_replies {
                pos.undo_move(mv);
                continue;
            }
            // 合流で枝を外す場合も、行き先がある手として扱う。
            frame.followed_move = true;
            let child = Frame::new(entries, mover != own, Some(played));
            if !child.has_candidates || seen.insert(key.to_owned()) {
                frames.push(child);
            } else {
                pos.undo_move(mv);
            }
        } else {
            let frame = frames.pop().context("探索を終えた局面がありません")?;
            let mut exit = None;
            if !frame.followed_move {
                // 出口は到達した手順ごとに評価するため、訪問済みから外す。
                if frame.has_candidates {
                    seen.remove(strip_ply(&pos.to_sfen()));
                }
                let arrival = frame.played.or_else(|| {
                    if own_root || include_unexpanded_replies {
                        None
                    } else {
                        prefix.last().copied()
                    }
                });
                if let Some(arrival) = arrival {
                    let value_own =
                        arrival.value_black.map(|v| if own == Color::Black { v } else { -v });
                    if at_least.is_none_or(|limit| value_own.is_some_and(|v| v >= limit)) {
                        if let Some(v) = value_own {
                            *exit_counts.entry(v).or_default() += 1;
                        }
                        exit = Some(if pos.side_to_move() == own {
                            ExitReason::UnexpandedReply
                        } else if frame.has_candidates {
                            ExitReason::OpponentNoContinuation
                        } else {
                            ExitReason::OwnLeaf
                        });
                        if frame.played.is_none() {
                            root_exit = arrival.value_black;
                            root_reason = exit;
                        }
                    }
                }
            }
            let Some(played) = frame.played else {
                break frame.children;
            };
            pos.undo_move(played.mv);
            if at_least.is_none() || exit.is_some() || !frame.children.is_empty() {
                let parent = frames.last_mut().context("親局面がありません")?;
                longest = longest.max(ply - 1);
                parent.children.push(nodes.len());
                nodes.push(Node {
                    played,
                    exit,
                    children: frame.children,
                });
            }
        }
    };
    Ok(Tree {
        prefix,
        children,
        nodes,
        exit_counts,
        root_exit,
        root_reason,
        longest,
    })
}

impl Tree {
    pub(super) fn node_count(&self) -> usize {
        // 研究ノートと同じく、初期局面を 1 と数え、共通の手は 1 回だけ数える。
        1 + self.prefix.len() + self.nodes.len()
    }

    pub(super) fn check_limits(&self, max_nodes: usize) -> Result<()> {
        let count = self.node_count();
        let longest = self.longest;
        ensure!(
            count <= max_nodes && longest <= MAX_PLY,
            "出力上限を超えました。ノード数 {count} (上限 {max_nodes})、最長 {longest} 手 (上限 {MAX_PLY})"
        );
        Ok(())
    }

    fn render(&self) -> Result<Vec<u8>> {
        let mut bytes = HIRATE_HEADER.as_bytes().to_vec();
        let mut pos = hirate();
        let mut path = Vec::new();
        for played in &self.prefix {
            write_move(&mut bytes, &mut pos, &mut path, played, false)?;
        }
        if let Some(value) = self.root_exit {
            writeln!(bytes, "*出口 {value}")?;
        }

        let mut variations = Vec::new();
        let mut children = self.children.as_slice();
        loop {
            while let Some((&first, rest)) = children.split_first() {
                // 直前の手順から分岐元へ戻れるよう、同じ線の深い分岐から先に書く。
                variations.extend(
                    rest.iter()
                        .enumerate()
                        .rev()
                        .map(|(i, &id)| (path.len(), id, i + 1 < rest.len())),
                );
                children =
                    self.write_node(&mut bytes, &mut pos, &mut path, first, !rest.is_empty())?;
            }
            let Some((parent_ply, id, has_variation)) = variations.pop() else {
                break;
            };
            for mv in path.drain(parent_ply..).rev() {
                pos.undo_move(mv);
            }
            writeln!(bytes, "\n変化：{}手", parent_ply + 1)?;
            children = self.write_node(&mut bytes, &mut pos, &mut path, id, has_variation)?;
        }
        Ok(bytes)
    }

    fn write_node(
        &self,
        bytes: &mut Vec<u8>,
        pos: &mut Position,
        path: &mut Vec<Move>,
        id: usize,
        has_variation: bool,
    ) -> Result<&[usize]> {
        let node = &self.nodes[id];
        write_move(bytes, pos, path, &node.played, has_variation)?;
        if node.children.is_empty() {
            writeln!(
                bytes,
                "*出口 {}",
                node.played.value_black.context("出口の評価値がありません")?
            )?;
        }
        Ok(&node.children)
    }

    fn summarize(&self, at_least: i64, stdout: &mut impl Write) -> Result<()> {
        let lines = self.exit_counts.values().sum::<usize>();
        writeln!(stdout, "残した線の数\t{lines}")?;
        writeln!(stdout, "出口の値の下限 (自分の側)\t線の数")?;
        if !self.exit_counts.contains_key(&at_least) {
            writeln!(stdout, "{at_least}\t{lines}")?;
        }
        let mut count = lines;
        for (&value, &n) in &self.exit_counts {
            writeln!(stdout, "{value}\t{count}")?;
            count -= n;
        }
        writeln!(stdout, "書いた手の数\t{}", self.node_count() - 1)?;
        writeln!(stdout, "ノード数 (初期局面を含む)\t{}", self.node_count())?;
        writeln!(stdout, "最長の手順\t{}", self.longest)?;
        Ok(())
    }
}

fn write_move(
    bytes: &mut Vec<u8>,
    pos: &mut Position,
    path: &mut Vec<Move>,
    played: &Played,
    has_variation: bool,
) -> Result<()> {
    let ply = path.len() + 1;
    let previous_dest = path.last().map(|mv| mv.to());
    let text = move_text(pos, played.mv, previous_dest);
    let variation_marker = if has_variation { "+" } else { "" };
    writeln!(bytes, "{ply:>4} {text}{variation_marker}")?;
    writeln!(
        bytes,
        "{}",
        eval_score_comment(played.value_black.context("指し手の評価値がありません")?)
    )?;
    play(pos, played.mv);
    path.push(played.mv);
    Ok(())
}

pub(super) fn run(args: KifTreeArgs) -> Result<()> {
    run_to(args, &mut std::io::stdout().lock())
}

fn run_to(args: KifTreeArgs, stdout: &mut impl Write) -> Result<()> {
    let outputs = std::slice::from_ref(&args.out);
    let inputs = std::slice::from_ref(&args.db);
    files::guard(outputs, inputs, args.force)?;
    // 入力全体に比例する索引は持たず、探索中の枝の候補手と訪問済みキー、絞り込んだ木を保持する。
    let db = Book::open_on_the_fly(&args.db, true)
        .with_context(|| format!("定跡を開けません: {}", args.db.display()))?;
    let tree = collect_tree(
        &db,
        &args.moves,
        args.own.color(),
        args.exit_at_least,
        args.include_unexpanded_replies,
    )?;
    tree.check_limits(args.max_nodes)?;
    files::write(outputs, inputs, args.force, &[tree.render()?])?;
    tree.summarize(args.exit_at_least, stdout)
}

#[cfg(test)]
mod tests;
