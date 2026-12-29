//! 勝ちの記録だけを使い、相手の全部の合法手をたどって勝ちを確かめる。
//!
//! 探索の証明数や見積もりは使わない。勝つ手をたどるたびに残り手数が減ることも確かめるので、
//! 同じ局面に戻る手順を勝ちと認めることはない。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::dfpn::{KeyMap, Win};
use super::estimate::{Goal, has_legal_move, legal_moves, play};
use crate::mate::dfpn::HELPER_STACK_SIZE;
use crate::position::{EffectsPaused, Position};
use crate::types::{Color, Hand, Move};

const SHARDS: usize = 64;
/// 並列に確かめるときに分ける部分木の数の目安と、根からの手数の上限
const SPLIT_POSITIONS: usize = 400;
const SPLIT_PLIES: usize = 6;

/// 盤面・手番のキーと先手の持駒。根が同じなら後手の持駒は残りの駒から決まる。
type Identity = (u64, Hand);

fn identity(pos: &Position) -> Identity {
    (pos.state().board_key, pos.hand(Color::Black))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Failure {
    /// 記録が勝ちを示していない
    Broken,
    Interrupted,
}

pub(super) struct Verifier<'a> {
    goal: Goal,
    banned: &'a [u64],
    wins: &'a KeyMap<Win>,
    halt: &'a AtomicBool,
    /// 確かめ終えた局面の残り手数。0 手の局面は数が多く、調べ直しても軽いので入れない。
    checked: [Mutex<HashMap<Identity, u16>>; SHARDS],
}

impl<'a> Verifier<'a> {
    pub(super) fn new(
        goal: Goal,
        banned: &'a [u64],
        wins: &'a KeyMap<Win>,
        halt: &'a AtomicBool,
    ) -> Self {
        Self {
            goal,
            banned,
            wins,
            halt,
            checked: std::array::from_fn(|_| Mutex::default()),
        }
    }

    /// 宣言か詰みまでの最長の手数を返す。
    pub(super) fn run(&self, pos: &Position, threads: usize) -> Result<u16, Failure> {
        if threads > 1 {
            let subtrees = self.split(pos);
            let next = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    if self.halt.load(Ordering::Relaxed) {
                        break;
                    }
                    // 起動できなくても、最後に根から通して確かめるので結果は変わらない。
                    let spawned = std::thread::Builder::new()
                        .name("declaration-verify".into())
                        .stack_size(HELPER_STACK_SIZE)
                        .spawn_scoped(scope, || {
                            while let Some(pos) = subtrees.get(next.fetch_add(1, Ordering::Relaxed))
                            {
                                if self.verify(&mut pos.clone()).is_err() {
                                    break;
                                }
                            }
                        });
                    if spawned.is_err() {
                        break;
                    }
                }
            });
        }
        let mut pos = pos.clone();
        self.verify(EffectsPaused::new(&mut pos, true).0)
    }

    fn split(&self, pos: &Position) -> Vec<Position> {
        let mut root = pos.clone();
        let mut positions = vec![EffectsPaused::new(&mut root, true).0.clone()];
        let mut seen = HashSet::new();
        for _ in 0..SPLIT_PLIES {
            if positions.len() >= SPLIT_POSITIONS {
                break;
            }
            let mut next = Vec::new();
            for pos in &mut positions {
                if self.halt.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let attack = pos.side_to_move() == self.goal.who;
                let winning = self.wins.get(&pos.key()).map(|win| win.mv);
                for &mv in legal_moves(pos).iter() {
                    if attack && winning != Some(mv) {
                        continue;
                    }
                    play(pos, mv);
                    if (attack || !self.goal.declares(pos)) && seen.insert(identity(pos)) {
                        next.push(pos.clone());
                    }
                    pos.undo_move(mv);
                }
            }
            if next.is_empty() {
                break;
            }
            positions = next;
        }
        positions
    }

    fn shard(&self, key: u64) -> std::sync::MutexGuard<'_, HashMap<Identity, u16>> {
        self.checked[(key >> 40) as usize % SHARDS]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn verify(&self, pos: &mut Position) -> Result<u16, Failure> {
        let key = pos.key();
        if self.halt.load(Ordering::Relaxed) {
            return Err(Failure::Interrupted);
        }
        if self.banned.contains(&key) {
            return Err(Failure::Broken);
        }
        let attack = pos.side_to_move() == self.goal.who;
        let declares = self.goal.declares(pos);
        // 宣言で終わる局面は特に多いので、合法手を全部作らずに済ませる。
        if attack && declares && has_legal_move(pos) {
            return Ok(0);
        }
        let id = identity(pos);
        if let Some(&distance) = self.shard(key).get(&id) {
            return Ok(distance);
        }
        let moves = legal_moves(pos);
        let distance = match (attack, moves.is_empty(), declares) {
            (false, true, _) => 0,
            (true, true, _) | (_, false, true) => return Err(Failure::Broken),
            (attack, false, false) => {
                let win = *self.wins.get(&key).ok_or(Failure::Broken)?;
                let mut longest = None;
                for &mv in moves.iter().filter(|&&mv| !attack || mv == win.mv) {
                    play(pos, mv);
                    let result = self.verify_child(pos, attack, win.distance);
                    pos.undo_move(mv);
                    longest = longest.max(Some(result?));
                }
                longest.ok_or(Failure::Broken)?.saturating_add(1)
            }
        };
        if distance > 0 {
            self.shard(key).insert(id, distance);
        }
        Ok(distance)
    }

    fn verify_child(
        &self,
        pos: &mut Position,
        attack: bool,
        parent_distance: u16,
    ) -> Result<u16, Failure> {
        let recorded = match self.wins.get(&pos.key()) {
            Some(win) => win.distance,
            None if !attack && self.goal.declares(pos) => 0,
            None => return Err(Failure::Broken),
        };
        if recorded >= parent_distance {
            return Err(Failure::Broken);
        }
        self.verify(pos)
    }

    /// 勝つ手と、最も長引く応手を並べた手順。宣言で終わるなら最後に `Move::WIN` を置く。
    pub(super) fn line(&self, pos: &Position) -> Vec<Move> {
        let mut pos = pos.clone();
        let mut line = Vec::new();
        loop {
            let attack = pos.side_to_move() == self.goal.who;
            let moves = legal_moves(&pos);
            if attack && self.goal.declares(&pos) {
                line.push(Move::WIN);
                return line;
            }
            let mv = if attack {
                self.wins.get(&pos.key()).map(|win| win.mv)
            } else {
                moves.iter().copied().max_by_key(|&mv| {
                    play(&mut pos, mv);
                    let distance = self.shard(pos.key()).get(&identity(&pos)).copied();
                    pos.undo_move(mv);
                    distance
                })
            };
            let Some(mv) = mv.filter(|mv| moves.as_slice().contains(mv)) else {
                return line;
            };
            line.push(mv);
            play(&mut pos, mv);
        }
    }
}
