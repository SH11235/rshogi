//! 根に近い木の最良優先探索。攻める側の候補は評価関数の読みが出し、末端は証明数探索で解く。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::dfpn::{KeyMap, Solver, Win};
use super::estimate::{Goal, legal_moves, play, points_on};
use crate::position::Position;
use crate::search::{LimitsType, Search, SearchInfo};
use crate::types::Move;

/// 候補を出す読みの局面数と候補の数
const CANDIDATE_NODES: u64 = 30_000;
const CANDIDATE_MOVES: usize = 3;
/// 1 位からこれ以上劣る候補は捨てる (cp)
const CANDIDATE_MARGIN: i32 = 600;
/// 1 位との差を遠さに換算する割合 (cp)
const PENALTY_CP: f32 = 300.0;
const REPLY_COST: f32 = 0.1;
/// 木を作り直すまでの訪問の数の単位と、作り直しごとの倍率
const ROUND_VISITS: u32 = 300;
const ROUND_LENGTHS: [u32; 7] = [1, 1, 2, 1, 1, 2, 4];
/// 行き詰まった回がこの数だけ続いたら諦める。回ごとに変える読みの設定の一巡に当たる。
const DEAD_END_ROUNDS: u32 = 12;

const DEAD_END: f32 = 1e9;
/// 今の経路に戻る手しか残っていない。別の経路では違う結果になるので木に残さない。
const CYCLE: f32 = 2e9;
/// 他のスレッドが調べている末端しか残っていない
const BUSY: f32 = 3e9;

#[derive(Clone, Copy)]
struct Edge {
    mv: Move,
    key: u64,
    penalty: f32,
}

struct Node {
    edges: Vec<Edge>,
    /// 証明までの遠さの見込み
    cost: f32,
}

#[derive(Clone)]
enum Update {
    Win(u64, Win),
    Node(u32, u64, Arc<[Edge]>, f32),
    Cost(u32, u64, f32),
}

impl Update {
    fn round(&self) -> Option<u32> {
        match self {
            Self::Win(..) => None,
            Self::Node(round, ..) | Self::Cost(round, ..) => Some(*round),
        }
    }
}

/// 全スレッドへ渡す更新の列。全員が取り込んだものから捨てる。
struct UpdateLog {
    entries: VecDeque<Update>,
    /// 捨てた数。`entries` の先頭の通し番号になる。
    dropped: usize,
    /// スレッドごとの、次に取り込む通し番号
    next: Vec<usize>,
}

impl UpdateLog {
    fn new(threads: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            dropped: 0,
            next: vec![0; threads],
        }
    }

    /// `worker` がまだ見ていない更新を返し、`own` を加える。
    fn exchange(&mut self, worker: usize, own: &mut Vec<Update>) -> Vec<Update> {
        let seen = self.next[worker] - self.dropped;
        let unseen = self.entries.range(seen..).cloned().collect();
        self.entries.extend(own.drain(..));
        self.advance(worker, self.dropped + self.entries.len());
        unseen
    }

    fn advance(&mut self, worker: usize, next: usize) {
        self.next[worker] = next;
        let end = self.dropped + self.entries.len();
        let taken = self.next.iter().copied().min().map_or(end, |next| next.min(end));
        self.entries.drain(..taken - self.dropped);
        self.dropped = taken;
    }
}

/// 全スレッドを止めた理由。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Finish {
    Proven,
    DeadEnd,
    RecordsFull,
    Interrupted,
}

/// 1 組のスレッドが共有する状態。
pub(super) struct Shared<'a> {
    threads: usize,
    record_limit: usize,
    halt: &'a AtomicBool,
    finish: Mutex<Option<Finish>>,
    candidate_stops: Vec<Arc<AtomicBool>>,
    updates: Mutex<UpdateLog>,
    /// 局面ごとの、調べている最中のスレッドの数
    visiting: Mutex<KeyMap<u32>>,
    visits: AtomicU32,
    /// 訪問の数によらず進めた作り直しの回数
    skipped_rounds: AtomicU32,
    dead_ends: AtomicU32,
    pub(super) nodes: &'a AtomicU64,
}

impl<'a> Shared<'a> {
    pub(super) fn new(
        candidates: &[Search],
        first_round: u32,
        record_limit: usize,
        halt: &'a AtomicBool,
        nodes: &'a AtomicU64,
    ) -> Self {
        Self {
            threads: candidates.len(),
            record_limit,
            halt,
            finish: Mutex::new(None),
            candidate_stops: candidates.iter().map(Search::stop_flag).collect(),
            updates: Mutex::new(UpdateLog::new(candidates.len())),
            visiting: Mutex::default(),
            visits: AtomicU32::new(0),
            skipped_rounds: AtomicU32::new(first_round),
            dead_ends: AtomicU32::new(0),
            nodes,
        }
    }

    /// 最初の理由だけを残し、全スレッドを止める。最初の呼び出しなら真を返す。
    pub(super) fn finish(&self, reason: Finish) -> bool {
        let first = {
            let mut finish = lock(&self.finish);
            let first = finish.is_none();
            finish.get_or_insert(reason);
            first
        };
        // 候補の読みは、始める前に自分の停止フラグを消してから halt を見る。
        // halt を先に立てれば、どちらの順で重なっても読みは止まる。
        self.halt.store(true, Ordering::SeqCst);
        for stop in &self.candidate_stops {
            stop.store(true, Ordering::SeqCst);
        }
        first
    }

    pub(super) fn finished(&self) -> Option<Finish> {
        *lock(&self.finish)
    }

    fn halted(&self) -> bool {
        self.halt.load(Ordering::SeqCst)
    }

    /// `worker` 番のスレッドを起動できなかった。その分の更新を待たない。
    pub(super) fn retire(&self, worker: usize) {
        lock(&self.updates).advance(worker, usize::MAX);
    }

    /// (通算の回, 訪問の数だけで数えた回)
    fn round(&self) -> (u32, u32) {
        let mut remaining = self.visits.load(Ordering::Relaxed) / ROUND_VISITS;
        let mut elapsed = 0u32;
        loop {
            let length = ROUND_LENGTHS[elapsed as usize % ROUND_LENGTHS.len()];
            if remaining < length {
                break;
            }
            remaining -= length;
            elapsed += 1;
        }
        (self.skipped_rounds.load(Ordering::Relaxed) + elapsed, elapsed)
    }

    pub(super) fn next_round(&self) -> u32 {
        self.round().0 + 1
    }
}

/// 他のスレッドが panic したときも、止める処理だけは続けられるようにする。
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Tuning {
    penalty_cp: f32,
    candidate_nodes: u64,
    /// 証明数探索の局面数の (分子, 分母)
    slice: (u64, u64),
}

impl Tuning {
    /// 同じ所で行き詰まり続けないように、回ごとに読みの設定を変える。
    fn for_round(round: u32) -> Self {
        let round = round as usize;
        Self {
            penalty_cp: [PENALTY_CP, PENALTY_CP / 3.0, PENALTY_CP * 2.0][round % 3],
            candidate_nodes: [
                CANDIDATE_NODES,
                CANDIDATE_NODES * 2,
                CANDIDATE_NODES / 2,
                CANDIDATE_NODES * 3,
            ][round % 4],
            slice: [(1, 1), (1, 1), (3, 1), (1, 2)][round % 4],
        }
    }
}

pub(super) struct Worker<'a> {
    pub(super) solver: Solver<'a>,
    index: usize,
    shared: &'a Shared<'a>,
    search: &'a mut Search,
    nodes: KeyMap<Node>,
    line: Vec<u64>,
    round: u32,
    visit_round: u32,
    tuning: Tuning,
    outgoing: Vec<Update>,
    /// 先に木を作り直したスレッドの更新。自分も作り直すまで取っておく。
    pending: Vec<Update>,
}

impl<'a> Worker<'a> {
    pub(super) fn new(
        index: usize,
        goal: Goal,
        banned: &'a [u64],
        shared: &'a Shared<'a>,
        search: &'a mut Search,
    ) -> Self {
        let (round, visit_round) = shared.round();
        Self {
            solver: Solver::new(goal, banned, shared.halt, shared.threads > 1),
            index,
            shared,
            search,
            nodes: KeyMap::default(),
            line: Vec::new(),
            round,
            visit_round,
            tuning: Tuning::for_round(round),
            outgoing: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// 根を証明するか、全体が止まるまで続ける。
    pub(super) fn run(&mut self, pos: &mut Position) {
        loop {
            self.enter_current_round();
            self.sync();
            let skipped = self.shared.skipped_rounds.load(Ordering::Relaxed);
            let cost = self.visit(pos);
            self.sync();
            if cost == 0.0 || self.solver.wins.contains_key(&pos.key()) {
                self.shared.finish(Finish::Proven);
                return;
            }
            if self.shared.halted() {
                return;
            }
            if self.solver.wins.len() >= self.shared.record_limit {
                self.shared.finish(Finish::RecordsFull);
                return;
            }
            if cost == BUSY {
                std::thread::sleep(Duration::from_micros(500));
                continue;
            }
            self.shared.visits.fetch_add(1, Ordering::Relaxed);
            if cost >= DEAD_END
                && self
                    .shared
                    .skipped_rounds
                    .compare_exchange(skipped, skipped + 1, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                && self.shared.dead_ends.fetch_add(1, Ordering::Relaxed) + 1 >= DEAD_END_ROUNDS
            {
                self.shared.finish(Finish::DeadEnd);
                return;
            }
        }
    }

    fn enter_current_round(&mut self) {
        let (round, visit_round) = self.shared.round();
        if visit_round != self.visit_round {
            self.visit_round = visit_round;
            self.shared.dead_ends.store(0, Ordering::Relaxed);
        }
        if round == self.round {
            return;
        }
        self.round = round;
        self.tuning = Tuning::for_round(round);
        self.nodes.clear();
        for update in std::mem::take(&mut self.pending) {
            self.apply(update);
        }
    }

    fn apply(&mut self, update: Update) {
        if update.round().is_some_and(|round| round > self.round) {
            self.pending.push(update);
            return;
        }
        match update {
            Update::Win(key, win) => {
                let known = self.solver.wins.entry(key).or_insert(win);
                if win.distance < known.distance {
                    *known = win;
                }
            }
            Update::Node(round, key, edges, cost) if round == self.round => {
                self.nodes.entry(key).or_insert_with(|| Node {
                    edges: edges.to_vec(),
                    cost,
                });
            }
            Update::Cost(round, key, cost) if round == self.round => {
                if let Some(node) = self.nodes.get_mut(&key) {
                    node.cost = cost;
                }
            }
            Update::Node(..) | Update::Cost(..) => {}
        }
    }

    /// 他のスレッドの結果を取り込み、自分の結果を出す。勝ちの記録は子が先、親が後に並ぶ。
    fn sync(&mut self) {
        let Some(wins) = &mut self.solver.new_wins else {
            return;
        };
        // 節点の値より先に、それを決めた勝ちの記録を渡す。
        let mut own: Vec<Update> = wins.drain(..).map(|(key, win)| Update::Win(key, win)).collect();
        own.append(&mut self.outgoing);
        let unseen = lock(&self.shared.updates).exchange(self.index, &mut own);
        for update in unseen {
            self.apply(update);
        }
    }

    fn publish(&mut self, update: Update) {
        if self.shared.threads > 1 {
            self.outgoing.push(update);
        }
    }

    /// 末端を 1 つだけ展開し、証明までの遠さの見込みを返す。0 は証明済み。
    fn visit(&mut self, pos: &mut Position) -> f32 {
        if self.shared.threads == 1 {
            return self.visit_node(pos, 0);
        }
        let key = pos.key();
        let others = {
            let mut visiting = lock(&self.shared.visiting);
            let count = visiting.entry(key).or_insert(0);
            *count += 1;
            *count - 1
        };
        let cost = self.visit_node(pos, others);
        let mut visiting = lock(&self.shared.visiting);
        if let Some(count) = visiting.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                visiting.remove(&key);
            }
        }
        cost
    }

    fn visit_node(&mut self, pos: &mut Position, others: u32) -> f32 {
        // 止めた後も枝を順に選ぶと、残りの木を全部たどってしまう。
        if self.shared.halted() {
            return BUSY;
        }
        let key = pos.key();
        if self.solver.solved(pos).is_some() {
            if !self.solver.wins.contains_key(&key) {
                self.solver.record_win(key, Move::WIN, 0);
            }
            return 0.0;
        }
        if self.solver.is_banned(key) {
            return DEAD_END;
        }
        if self.line.contains(&key) {
            return CYCLE;
        }
        let attack = pos.side_to_move() == self.solver.goal.who;
        let moves = legal_moves(pos);
        if moves.is_empty() {
            if attack {
                return DEAD_END;
            }
            self.solver.record_win(key, Move::NONE, 0);
            return 0.0;
        }
        if !attack && self.solver.goal.declares(pos) {
            return DEAD_END;
        }
        if self.nodes.contains_key(&key) {
            self.descend(pos, key, attack, moves.as_slice())
        } else {
            self.open(pos, key, attack, moves.as_slice(), others)
        }
    }

    /// 木に無い局面。まず証明数探索を試し、解けなければ節点にする。
    fn open(
        &mut self,
        pos: &mut Position,
        key: u64,
        attack: bool,
        moves: &[Move],
        others: u32,
    ) -> f32 {
        // 1 人目は証明数探索、2 人目は節点の展開、3 人目からは別の所を調べる。
        if others >= 2 {
            return BUSY;
        }
        if others == 0 {
            let before = self.solver.nodes;
            let solved = self.solver.solve_slice(pos, self.tuning.slice);
            self.shared.nodes.fetch_add(self.solver.nodes - before, Ordering::Relaxed);
            self.sync();
            if solved || self.solver.wins.contains_key(&key) {
                return 0.0;
            }
            if let Some(node) = self.nodes.get(&key) {
                return node.cost;
            }
        }
        if self.shared.halted() {
            return BUSY;
        }
        let edges = if attack {
            let candidates = self.candidates(pos);
            // 途中で止めた読みの候補を、行き詰まりの判定に使わない。
            if self.shared.halted() {
                return BUSY;
            }
            let best = candidates.first().map_or(0, |&(_, score)| score);
            candidates
                .into_iter()
                .take_while(|&(_, score)| score >= 0 && score >= best - CANDIDATE_MARGIN)
                .filter(|(mv, _)| moves.contains(mv))
                .map(|(mv, score)| Edge {
                    mv,
                    key: pos.key_after(mv),
                    penalty: (best - score) as f32 / self.tuning.penalty_cp,
                })
                .collect()
        } else {
            self.unsolved_replies(pos, moves)
        };
        let cost = self.cost(&edges, attack);
        if self.shared.threads > 1 {
            self.publish(Update::Node(self.round, key, edges.as_slice().into(), cost));
        }
        self.nodes.insert(key, Node { edges, cost });
        self.sync();
        cost
    }

    /// 順位順の (手, 手番側から見た値)
    fn candidates(&mut self, pos: &Position) -> Vec<(Move, i32)> {
        // 対局の履歴を持たない局面で読む。戻る手順の扱いは木の側で決める。
        let mut root = Position::new();
        if root.set_sfen(&pos.to_sfen()).is_err() {
            return Vec::new();
        }
        let limits = LimitsType {
            nodes: self.tuning.candidate_nodes,
            multi_pv: CANDIDATE_MOVES,
            ..LimitsType::default()
        };
        self.search.reset_flags();
        if self.shared.halted() {
            return Vec::new();
        }
        let mut lines = [None; CANDIDATE_MOVES];
        let result = self.search.go(
            &mut root,
            limits,
            Some(|info: &SearchInfo| {
                if let (Some(line), Some(&mv)) =
                    (lines.get_mut(info.multi_pv.wrapping_sub(1)), info.pv.first())
                {
                    let score = if info.score.is_mate_score() {
                        30_000 * info.score.raw().signum()
                    } else {
                        info.score.to_cp()
                    };
                    *line = Some((mv, score));
                }
            }),
        );
        self.shared.nodes.fetch_add(result.nodes, Ordering::Relaxed);
        lines.into_iter().flatten().collect()
    }

    fn unsolved_replies(&self, pos: &mut Position, moves: &[Move]) -> Vec<Edge> {
        let mut replies = Vec::new();
        for &mv in moves {
            let forcing = pos.gives_check(mv) || points_on(pos, mv.to()) > 0;
            play(pos, mv);
            if self.solver.solved(pos).is_none() {
                let key = pos.key();
                let proof = self.solver.proof_number(key).map_or(1, |proof| proof.min(9_999));
                let edge = Edge {
                    mv,
                    key,
                    penalty: 0.0,
                };
                replies.push((edge, proof + if forcing { 10_000 } else { 0 }));
            }
            pos.undo_move(mv);
        }
        // 難しそうな応手から調べ、証明できない攻めを早く見切る。
        replies.sort_by_key(|&(_, difficulty)| std::cmp::Reverse(difficulty));
        replies.into_iter().map(|(edge, _)| edge).collect()
    }

    fn descend(&mut self, pos: &mut Position, key: u64, attack: bool, moves: &[Move]) -> f32 {
        let mut edges = std::mem::take(&mut self.nodes.get_mut(&key).expect("known node").edges);
        if !attack {
            edges.retain(|edge| !self.is_solved_after(pos, edge.mv));
        }
        let outcome = self.descend_edges(pos, key, attack, &mut edges);
        if outcome == Some(0.0) {
            return 0.0;
        }
        if !attack && edges.is_empty() {
            let longest = moves
                .iter()
                .map(|&mv| {
                    play(pos, mv);
                    let distance = self.solver.solved(pos);
                    pos.undo_move(mv);
                    distance.expect("every reply is solved")
                })
                .max()
                .unwrap_or(0);
            self.solver.record_win(key, Move::NONE, longest.saturating_add(1));
            return 0.0;
        }
        let cost = outcome.unwrap_or_else(|| self.cost(&edges, attack));
        let keep = cost != CYCLE && cost != BUSY;
        let node = self.nodes.get_mut(&key).expect("known node");
        node.edges = edges;
        if keep {
            node.cost = cost;
            self.publish(Update::Cost(self.round, key, cost));
        }
        cost
    }

    fn is_solved_after(&self, pos: &mut Position, mv: Move) -> bool {
        play(pos, mv);
        let solved = self.solver.solved(pos).is_some();
        pos.undo_move(mv);
        solved
    }

    /// 節点の値がそのまま決まれば返す。`None` なら残った枝から計算する。
    fn descend_edges(
        &mut self,
        pos: &mut Position,
        key: u64,
        attack: bool,
        edges: &mut Vec<Edge>,
    ) -> Option<f32> {
        let mut skipped: Vec<u64> = Vec::new();
        let mut waiting = false;
        while !edges.is_empty() {
            let Some(index) = self.select(edges, &skipped, attack) else {
                return Some(if waiting { BUSY } else { CYCLE });
            };
            let edge = edges[index];
            self.line.push(key);
            play(pos, edge.mv);
            let cost = self.visit(pos);
            let solved_child = (cost == 0.0).then(|| pos.clone());
            pos.undo_move(edge.mv);
            self.line.pop();
            if let Some(child) = solved_child {
                if attack {
                    let distance = self.solver.wins[&edge.key].distance;
                    self.solver.record_win(key, edge.mv, distance.saturating_add(1));
                    return Some(0.0);
                }
                edges.retain(|edge| {
                    if self.is_solved_after(pos, edge.mv) {
                        return false;
                    }
                    play(pos, edge.mv);
                    let solved = self.solver.replay(pos, &child).is_some();
                    pos.undo_move(edge.mv);
                    !solved
                });
                return None;
            }
            if cost == BUSY {
                waiting = true;
                skipped.push(edge.key);
            } else if cost == CYCLE && attack {
                skipped.push(edge.key);
            } else if cost >= DEAD_END && !attack {
                return Some(cost);
            } else {
                if cost >= DEAD_END {
                    edges.remove(index);
                }
                return None;
            }
        }
        None
    }

    /// 次に調べる枝。攻める側は近いものから、受ける側は遠いものから選ぶ。
    fn select(&self, edges: &[Edge], skipped: &[u64], attack: bool) -> Option<usize> {
        let visiting = (self.shared.threads > 1).then(|| lock(&self.shared.visiting));
        let mut best: Option<(usize, f32)> = None;
        for (index, edge) in edges.iter().enumerate() {
            if skipped.contains(&edge.key) {
                continue;
            }
            let cost = self.child_cost(edge.key);
            let mut value = if cost == 0.0 {
                0.0
            } else {
                cost + edge.penalty
            };
            // 他のスレッドが調べている枝は後回しにする。
            if value > 0.0
                && let Some(&count) = visiting.as_ref().and_then(|map| map.get(&edge.key))
            {
                let count = count as f32;
                if attack {
                    value += count * (0.5 + 0.5 * value);
                } else {
                    value /= 1.0 + count;
                }
            }
            let better =
                best.is_none_or(|(_, best)| if attack { value < best } else { value > best });
            if better {
                best = Some((index, value));
            }
        }
        best.map(|(index, _)| index)
    }

    fn child_cost(&self, key: u64) -> f32 {
        if self.solver.wins.contains_key(&key) {
            return 0.0;
        }
        self.nodes.get(&key).map_or(1.0, |node| node.cost)
    }

    fn cost(&self, edges: &[Edge], attack: bool) -> f32 {
        if attack {
            edges
                .iter()
                .map(|edge| self.child_cost(edge.key).max(0.01) + edge.penalty)
                .fold(DEAD_END, f32::min)
        } else {
            let hardest = edges.iter().map(|edge| self.child_cost(edge.key)).fold(0.0, f32::max);
            (1.0 + hardest + REPLY_COST * edges.len() as f32).min(DEAD_END)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Color, EnteringKingRule};

    #[test]
    fn halted_worker_does_not_walk_the_tree() {
        let mut pos = Position::new();
        // 5d5c の後は、どの応手にも宣言できる。
        pos.set_sfen("+P+P+P+P+P+P+P+P+P/+P8/9/4K4/9/9/9/9/4k4 b 2R2B 1").unwrap();
        let goal = Goal::new(&pos, Color::Black, EnteringKingRule::Point27).unwrap();
        let mv = Move::from_usi("5d5c").and_then(|mv| pos.to_move(mv)).unwrap();
        for halted in [false, true] {
            let mut search = Search::new_with_eval_hash(1, 0);
            let halt = AtomicBool::new(false);
            let nodes = AtomicU64::new(0);
            let shared = Shared::new(std::slice::from_ref(&search), 0, 1_000, &halt, &nodes);
            let mut worker = Worker::new(0, goal, &[], &shared, &mut search);
            let edge = Edge {
                mv,
                key: pos.key_after(mv),
                penalty: 0.0,
            };
            let node = Node {
                edges: vec![edge],
                cost: 1.0,
            };
            worker.nodes.insert(pos.key(), node);
            if halted {
                shared.finish(Finish::Interrupted);
            }
            let cost = worker.visit(&mut pos);
            assert_eq!(cost, if halted { BUSY } else { 0.0 });
        }
    }

    fn keys(updates: &[Update]) -> Vec<u64> {
        updates
            .iter()
            .map(|update| match update {
                Update::Win(key, _) | Update::Node(_, key, ..) | Update::Cost(_, key, _) => *key,
            })
            .collect()
    }

    #[test]
    fn updates_are_dropped_after_every_worker_has_seen_them() {
        let mut log = UpdateLog::new(3);
        let own = |key| vec![Update::Cost(0, key, 1.0)];
        assert!(log.exchange(0, &mut own(1)).is_empty());
        assert_eq!(keys(&log.exchange(1, &mut own(2))), [1]);
        assert_eq!(log.entries.len(), 2);
        assert_eq!(keys(&log.exchange(2, &mut own(3))), [1, 2]);
        // 1 件目は出した本人を含めて全員が見た。
        assert_eq!(keys(&log.entries.iter().cloned().collect::<Vec<_>>()), [2, 3]);
        assert_eq!(keys(&log.exchange(0, &mut Vec::new())), [2, 3]);
        log.advance(1, usize::MAX);
        assert!(log.entries.is_empty());
        log.advance(2, usize::MAX);
        assert!(log.exchange(0, &mut own(4)).is_empty());
        assert!(log.entries.is_empty());
    }
}
