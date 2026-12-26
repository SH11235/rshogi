//! 定跡の中の手を逆にたどり、千日手を 0 とした値と保証手を求める。

use crate::error::{Error, Observer, Phase, Result, report};
use rshogi_core::types::Value;

mod cycles;
mod keep;
use cycles::Cycles;

const CHECK: u32 = 1 << 31;
const NO_LEAF: i32 = i32::MIN;
const MATE: i32 = Value::MATE.raw();
const KEPT_LEAF: u16 = u16::MAX;
const KEPT_NONE: u16 = u16::MAX - 1;

/// 外へ出る最善の葉。複数なら最初の同値の葉を残す。
pub const LEAF: u32 = u32::MAX;
/// 数える手がない局面。
pub const NO_MOVE: u32 = u32::MAX - 1;

/// 局面番号順に構築する定跡。反転で合流する手は draw が 0 のときだけ中へ進める。
#[derive(Debug)]
pub struct Graph {
    nodes: usize,
    start: Vec<u32>,
    targets: Vec<u32>,
    leaf: Vec<i32>,
    white: Vec<bool>,
    win: [i32; 2],
    /// 値を保つなら残す手。[`Graph::keep`] を使わなければ空。
    kept: Vec<u16>,
}

/// 千日手を 0 にずらした解。
#[derive(Debug, PartialEq, Eq)]
pub struct Solution {
    /// 各局面の手番側の値。
    pub value: Vec<i32>,
    /// 局面内で中へ進む手だけを 0 から数えた番号、または [LEAF]・[NO_MOVE]。
    pub choice: Vec<u32>,
}

fn buffer<T>(n: usize) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)?;
    Ok(v)
}

fn filled<T: Clone>(n: usize, x: T) -> Result<Vec<T>> {
    let mut v = buffer(n)?;
    v.resize(n, x);
    Ok(v)
}

/// 入力・逆辺・解を含む配列のピーク上限 (byte)。アロケータの管理領域は除く。
pub fn estimate_peak_bytes(nodes: usize, edges: usize) -> Result<u64> {
    if nodes >= CHECK as usize || edges > NO_MOVE as usize {
        return Err(Error::TooLarge("局面数または手数が番号の範囲を超えます".into()));
    }
    // 入力と逆辺 15N+8E+8、状態フラグ N。DFS は最大 24N。
    // 伝播は値・保証手・残数・葉・待ち列 20N と循環の状態・削除列 16N。
    Ok(52 * nodes as u64 + 8 * edges as u64 + 8)
}

impl Graph {
    /// 局面数と、中へ進む手の総数の目安を指定する。draw は千日手の評価値。
    pub fn new(nodes: usize, edges: usize, draw: i32) -> Result<Self> {
        estimate_peak_bytes(nodes, edges)?;
        if draw.unsigned_abs() >= MATE as u32 {
            return Err(Error::Format("千日手の値は ±32000 の内側にしてください".into()));
        }
        let mut start = buffer(nodes + 1)?;
        start.push(0);
        Ok(Self {
            nodes,
            start,
            targets: buffer(edges)?,
            leaf: buffer(nodes)?,
            white: buffer(nodes)?,
            win: [MATE - draw, MATE + draw],
            kept: Vec::new(),
        })
    }

    /// 次の局面の手番、千日手を 0 にずらした最善の葉、中へ進む (局面番号, 王手) を登録する。
    /// 先手番なら black を true にする。反転で合流できない手は葉に含める。
    pub fn push(
        &mut self,
        black: bool,
        leaf: Option<i32>,
        moves: impl IntoIterator<Item = (u32, bool)>,
    ) -> Result<()> {
        if self.leaf.len() == self.nodes || leaf == Some(NO_LEAF) {
            return Err(Error::Format("局面数超過または符号反転できない葉です".into()));
        }
        let begin = self.targets.len();
        for (w, check) in moves {
            if w as usize >= self.nodes {
                self.targets.truncate(begin);
                return Err(Error::Format("行き先が範囲外です".into()));
            }
            let len = self.targets.len();
            if len == self.targets.capacity() {
                // 2 倍に伸ばすと、大きな定跡で使わない領域が増える。
                self.targets.try_reserve_exact(len / 8 + 1024)?;
            }
            self.targets.push(w | if check { CHECK } else { 0 });
        }
        estimate_peak_bytes(self.nodes, self.targets.len())?;
        self.white.push(!black);
        self.leaf.push(leaf.unwrap_or(NO_LEAF));
        self.start.push(self.targets.len() as u32);
        Ok(())
    }

    /// 最後に登録した局面で、値を保つなら保証手にしたい手。番号は [`Solution::choice`] と同じ。
    ///
    /// 使うなら、[`Graph::push`] のたびに呼ぶ。
    pub fn keep(&mut self, choice: u32) -> Result<()> {
        let v = self.kept.len();
        if v + 1 != self.leaf.len() {
            return Err(Error::Format("残す手の数が局面数と合いません".into()));
        }
        if v == 0 {
            self.kept = buffer(self.nodes)?;
        }
        let edges = self.edges(v).len();
        self.kept.push(match choice {
            LEAF => KEPT_LEAF,
            j if (j as usize) < edges.min(KEPT_NONE.into()) => j as u16,
            _ => KEPT_NONE,
        });
        Ok(())
    }

    /// 局面 v から中へ進む手の行き先。登録した順。
    pub fn moves(&self, v: usize) -> impl Iterator<Item = u32> + '_ {
        self.edges(v).iter().map(|&edge| node(edge) as u32)
    }

    fn edges(&self, v: usize) -> &[u32] {
        &self.targets[self.start[v] as usize..self.start[v + 1] as usize]
    }
}

fn node(edge: u32) -> usize {
    (edge & !CHECK) as usize
}

struct Reverse {
    start: Vec<u32>,
    edges: Vec<u32>,
}

impl Reverse {
    fn new(g: &Graph, progress: &mut Work<'_, '_>) -> Result<Self> {
        let mut start = filled(g.nodes + 1, 0u32)?;
        for &edge in &g.targets {
            progress.tick()?;
            start[node(edge)] += 1;
        }
        for v in 1..g.nodes {
            start[v] += start[v - 1];
        }
        start[g.nodes] = g.targets.len() as u32;
        let mut edges = filled(g.targets.len(), 0)?;
        for v in (0..g.nodes).rev() {
            progress.tick()?;
            for &edge in g.edges(v) {
                let index = &mut start[node(edge)];
                *index -= 1;
                edges[*index as usize] = v as u32 | (edge & CHECK);
            }
        }
        Ok(Self { start, edges })
    }

    fn parents(&self, v: usize) -> &[u32] {
        &self.edges[self.start[v] as usize..self.start[v + 1] as usize]
    }
}

struct Work<'a, 'b> {
    observer: &'a mut Observer<'b>,
    done: u64,
}

impl Work<'_, '_> {
    fn tick(&mut self) -> Result<()> {
        self.done += 1;
        if self.done.is_multiple_of(65536) {
            report(self.observer, Phase::Solve, self.done, 0)?;
        }
        Ok(())
    }
}

struct Front {
    solution: Solution,
    left: Vec<u32>,
    /// 確定した順に親へ伝える待ち列。先に確定した局面ほど出口に近いので、勝つ側は短い手順、
    /// 負ける側は長い手順の手が保証手になる。
    queue: Vec<u32>,
    head: usize,
    tail: usize,
    dirty: bool,
}

impl Front {
    fn admit(&mut self, v: usize, value: i32, choice: u32) {
        self.solution.value[v] = value;
        self.solution.choice[v] = choice;
        self.queue[self.tail] = v as u32;
        self.tail += 1;
    }

    /// 次に親へ伝える局面。尽きたら待ち列を先頭から使い直す。
    fn pop(&mut self) -> Option<u32> {
        if self.head == self.tail {
            (self.head, self.tail) = (0, 0);
            return None;
        }
        self.head += 1;
        Some(self.queue[self.head - 1])
    }

    fn hit(&mut self, g: &Graph, cycles: &Cycles, v: usize, value: i32, edge: Option<u32>) {
        if self.solution.value[v] != 0 {
            return;
        }
        let choice = || edge.map_or(LEAF, |e| index(g, v, e));
        if value > 0 {
            self.admit(v, value, choice());
        } else {
            self.left[v] -= 1;
            if self.left[v] == 0 {
                self.admit(v, value, choice());
            } else if cycles.checker(v) {
                self.dirty = true;
            }
        }
    }
}

fn index(g: &Graph, v: usize, edge: u32) -> u32 {
    g.edges(v).iter().position(|&e| e == edge).expect("逆辺の元の手") as u32
}

/// 値の絶対値の大きい順に両側を一度に解く。進捗は処理した項目の累計 (終了まで総数不明)。
///
/// 時間はほぼ局面と手の数に比例する。ただし、連続王手の循環が、1 つ決まるたびに次の 1 つが決まる形で長く
/// つながっていると、その数だけ全体を見直す。
pub fn solve(g: &Graph, observer: &mut Observer<'_>) -> Result<Solution> {
    if g.leaf.len() != g.nodes || ![0, g.nodes].contains(&g.kept.len()) {
        return Err(Error::Format("局面が不足しています".into()));
    }
    report(observer, Phase::Solve, 0, 0)?;
    let mut progress = Work { observer, done: 0 };
    for v in 0..g.nodes {
        progress.tick()?;
        if g.win[0] != g.win[1] && g.edges(v).iter().any(|&e| g.white[node(e)] == g.white[v]) {
            return Err(Error::Format("千日手の値が 0 以外では反転の手を葉にしてください".into()));
        }
    }
    let reverse = Reverse::new(g, &mut progress)?;
    let mut cycles = Cycles::new(g, &reverse, &mut progress)?;
    let mut front = Front {
        solution: Solution {
            value: filled(g.nodes, 0)?,
            choice: filled(g.nodes, NO_MOVE)?,
        },
        left: buffer(g.nodes)?,
        queue: filled(g.nodes, 0)?,
        head: 0,
        tail: 0,
        dirty: false,
    };
    let mut leaves = buffer(g.nodes)?;
    for (v, &x) in g.leaf.iter().enumerate() {
        progress.tick()?;
        front.left.push(g.edges(v).len() as u32 + u32::from(x != NO_LEAF));
        if x != NO_LEAF && x != 0 {
            leaves.push(v as u32);
        }
    }
    leaves.sort_unstable_by_key(|&v| (g.leaf[v as usize].abs(), v));
    let mut wins = g.win;
    loop {
        let leaf_level = |&v: &u32| g.leaf[v as usize].abs();
        let level = wins[0].max(wins[1]).max(leaves.last().map_or(0, leaf_level));
        if level == 0 {
            break;
        }
        for win in &mut wins {
            if *win == level {
                front.dirty = true;
                *win = 0;
            }
        }
        while leaves.last().is_some_and(|v| leaf_level(v) == level) {
            progress.tick()?;
            let v = leaves.pop().unwrap() as usize;
            front.hit(g, &cycles, v, g.leaf[v], None);
        }
        loop {
            while let Some(w) = front.pop() {
                progress.tick()?;
                let x = -front.solution.value[w as usize];
                for &e in reverse.parents(w as usize) {
                    front.hit(g, &cycles, node(e), x, Some(w | (e & CHECK)));
                }
            }
            if !std::mem::take(&mut front.dirty) {
                break;
            }
            cycles.safety(g, &reverse, &mut front, level, &mut progress)?;
        }
    }
    cycles.avoid(g, &reverse, &mut front, &mut progress)?;
    let solution = &mut front.solution;
    for v in 0..g.nodes {
        progress.tick()?;
        if solution.choice[v] != NO_MOVE {
            continue;
        }
        let x = solution.value[v];
        if x == g.leaf[v] {
            solution.choice[v] = LEAF;
        } else if let Some(j) = g.edges(v).iter().position(|&e| solution.value[node(e)] == -x) {
            solution.choice[v] = j as u32;
        } else if !g.edges(v).is_empty() || g.leaf[v] != NO_LEAF {
            return Err(Error::Format(format!("局面 {v} に値を保つ手がありません")));
        }
    }
    keep::keep(g, &reverse, &cycles, &mut front, &mut progress)?;
    report(progress.observer, Phase::Solve, progress.done, progress.done)?;
    Ok(front.solution)
}

#[cfg(test)]
mod tests;
