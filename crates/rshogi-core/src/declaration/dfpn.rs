//! 評価関数を使わない証明数探索。根に近い木の末端を、少ない局面数で解く。
//!
//! 勝ちの記録は局面だけをキーにして使い回し、今の経路に戻る手による反証は表に残さない。
//! 宣言する側の記録した手をたどるたびに残り手数が必ず減るので、記録だけで作った勝ち方は
//! 同じ局面に戻らない。

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};

use super::estimate::{Goal, legal_moves, piece_points, play, points_on, transfer_move};
use crate::bitboard::king_effect;
use crate::position::Position;
use crate::types::{Move, PieceType, Square};

const INF: u32 = 1_000_000_000;
const TABLE_SLOTS: usize = 1 << 14;
/// 1 回の証明数探索で読む局面数
const SLICE_NODES: u64 = 2_000;
const MAX_DEPTH: usize = 120;
/// 宣言する側の手のうち、有望な順にまず調べる数
const WIDTH: usize = 16;
const PROOF_PER_DISTANCE: u32 = 4;
/// 別の応手で解けた勝ち方を当てはめるときに調べる局面数
const REPLAY_NODES: i32 = 3_000;
const STOP_CHECK_MASK: u64 = 255;

#[derive(Default, Clone, Copy)]
pub(super) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(self.0 ^ u64::from(byte));
        }
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 ^= self.0 >> 32;
    }
}

pub(super) type KeyMap<V> = HashMap<u64, V, BuildHasherDefault<KeyHasher>>;
type KeySet = HashSet<u64, BuildHasherDefault<KeyHasher>>;

/// 勝ちの記録。`mv` は宣言する側の手番なら勝つ手、相手の手番なら `Move::NONE`。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Win {
    pub(super) mv: Move,
    /// 宣言か詰みまでの手数の上限。勝つ手をたどるたびに必ず減る。
    pub(super) distance: u16,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    key: u64,
    proof: u32,
    disproof: u32,
}

#[derive(Clone, Copy)]
struct Child {
    mv: Move,
    key: u64,
    proof: u32,
    disproof: u32,
    /// 反証が、今の経路に戻ることか深さの上限による
    path_dependent: bool,
    distance: u16,
    order: i32,
    quiet: bool,
    unvisited: bool,
}

/// 並べ替えの作業領域
#[derive(Default)]
struct Sorter {
    keys: Vec<u64>,
    sorted: Vec<Child>,
}

impl Sorter {
    /// (順位, 値) の小さい順に並べる。同じなら元の順を保つ。
    fn sort(&mut self, children: &mut Vec<Child>, key: impl Fn(&Child) -> (u32, i32)) {
        // 値と元の位置を 1 つの整数に詰め、大きい要素を動かすのを最後の 1 回だけにする。
        self.keys.clear();
        self.keys.extend(children.iter().enumerate().map(|(index, child)| {
            let (rank, order) = key(child);
            let order = order.wrapping_sub(i32::MIN) as u32;
            debug_assert!(index < 1 << 16);
            (u64::from(rank) << 48) | (u64::from(order) << 16) | index as u64
        }));
        self.keys.sort_unstable();
        self.sorted.clear();
        self.sorted.extend(self.keys.iter().map(|&key| children[key as usize & 0xffff]));
        std::mem::swap(children, &mut self.sorted);
    }
}

/// 1 局面の子の一覧。局面ごとに確保し直さないように使い回す。
#[derive(Default)]
struct Children {
    active: Vec<Child>,
    /// まだ調べる対象に入れていない手。有望なものほど後ろに置く。
    rest: Vec<Child>,
    /// 残りの応手に当てはめ終えた勝つ手
    replayed: Vec<Move>,
}

impl Children {
    fn clear(&mut self) {
        self.active.clear();
        self.rest.clear();
        self.replayed.clear();
    }
}

pub(super) struct Solver<'a> {
    pub(super) goal: Goal,
    /// 対局で既に 3 回現れ、もう一度現れると千日手になる局面
    pub(super) banned: &'a [u64],
    pub(super) wins: KeyMap<Win>,
    /// 他のスレッドへ渡す勝ちの記録。子が先、親が後の順に並ぶ。
    pub(super) new_wins: Option<Vec<(u64, Win)>>,
    pub(super) nodes: u64,
    halt: &'a AtomicBool,
    table: Vec<Slot>,
    path: KeySet,
    hints: KeyMap<Move>,
    killers: Vec<[Move; 2]>,
    sorter: Sorter,
    /// 使っていない子の一覧
    spare: Vec<Children>,
    node_limit: u64,
    replay_nodes: u64,
    stopped: bool,
}

impl<'a> Solver<'a> {
    pub(super) fn new(goal: Goal, banned: &'a [u64], halt: &'a AtomicBool, share: bool) -> Self {
        Self {
            goal,
            banned,
            wins: KeyMap::default(),
            new_wins: share.then(Vec::new),
            nodes: 0,
            halt,
            table: vec![Slot::default(); TABLE_SLOTS],
            path: KeySet::default(),
            hints: KeyMap::default(),
            killers: vec![[Move::NONE; 2]; MAX_DEPTH + 1],
            sorter: Sorter::default(),
            spare: Vec::new(),
            node_limit: u64::MAX,
            replay_nodes: 0,
            stopped: false,
        }
    }

    pub(super) fn is_banned(&self, key: u64) -> bool {
        !self.banned.is_empty() && self.banned.contains(&key)
    }

    /// 1 局面を決まった局面数だけ調べる。勝ちの記録だけを次に持ち越す。
    pub(super) fn solve_slice(&mut self, pos: &mut Position, factor: (u64, u64)) -> bool {
        self.table.fill(Slot::default());
        self.hints.clear();
        self.killers.fill([Move::NONE; 2]);
        self.path.clear();
        self.stopped = false;
        self.node_limit = self.nodes + SLICE_NODES * factor.0 / factor.1;
        let key = pos.key();
        let solved = self.search(pos, key, INF, INF, 1).0 == 0;
        self.path.clear();
        self.stopped = false;
        self.node_limit = u64::MAX;
        solved
    }

    /// 勝ちと分かっていれば残り手数を返す。
    pub(super) fn solved(&self, pos: &Position) -> Option<u16> {
        let key = pos.key();
        if self.is_banned(key) {
            return None;
        }
        if let Some(win) = self.wins.get(&key) {
            return Some(win.distance);
        }
        (pos.side_to_move() == self.goal.who
            && self.goal.declares(pos)
            && !legal_moves(pos).is_empty())
        .then_some(0)
    }

    pub(super) fn proof_number(&self, key: u64) -> Option<u32> {
        self.probe(key).map(|(proof, _, _)| proof)
    }

    pub(super) fn record_win(&mut self, key: u64, mv: Move, distance: u16) {
        let win = Win { mv, distance };
        let improved = match self.wins.entry(key) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(win);
                true
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let shorter = distance < entry.get().distance;
                if shorter {
                    entry.insert(win);
                }
                shorter
            }
        };
        if improved && let Some(new_wins) = &mut self.new_wins {
            new_wins.push((key, win));
        }
        self.store(key, 0, INF);
    }

    fn bucket(&self, key: u64) -> usize {
        (key as usize & (TABLE_SLOTS - 1)) & !1
    }

    #[inline]
    fn prefetch(&self, key: u64) {
        let slot = &raw const self.table[self.bucket(key)];
        // SAFETY: slot は生存中の表の要素を指す。
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(slot.cast());
        }
        // SAFETY: slot は生存中の表の要素を指す。
        #[cfg(target_arch = "aarch64")]
        unsafe {
            crate::prefetch::prefetch_read_l1(slot.cast());
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let _ = slot;
    }

    fn probe(&self, key: u64) -> Option<(u32, u32, u16)> {
        let bucket = self.bucket(key);
        for slot in &self.table[bucket..bucket + 2] {
            if slot.key == key && slot.proof > 0 {
                return Some((slot.proof, slot.disproof, 0));
            }
        }
        self.wins.get(&key).map(|win| (0, INF, win.distance))
    }

    fn store(&mut self, key: u64, proof: u32, disproof: u32) {
        let bucket = self.bucket(key);
        let work = |slot: &Slot| {
            u64::from(slot.proof.min(INF / 2)) + u64::from(slot.disproof.min(INF / 2))
        };
        let index = if self.table[bucket].key == key {
            bucket
        } else if self.table[bucket + 1].key == key
            || work(&self.table[bucket]) > work(&self.table[bucket + 1])
        {
            bucket + 1
        } else {
            bucket
        };
        self.table[index] = Slot {
            key,
            proof,
            disproof,
        };
    }

    fn halted(&self) -> bool {
        self.halt.load(Ordering::Relaxed)
    }

    /// 返り値は (証明数, 反証数, 反証が経路か深さの上限によるか)。
    fn search(
        &mut self,
        pos: &mut Position,
        key: u64,
        proof_limit: u32,
        disproof_limit: u32,
        depth: usize,
    ) -> (u32, u32, bool) {
        self.nodes += 1;
        if self.nodes >= self.node_limit || (self.nodes & STOP_CHECK_MASK == 0 && self.halted()) {
            self.stopped = true;
        }
        if self.stopped {
            return (1, 1, true);
        }
        if self.is_banned(key) {
            return (INF, 0, true);
        }
        if self.wins.contains_key(&key) {
            self.store(key, 0, INF);
            return (0, INF, false);
        }
        let attack = pos.side_to_move() == self.goal.who;
        let moves = legal_moves(pos);
        if moves.is_empty() {
            if !attack {
                self.record_win(key, Move::NONE, 0);
                return (0, INF, false);
            }
            self.store(key, INF, 0);
            return (INF, 0, false);
        }
        if self.goal.declares(pos) {
            if attack {
                self.record_win(key, Move::WIN, 0);
                return (0, INF, false);
            }
            self.store(key, INF, 0);
            return (INF, 0, false);
        }
        if depth >= MAX_DEPTH {
            return (INF, 0, true);
        }
        self.path.insert(key);
        let mut children = self.spare.pop().unwrap_or_default();
        self.expand(pos, moves.as_slice(), attack, &mut children.active);
        if attack {
            self.order_attack(pos, key, depth, &mut children.active);
            let Children { active, rest, .. } = &mut children;
            if active.len() > WIDTH {
                rest.extend(
                    active
                        .drain(WIDTH..)
                        .filter(|child| child.proof < INF || child.path_dependent)
                        .rev(),
                );
            }
        }
        let result = self.iterate(pos, key, (proof_limit, disproof_limit), depth, &mut children);
        children.clear();
        self.spare.push(children);
        self.path.remove(&key);
        result
    }

    #[inline(never)]
    fn expand(&self, pos: &Position, moves: &[Move], attack: bool, children: &mut Vec<Child>) {
        let goal = self.goal;
        let features = goal.features(pos);
        let base = goal.distance(features);
        for &mv in moves {
            if !attack
                && goal.declares_after_reply(pos, features, mv)
                && (self.banned.is_empty() || !self.is_banned(pos.key_after(mv)))
            {
                continue;
            }
            let key = pos.key_after(mv);
            self.prefetch(key);
            children.push(Child {
                mv,
                key,
                proof: 1,
                disproof: 1,
                path_dependent: false,
                distance: 0,
                order: 0,
                quiet: false,
                unvisited: false,
            });
        }
        // 相手の利き、宣言する側の利きの数。升ごとに初めて使うときに数える。
        let mut effects = [[u8::MAX; Square::NUM]; 2];
        for child in children {
            let mv = child.mv;
            let captured = points_on(pos, mv.to());
            let check = pos.gives_check(mv);
            child.quiet = !attack && captured == 0 && !check;
            if self.path.contains(&child.key) {
                child.proof = INF;
                child.disproof = 0;
                child.path_dependent = true;
                continue;
            }
            if let Some((proof, disproof, distance)) = self.probe(child.key) {
                child.proof = proof;
                child.disproof = disproof;
                child.distance = distance;
                child.order = -1000;
                continue;
            }
            child.unvisited = true;
            let distance = if attack {
                goal.distance(goal.after_own_move(pos, features, mv, captured))
            } else if captured == 0 {
                base
            } else {
                goal.distance(goal.after_capture(features, mv.to(), captured))
            };
            child.proof = 1 + PROOF_PER_DISTANCE * distance;
            if attack {
                let mut effect = |side: usize| {
                    let count = &mut effects[side][mv.to().index()];
                    if *count == u8::MAX {
                        let color = if side == 0 { !goal.who } else { goal.who };
                        *count = pos.attackers_to_c(mv.to(), color).count() as u8;
                    }
                    *count
                };
                let moved = if mv.is_drop() {
                    piece_points(mv.drop_piece_type())
                } else {
                    points_on(pos, mv.from())
                };
                let risk = if effect(0) == 0 {
                    0
                } else {
                    let unsupported = effect(1) <= u8::from(!mv.is_drop());
                    2 * moved.max(1) + if unsupported { 3 } else { 0 }
                };
                child.order = 4 * distance as i32 + risk - 2 * captured - if check { 2 } else { 0 };
            }
        }
    }

    #[inline(never)]
    fn order_attack(&mut self, pos: &Position, key: u64, depth: usize, children: &mut Vec<Child>) {
        let (threat, hanging) = self.goal.threats(pos);
        let near_king = king_effect(pos.king_square(self.goal.who));
        for child in children.iter_mut().filter(|child| child.unvisited) {
            let mv = child.mv;
            let target = threat[mv.to().index()];
            if target > 0 && pos.piece_on(mv.to()).is_some() {
                child.order -= 4 * target.min(4);
            }
            if mv.is_drop() {
                if near_king.contains(mv.to()) {
                    child.order -= 2;
                }
            } else if hanging[mv.from().index()] {
                child.order -= 8;
            }
        }
        self.sorter.sort(children, |child| (0, child.order));
        // 同じ駒を打つ手ばかりで幅が埋まらないように、駒の種類ごとの数を絞る。
        let mut drops = [0u32; PieceType::NUM + 1];
        for child in children.iter_mut().filter(|child| child.unvisited && child.mv.is_drop()) {
            let piece = child.mv.drop_piece_type();
            let count = &mut drops[piece as usize];
            *count += 1;
            if *count > if piece == PieceType::Pawn { 3 } else { 2 } {
                child.order += 100;
            }
        }
        let hint = self.hints.get(&key).copied();
        let killers = self.killers[depth];
        self.sorter.sort(children, |child| {
            let rank = if child.proof >= INF {
                4
            } else if child.proof == 0 {
                0
            } else if Some(child.mv) == hint {
                1
            } else if killers.contains(&child.mv) {
                2
            } else {
                3
            };
            (rank, child.order)
        });
        for (index, child) in children.iter_mut().enumerate() {
            if child.unvisited && child.proof < INF {
                if Some(child.mv) == hint {
                    child.proof = 1;
                } else {
                    child.proof += index as u32;
                }
            }
        }
    }

    fn iterate(
        &mut self,
        pos: &mut Position,
        key: u64,
        (proof_limit, disproof_limit): (u32, u32),
        depth: usize,
        children: &mut Children,
    ) -> (u32, u32, bool) {
        let attack = pos.side_to_move() == self.goal.who;
        let Children {
            active: children,
            rest,
            replayed,
        } = children;
        let narrowed = !rest.is_empty();
        loop {
            // 手番側が最小にする値を a、相手側の合計を b とする。
            let (mut best, mut second, mut index) = (u32::MAX, u32::MAX, 0usize);
            let (mut largest, mut total, mut quiet_largest, mut quiet_count) =
                (0u32, 0u64, 0u32, 0u64);
            for (i, child) in children.iter().enumerate() {
                let (a, b) = if attack {
                    (child.proof, child.disproof)
                } else {
                    (child.disproof, child.proof)
                };
                if a < best || (a == best && !attack && b > children[index].proof) {
                    second = best;
                    best = a;
                    index = i;
                } else if a < second {
                    second = a;
                }
                if b > 0 {
                    largest = largest.max(b);
                    if child.quiet {
                        quiet_largest = quiet_largest.max(b);
                        quiet_count += 1;
                    } else {
                        total += u64::from(b);
                    }
                }
            }
            // 駒を取らず王手でもない応手は同じ受け方で済むことが多く、足すと難しさを見積もり過ぎる。
            if quiet_count > 0 {
                total += u64::from(quiet_largest) + quiet_count / 16;
            }
            let sum = if largest >= INF {
                INF
            } else {
                total.min(u64::from(INF) - 1) as u32
            };
            let (proof, disproof) = if attack { (best, sum) } else { (sum, best) };
            if proof == 0 {
                let (distance, mv) = if attack {
                    let child = children
                        .iter()
                        .filter(|child| child.proof == 0)
                        .min_by_key(|child| child.distance)
                        .expect("a proven child exists");
                    let killers = &mut self.killers[depth];
                    if killers[0] != child.mv {
                        *killers = [child.mv, killers[0]];
                    }
                    (child.distance, child.mv)
                } else {
                    let longest = children.iter().map(|child| child.distance).max().unwrap_or(0);
                    (longest, Move::NONE)
                };
                self.record_win(key, mv, distance.saturating_add(1));
                return (0, INF, false);
            }
            if proof >= INF
                && attack
                && let Some(next) = rest.pop()
            {
                let refuted = children
                    .iter()
                    .position(|child| child.proof >= INF)
                    .expect("all children are refuted");
                children[refuted] = next;
                self.refresh(&mut children[refuted]);
                continue;
            }
            if disproof == 0 {
                let path_dependent = if attack {
                    narrowed || children.iter().any(|child| child.path_dependent)
                } else {
                    children.iter().all(|child| child.disproof != 0 || child.path_dependent)
                };
                if !path_dependent {
                    self.store(key, INF, 0);
                }
                return (INF, 0, path_dependent);
            }
            if proof >= proof_limit || disproof >= disproof_limit || self.stopped {
                self.store(key, proof, disproof);
                return (proof, disproof, false);
            }
            let (own_limit, other_limit) = if attack {
                (proof_limit, disproof_limit)
            } else {
                (disproof_limit, proof_limit)
            };
            let chosen = children[index];
            let other = if attack {
                chosen.disproof
            } else {
                chosen.proof
            };
            let own_next = own_limit.min(second.saturating_add(1 + second.min(INF) / 4));
            let counted = u64::from(if chosen.quiet { quiet_largest } else { other });
            let other_next = u64::from(other_limit)
                .saturating_sub(total - counted)
                .max(u64::from(other) + 1)
                .min(u64::from(INF)) as u32;
            let (proof_next, disproof_next) = if attack {
                (own_next, other_next)
            } else {
                (other_next, own_next)
            };
            if self.refresh_if_advanced(&mut children[index]) {
                continue;
            }
            play(pos, chosen.mv);
            let (child_proof, child_disproof, path_dependent) =
                self.search(pos, chosen.key, proof_next, disproof_next, depth + 1);
            pos.undo_move(chosen.mv);
            if self.stopped {
                return (proof, disproof, true);
            }
            let child = &mut children[index];
            child.proof = child_proof;
            child.disproof = child_disproof;
            child.path_dependent = path_dependent;
            if child_proof == 0 {
                let win = self.wins[&chosen.key];
                child.distance = win.distance;
                if !attack && win.distance > 0 && !replayed.contains(&win.mv) {
                    replayed.push(win.mv);
                    self.replay_on_siblings(pos, chosen.mv, win.mv, children);
                }
            }
        }
    }

    fn refresh(&self, child: &mut Child) {
        if !child.path_dependent
            && child.proof < INF
            && let Some((proof, disproof, distance)) = self.probe(child.key)
        {
            child.proof = proof;
            child.disproof = disproof;
            child.distance = distance;
        }
    }

    /// 別の経路で同じ局面の読みが進んでいれば、その結果に置き換える。
    fn refresh_if_advanced(&self, child: &mut Child) -> bool {
        let Some((proof, disproof, distance)) = self.probe(child.key) else {
            return false;
        };
        let advanced = (proof, disproof) != (child.proof, child.disproof)
            && !child.path_dependent
            && (proof == 0 || proof >= INF || proof > child.proof || disproof > child.disproof);
        if advanced {
            child.proof = proof;
            child.disproof = disproof;
            child.distance = distance;
        }
        advanced
    }

    /// 応手の 1 つで解けた勝ち方を、残りの応手にも当てはめる。
    #[inline(never)]
    fn replay_on_siblings(
        &mut self,
        pos: &mut Position,
        solved_reply: Move,
        winning_move: Move,
        children: &mut [Child],
    ) {
        let mut reference = pos.clone();
        play(&mut reference, solved_reply);
        for child in children {
            if self.stopped {
                return;
            }
            if child.proof == 0 || child.path_dependent {
                continue;
            }
            play(pos, child.mv);
            let distance = self.replay(pos, &reference);
            pos.undo_move(child.mv);
            if let Some(distance) = distance {
                child.proof = 0;
                child.disproof = INF;
                child.distance = distance;
            } else {
                self.hints.insert(child.key, winning_move);
            }
        }
    }

    /// 解けている `reference` の勝ち方を `pos` に当てはめ、勝てれば残り手数を返す。
    pub(super) fn replay(&mut self, pos: &mut Position, reference: &Position) -> Option<u16> {
        if self.halted() {
            self.stopped = true;
            return None;
        }
        let mut reference = reference.clone();
        let mut budget = REPLAY_NODES;
        self.replay_attack(pos, Some(&mut reference), &mut budget)
    }

    fn count_replay_node(&mut self, budget: &mut i32) {
        *budget -= 1;
        self.replay_nodes += 1;
        if self.replay_nodes & STOP_CHECK_MASK == 0 && self.halted() {
            self.stopped = true;
        }
    }

    fn replay_attack(
        &mut self,
        pos: &mut Position,
        reference: Option<&mut Position>,
        budget: &mut i32,
    ) -> Option<u16> {
        self.count_replay_node(budget);
        let key = pos.key();
        if let Some(distance) = self.solved(pos) {
            return Some(distance);
        }
        if self.is_banned(key) {
            return None;
        }
        if *budget <= 0 || self.stopped {
            return None;
        }
        let reference = reference?;
        let win = *self.wins.get(&reference.key())?;
        if win.distance == 0 {
            return None;
        }
        let mv = transfer_move(pos, win.mv)?;
        play(pos, mv);
        play(reference, win.mv);
        let result = self.replay_defense(pos, reference, budget);
        reference.undo_move(win.mv);
        pos.undo_move(mv);
        let distance = result?.saturating_add(1);
        self.record_win(key, mv, distance);
        Some(distance)
    }

    fn replay_defense(
        &mut self,
        pos: &mut Position,
        reference: &mut Position,
        budget: &mut i32,
    ) -> Option<u16> {
        self.count_replay_node(budget);
        let key = pos.key();
        if self.is_banned(key) {
            return None;
        }
        if let Some(win) = self.wins.get(&key) {
            return Some(win.distance);
        }
        let moves = legal_moves(pos);
        if moves.is_empty() {
            self.record_win(key, Move::NONE, 0);
            return Some(0);
        }
        if self.goal.declares(pos) || *budget <= 0 || self.stopped {
            return None;
        }
        let features = self.goal.features(pos);
        let mut longest = 0;
        for &mv in moves.iter() {
            if self.goal.declares_after_reply(pos, features, mv)
                && (self.banned.is_empty() || !self.is_banned(pos.key_after(mv)))
            {
                continue;
            }
            let same = transfer_move(reference, mv);
            play(pos, mv);
            let result = if let Some(same) = same {
                play(reference, same);
                let result = self.replay_attack(pos, Some(&mut *reference), budget);
                reference.undo_move(same);
                result
            } else {
                self.replay_attack(pos, None, budget)
            };
            pos.undo_move(mv);
            longest = longest.max(result?);
        }
        let distance = longest.saturating_add(1);
        self.record_win(key, Move::NONE, distance);
        Some(distance)
    }
}
