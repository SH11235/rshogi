use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move};
use std::sync::Arc;

use crate::Outcome;
use crate::mate::Interrupted;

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

    pub(crate) fn moves_after(&self, previous: &Self) -> Option<impl Iterator<Item = Move> + '_> {
        self.continues(previous)
            .then(|| self.entries[previous.len()..].iter().map(|entry| entry.mv))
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
        self.outcome_until(&|| false).expect("no interruption")
    }

    pub(crate) fn outcome_until(
        &self,
        interrupted: &impl Fn() -> bool,
    ) -> Result<Option<Outcome>, Interrupted> {
        let current = self.entries.last().expect("history contains its initial position");
        let mut count = 0;
        for (distance, entry) in self.entries.iter().rev().enumerate() {
            if distance.is_multiple_of(64) && interrupted() {
                return Err(Interrupted);
            }
            if entry.key == current.key {
                count += 1;
                if count == 4 {
                    return self.cycle_outcome(self.entries.len() - 1 - distance, interrupted);
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn tree_repetition(&self, depth: usize) -> Option<Outcome> {
        let last = self.entries.len() - 1;
        let start = last - depth.min(16);
        let offset = self.entries[start..last]
            .iter()
            .rposition(|e| e.key == self.entries[last].key)?;
        self.cycle_outcome(start + offset, &|| false).expect("no interruption")
    }

    pub(crate) fn history_window_repetition(&self, pos: &Position) -> Option<Outcome> {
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

    fn cycle_outcome(
        &self,
        first: usize,
        interrupted: &impl Fn() -> bool,
    ) -> Result<Option<Outcome>, Interrupted> {
        let current = self.entries.last().expect("history contains its initial position");
        let mut continuous = [true; 2];
        for (i, entry) in self.entries[first + 1..].iter().enumerate() {
            if i.is_multiple_of(64) && interrupted() {
                return Err(Interrupted);
            }
            continuous[(!entry.side).index()] &= entry.in_check;
        }
        Ok(if continuous[current.side.index()] {
            Some(Outcome::Loss)
        } else if continuous[(!current.side).index()] {
            Some(Outcome::Win)
        } else {
            Some(Outcome::Draw)
        })
    }
}
