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

const MAX_PLY: usize = 1024;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Own {
    B,
    W,
}

impl Own {
    fn color(self) -> Color {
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
    /// 初期局面と根までの手順を含む、出力ノード数の上限
    #[arg(long, default_value_t = 2000)]
    max_nodes: usize,
    /// UTF-8 の変化つき KIF の出力先
    #[arg(long)]
    out: PathBuf,
    /// 既存の出力を置き換える
    #[arg(long)]
    force: bool,
}

#[derive(Clone, Copy)]
struct Played {
    mv: Move,
    value_black: i64,
}

struct Node {
    played: Played,
    children: Vec<usize>,
}

struct Frame {
    played: Option<Played>,
    pending: std::vec::IntoIter<(String, i32)>,
    children: Vec<usize>,
}

impl Frame {
    fn new(
        db: &Book,
        pos: &Position,
        key: &str,
        own: Color,
        played: Option<Played>,
    ) -> Result<Self> {
        let mut moves: Vec<_> =
            db.entry_moves(key)?.into_iter().map(|mv| (mv.move_usi, mv.value)).collect();
        moves.sort_unstable_by(|(usi_a, value_a), (usi_b, value_b)| {
            value_b.cmp(value_a).then_with(|| usi_a.cmp(usi_b))
        });
        // 手数違いの SFEN を統合した DB では、同じ出口の手が重複し得る。
        let mut seen = HashSet::new();
        moves.retain(|(usi, _)| seen.insert(usi.clone()));
        if pos.side_to_move() == own {
            moves.truncate(1);
        }
        Ok(Self {
            played,
            pending: moves.into_iter(),
            children: Vec::new(),
        })
    }
}

struct Tree {
    prefix: Vec<Played>,
    children: Vec<usize>,
    nodes: Vec<Node>,
    exit_counts: BTreeMap<i64, usize>,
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

fn checked_move(pos: &Position, usi: &str) -> Result<Move> {
    let mv = legal_usi_move(pos, usi)?;
    ensure!(!mv.is_pass(), "パスは指し手にできません: {usi}");
    Ok(mv)
}

fn collect_tree(db: &Book, moves: &str, own: Color, at_least: i64) -> Result<Tree> {
    let mut pos = hirate();
    let mut key = strip_ply(&pos.to_sfen()).to_owned();
    let mut seen = HashSet::new();
    let mut prefix = Vec::new();
    for (i, usi) in moves.split_whitespace().enumerate() {
        let ply = i + 1;
        ensure!(seen.insert(key.clone()), "--moves の {ply} 手目の前に同じ局面へ戻りました");
        let mv = checked_move(&pos, usi).with_context(|| format!("--moves の {ply} 手目"))?;
        let value = db
            .entry_moves(&key)?
            .into_iter()
            .filter(|mv| mv.move_usi == usi)
            .map(|mv| mv.value)
            .max()
            .with_context(|| format!("--moves の {ply} 手目 {usi} の評価値が DB にありません"))?;
        prefix.push(Played {
            mv,
            value_black: score_for_black(pos.side_to_move(), value),
        });
        play(&mut pos, mv);
        key = strip_ply(&pos.to_sfen()).to_owned();
    }
    let root = Frame::new(db, &pos, &key, own, None)?;
    if !root.pending.as_slice().is_empty() {
        ensure!(seen.insert(key), "--moves の根が途中の局面と重複しています");
    }

    // 絞り込み前の手順も深くなり得るため、呼び出しスタックに依存しない。
    let mut frames = vec![root];
    let mut nodes = Vec::new();
    let mut exit_counts = BTreeMap::new();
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
                value_black: score_for_black(mover, value),
            };
            play(&mut pos, mv);
            let sfen = pos.to_sfen();
            let key = strip_ply(&sfen);
            let child = Frame::new(db, &pos, key, own, Some(played))?;
            // 出口の値はそこへ指した手で決まるため、展開する局面だけを訪問済みにする。
            if !child.pending.as_slice().is_empty() {
                if seen.insert(key.to_owned()) {
                    frames.push(child);
                    continue;
                }
            } else {
                let value_own = if own == Color::Black {
                    played.value_black
                } else {
                    -played.value_black
                };
                if value_own >= at_least {
                    *exit_counts.entry(value_own).or_default() += 1;
                    longest = longest.max(ply);
                    frame.children.push(nodes.len());
                    nodes.push(Node {
                        played,
                        children: Vec::new(),
                    });
                }
            }
            pos.undo_move(mv);
        } else {
            let frame = frames.pop().context("探索を終えた局面がありません")?;
            let Some(played) = frame.played else {
                break frame.children;
            };
            pos.undo_move(played.mv);
            if !frame.children.is_empty() {
                let parent = frames.last_mut().context("親局面がありません")?;
                parent.children.push(nodes.len());
                nodes.push(Node {
                    played,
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
        longest,
    })
}

impl Tree {
    fn node_count(&self) -> usize {
        // 研究ノートと同じく、初期局面を 1 と数え、共通の手は 1 回だけ数える。
        1 + self.prefix.len() + self.nodes.len()
    }

    fn check_limits(&self, max_nodes: usize) -> Result<()> {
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
            writeln!(bytes, "*出口 {}", node.played.value_black)?;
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
    writeln!(bytes, "{}", eval_score_comment(played.value_black))?;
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
    let tree = collect_tree(&db, &args.moves, args.own.color(), args.exit_at_least)?;
    tree.check_limits(args.max_nodes)?;
    files::write(outputs, inputs, args.force, &[tree.render()?])?;
    tree.summarize(args.exit_at_least, stdout)
}

#[cfg(test)]
mod tests;
