use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move};
use std::sync::Arc;

use crate::Outcome;

#[derive(Clone, PartialEq, Eq)]
struct Entry {
    mv: Move,
    key: u64,
    side: Color,
    in_check: bool,
}

/// 開始局面以後の手順を保持する、終局判定用の履歴。
#[derive(Clone)]
pub struct History {
    initial_sfen: Arc<str>,
    entries: Vec<Entry>,
}

impl History {
    /// 開始局面を記録する。開始局面以前の手順は推測しない。
    pub fn new(position: &Position) -> Self {
        let mut history = Self {
            initial_sfen: position.to_sfen().into(),
            entries: Vec::new(),
        };
        history.push(position);
        history
    }

    /// 合法手を実行した後の局面を記録する。
    pub fn push(&mut self, position: &Position) {
        self.entries.push(Entry {
            mv: if self.entries.is_empty() {
                Move::NONE
            } else {
                position.state().last_move
            },
            key: position.key(),
            side: position.side_to_move(),
            in_check: position.in_check(),
        });
    }

    /// 開始局面より後なら、局面と履歴を一手戻して取り除いた手を返す。
    pub fn undo_last_move(&mut self, position: &mut Position) -> Option<Move> {
        if self.entries.len() <= 1
            || !self.matches(position)
            || self.entries.last()?.mv != position.state().last_move
            || self.entries[self.entries.len() - 2].key != position.previous_state()?.key()
        {
            return None;
        }
        let mv = self.entries.pop()?.mv;
        position.undo_move(mv);
        Some(mv)
    }

    /// 手数を含む開始局面が一致し、以前の手順をそのまま延ばした履歴かを返す。
    pub fn continues(&self, previous: &Self) -> bool {
        self.initial_sfen == previous.initial_sfen && self.entries.starts_with(&previous.entries)
    }

    pub(crate) fn moves_after(
        &self,
        previous: &Self,
        by_start_key: bool,
    ) -> Option<impl Iterator<Item = Move> + '_> {
        let continues = if by_start_key {
            self.entries[0].key == previous.entries[0].key
                && self.entries.len() >= previous.entries.len()
                && self.entries.iter().zip(&previous.entries).all(|(a, b)| a.mv == b.mv)
        } else {
            self.continues(previous)
        };
        continues.then(|| self.entries[previous.len()..].iter().map(|entry| entry.mv))
    }

    pub(crate) fn reserve(&mut self, plies: usize) -> anyhow::Result<()> {
        self.entries.try_reserve(plies)?;
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.entries.truncate(len);
    }

    pub(crate) fn matches(&self, position: &Position) -> bool {
        self.entries.last().is_some_and(|e| e.key == position.key())
    }

    /// 四回同一局面と連続王手の反則を、現在の手番の視点で返す。
    pub fn outcome(&self) -> Option<Outcome> {
        let current = self.entries.last()?;
        let mut count = 0;
        let mut first = 0;
        for (index, entry) in self.entries.iter().enumerate().rev() {
            if entry.key == current.key {
                count += 1;
                if count == 4 {
                    first = index;
                    break;
                }
            }
        }
        if count < 4 {
            return None;
        }
        self.cycle_outcome(first)
    }

    pub(crate) fn allows_mate_proof(
        &self,
        tree_depth: usize,
        interrupted: &impl Fn() -> bool,
    ) -> bool {
        let current = self.entries.last().expect("history contains its initial position");
        let mut occurrences = 1;
        for (i, entry) in self.entries[..self.entries.len() - 1].iter().rev().enumerate() {
            if i % 64 == 0 && interrupted() {
                return false;
            }
            if entry.key == current.key {
                occurrences += 1;
                if i < tree_depth.min(16) || occurrences == 4 {
                    return false;
                }
            }
        }
        true
    }

    pub(crate) fn tree_repetition(&self, depth: usize) -> Option<Outcome> {
        let last = self.entries.len() - 1;
        let start = last - depth.min(16);
        let offset = self.entries[start..last]
            .iter()
            .rposition(|e| e.key == self.entries[last].key)?;
        self.cycle_outcome(start + offset)
    }

    pub(crate) fn dlshogi_repetition(&self, pos: &Position) -> Option<Outcome> {
        let current = pos.state();
        let index = pos.state_index();
        let max_back = (current.plies_from_null.clamp(0, 16) as usize)
            .min(index)
            .min(self.entries.len() - 1);
        let side = pos.side_to_move();
        for distance in (4..=max_back).step_by(2) {
            let previous = pos.state_at(index - distance);
            if previous.board_key != current.board_key {
                continue;
            }
            let hand = current.hand_snapshot;
            let previous_hand = previous.hand_snapshot;
            if hand == previous_hand {
                return Some(if distance as i32 <= current.continuous_check[side.index()] {
                    Outcome::Loss
                } else if distance as i32 <= current.continuous_check[(!side).index()] {
                    Outcome::Win
                } else {
                    Outcome::Draw
                });
            }
            if hand.is_superior_or_equal(previous_hand) {
                return Some(Outcome::Win);
            }
            if previous_hand.is_superior_or_equal(hand) {
                return Some(Outcome::Loss);
            }
        }
        None
    }

    fn cycle_outcome(&self, first: usize) -> Option<Outcome> {
        let current = self.entries.last()?;
        let mut continuous = [true; 2];
        for entry in &self.entries[first + 1..] {
            continuous[(!entry.side).index()] &= entry.in_check;
        }
        if continuous[current.side.index()] {
            Some(Outcome::Loss)
        } else if continuous[(!current.side).index()] {
            Some(Outcome::Win)
        } else {
            Some(Outcome::Draw)
        }
    }
}
