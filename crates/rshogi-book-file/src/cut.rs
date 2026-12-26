//! 定跡の一部を切り出す。
//!
//! 始めの局面から 1 手ずつ、条件に合う手の先を広げる。同じ手数の局面はファイルの順にまとめて引き、
//! 載っていなかったものだけを、反転した局面でもう一度まとめて引く。

use std::collections::HashMap;

use rshogi_core::position::Position;
use rshogi_core::types::Color;

use crate::book::probes::Probes;
use crate::book::{Entry, Row};
use crate::error::{Error, Observer, Phase, Result, report};
use crate::key::{Board, Key};
use crate::layer::Overlay;
use crate::source::ReadAt;

/// 進み具合を伝える間隔 (引いた局面の数)。
const REPORT_INTERVAL: u64 = 256;

/// 切り出す範囲。既定値は、着ける局面の全部。
///
/// 反転した局面は同じ局面とみなすので、両方の向きで載っている局面は片方だけが入る。もう片方の値が違うと、
/// 切り出した定跡の評価値は、解き直すまで手の先と合わない。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Conditions {
    /// 先手番・後手番の局面で広げる手の、最善の手からの点差の上限。`None` なら全部の手を広げる。値の無い手は
    /// [`Row::value`](crate::book::Row::value) の値で比べる。定跡のままなら 0 で、伝え直した値を重ねた後は、同じ値の手が
    /// 並ぶと 1 下がって -1 のことがある。
    ///
    /// 手番は始めの局面から指し進めたときのもので、定跡に反転した向きで載っている局面でも変わらない。
    pub margins: [Option<u32>; 2],
    /// 始めの局面からの手数の上限。
    pub max_plies: Option<u32>,
    /// 局面数の上限。上限に届いた手数の局面は、そのままの向きで載っているもの、反転した向きで載っているものの
    /// 順に、それぞれ定跡のファイルで前にあるものから採る。足した分だけにある局面は、その後になる。
    pub max_positions: Option<usize>,
}

/// 切り出した結果。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Cut {
    /// 切り出した局面。鍵の昇順。向きは定跡に載っているもので、広げなかった手も持つ。
    ///
    /// [`write_entries`](crate::write::write_entries) で、どちらの形式にも書ける。`.db` の値が `.ybb` に入らなければ
    /// [`Error::OutOfRange`] になる。
    pub entries: Vec<Entry>,
    /// 切り出しの末端。
    pub ends: Ends,
}

/// 始めの局面と、切り出した局面から広げた手の行き先のうち、切り出しに入らなかった局面の数。反転した局面は同じ
/// 局面と数える。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Ends {
    /// 定跡に載っていない。
    pub outside: u64,
    /// 手数の上限を越える。定跡にあるかは調べていない。
    pub ply_limit: u64,
    /// 局面数の上限に届いたので調べていない。
    pub position_limit: u64,
    /// 途中で止めたので調べていない。最後まで進めれば 0。
    pub unfinished: u64,
}

/// 切り出しの途中の状態。
///
/// [`Cutter::run`] が中止や読み取りの失敗で止まっても、もう一度呼べば続きから進む。
/// [`Cutter::finish`] は、いつ呼んでもそこまでの結果を返す。
pub struct Cutter<'a, S> {
    overlay: &'a Overlay<'a, S>,
    conditions: Conditions,
    /// 着いた局面の番号。反転した局面と鍵の小さいほうで引く。
    ids: HashMap<Key, u32>,
    nodes: Vec<Node>,
    entries: Vec<Entry>,
    outside: u64,
    ply_limit: u64,
    /// 今引いている局面。`cursor` より前は引き終えた。
    queue: Probes<Reached>,
    cursor: usize,
    /// 始めからの、引いた局面の数。
    probed: u64,
    /// `queue` は反転した局面か。
    flipped: bool,
    /// `queue` のうち載っていなかった局面を反転したもの。
    retry: Probes<Reached>,
    /// 次に広げる局面と、始めの局面からの手数。
    next: Probes<Reached>,
    next_ply: u32,
    position: Position,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    state: State,
    /// 先手番・後手番の局面として着いたか。
    reached: [bool; 2],
}

#[derive(Clone, Copy, Debug)]
enum State {
    /// まだ引いていない。
    Waiting,
    Outside,
    /// [`Cutter::entries`] での番号。
    Inside(u32),
}

/// 着いた局面の番号と、着いたときの手番。
#[derive(Clone, Copy, Debug)]
struct Reached {
    node: u32,
    side: Color,
}

impl<'a, S: ReadAt> Cutter<'a, S> {
    /// `starts` から切り出す準備をする。
    pub fn new(
        overlay: &'a Overlay<'a, S>,
        starts: &[Key],
        conditions: Conditions,
    ) -> Result<Self> {
        let probes = || Probes::new(overlay.book.format());
        let mut cutter = Self {
            overlay,
            conditions,
            ids: HashMap::new(),
            nodes: Vec::new(),
            entries: Vec::new(),
            outside: 0,
            ply_limit: 0,
            queue: probes(),
            cursor: 0,
            probed: 0,
            flipped: false,
            retry: probes(),
            next: probes(),
            next_ply: 0,
            position: Position::new(),
        };
        for start in starts {
            let board = start.board()?;
            cutter.reach(&board, board.turn)?;
        }
        Ok(cutter)
    }

    /// 条件の範囲を広げ終えるか、局面数の上限に届くまで進める。
    ///
    /// 進み具合の `done` は切り出した局面の数。止めるよう返されると [`Error::Cancelled`] になる。
    pub fn run(&mut self, observer: &mut Observer<'_>) -> Result<()> {
        while !self.is_full() {
            if self.cursor == self.queue.len() {
                if !self.start_next() {
                    break;
                }
                continue;
            }
            // 失敗したら `cursor` を進めずに返し、次に同じ局面からやり直す。
            self.visit()?;
            self.cursor += 1;
            self.probed += 1;
            if self.probed.is_multiple_of(REPORT_INTERVAL) {
                report(observer, Phase::Cut, self.entries.len() as u64, 0)?;
            }
        }
        Ok(())
    }

    /// ここまでに切り出した結果。
    pub fn finish(self) -> Cut {
        let waiting = (self.nodes.len() - self.entries.len()) as u64 - self.outside;
        let rest = waiting - self.ply_limit;
        let (position_limit, unfinished) = if self.is_full() { (rest, 0) } else { (0, rest) };
        let mut entries = self.entries;
        entries.sort_unstable_by_key(|entry| entry.key);
        Cut {
            entries,
            ends: Ends {
                outside: self.outside,
                ply_limit: self.ply_limit,
                position_limit,
                unfinished,
            },
        }
    }

    fn is_full(&self) -> bool {
        self.conditions.max_positions.is_some_and(|max| self.entries.len() >= max)
    }

    /// 次にまとめて引く局面を `queue` に移す。もう無ければ `false`。
    fn start_next(&mut self) -> bool {
        self.flipped = self.retry.len() > 0;
        if self.flipped {
            std::mem::swap(&mut self.queue, &mut self.retry);
            self.retry.clear();
        } else {
            std::mem::swap(&mut self.queue, &mut self.next);
            self.next.clear();
            self.next_ply += 1;
        }
        self.cursor = 0;
        self.queue.sort();
        self.queue.len() > 0
    }

    /// `queue` の `cursor` の局面を引いて広げる。
    fn visit(&mut self) -> Result<()> {
        let (sort_key, reached) = self.queue.get(self.cursor);
        let node = reached.node as usize;
        let index = match self.nodes[node].state {
            State::Outside => return Ok(()),
            State::Inside(index) => index,
            State::Waiting => {
                let entry = match self.overlay.book.find_sorted(sort_key)? {
                    Some(mut entry) => {
                        self.overlay.add_rows(&mut entry)?;
                        entry
                    }
                    None => {
                        let board = self.queue.board(self.cursor)?;
                        if !self.flipped {
                            return self.retry.push(&board.flipped(), reached);
                        }
                        let Overlay { book, layer, .. } = *self.overlay;
                        let Some(added) = layer.find_either(book, &board.key()?)? else {
                            self.nodes[node].state = State::Outside;
                            self.outside += 1;
                            return Ok(());
                        };
                        let mut entry = added.recorded()?;
                        self.overlay.revalue(&mut entry);
                        entry
                    }
                };
                let index = self.entries.len() as u32;
                self.entries.push(entry);
                self.nodes[node].state = State::Inside(index);
                index
            }
        };
        self.expand(index as usize, reached.side)
    }

    /// 切り出した局面の、点差の範囲の手を進める。
    fn expand(&mut self, index: usize, side: Color) -> Result<()> {
        let entry = &self.entries[index];
        let board = entry.key.board()?;
        board.set_position(&mut self.position)?;
        let legal = |row: &&Row| row.mv.legal(&self.position).is_some();
        let rows: Vec<&Row> = entry.rows.iter().filter(legal).collect();
        let lowest = self.conditions.margins[side as usize]
            .zip(rows.iter().map(|row| row.value).max())
            .map_or(i64::MIN, |(margin, best)| i64::from(best) - i64::from(margin));
        let children: Vec<Board> = rows
            .into_iter()
            .filter(|row| i64::from(row.value) >= lowest)
            .filter_map(|row| board.play(row.mv))
            .collect();
        children.iter().try_for_each(|child| self.reach(child, !side))
    }

    /// 局面に着いたことを記録し、まだ広げていなければ次に広げる。
    fn reach(&mut self, board: &Board, side: Color) -> Result<()> {
        let key = board.key()?.min(board.flipped().key()?);
        let beyond = self.conditions.max_plies.is_some_and(|max| self.next_ply > max);
        let new = u32::try_from(self.nodes.len())
            .map_err(|_| Error::TooLarge("切り出す局面が多すぎます".to_string()))?;
        let node = *self.ids.entry(key).or_insert(new);
        if node == new {
            self.nodes.push(Node {
                state: State::Waiting,
                reached: [false; 2],
            });
            self.ply_limit += u64::from(beyond);
        }
        let reached = &mut self.nodes[node as usize].reached;
        // 点差が先後で同じなら、どちらの手番で着いても先は同じ。
        let [black, white] = self.conditions.margins;
        let known = reached[side as usize] || black == white && reached[!side as usize];
        if !beyond && !known {
            self.next.push(board, Reached { node, side })?;
            reached[side as usize] = true;
        }
        Ok(())
    }
}
