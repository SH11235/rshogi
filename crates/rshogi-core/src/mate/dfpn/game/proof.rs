use super::super::search::{MAX_DEPTH, exact_key};
use super::super::state::MateState;
use super::{MateMode, MateTable, Move, Position};
use crate::movegen::MAX_MOVES;
use crate::types::Color;

struct Frame {
    entered_by: Move,
    pending_start: usize,
    child_limit: u16,
}

/// 対局用の df-pn 証明木を検証するための事前確保領域。
pub struct GameMateProof {
    node_limit: usize,
    frames: Vec<Frame>,
    pending: Vec<Move>,
    generated: Vec<Move>,
}

impl GameMateProof {
    /// 根と詰み上がりを含めた検証ノード数の上限を指定する。0 は検証しない。
    pub fn new(node_limit: usize) -> Self {
        Self {
            node_limit,
            frames: Vec::with_capacity(node_limit.min(MAX_DEPTH) + 1),
            pending: Vec::with_capacity(node_limit),
            generated: Vec::with_capacity(MAX_MOVES),
        }
    }

    pub(super) fn verify(
        &mut self,
        pos: &mut Position,
        table: &MateTable,
        mode: MateMode,
        len_limit: u16,
        line: &mut Vec<Move>,
        allowed: impl FnMut(&Position, usize, bool) -> bool,
    ) -> bool {
        line.clear();
        let valid = self.walk(pos, table, mode, len_limit, line, allowed);
        for frame in self.frames.drain(..).skip(1).rev() {
            pos.undo_move(frame.entered_by);
        }
        self.pending.clear();
        valid && !line.is_empty()
    }

    fn walk(
        &mut self,
        pos: &mut Position,
        table: &MateTable,
        mode: MateMode,
        mut len_limit: u16,
        line: &mut Vec<Move>,
        mut allowed: impl FnMut(&Position, usize, bool) -> bool,
    ) -> bool {
        let attacker = pos.side_to_move();
        let mut remaining = self.node_limit;
        let mut entered_by = Move::NONE;
        'visit: loop {
            let depth = self.frames.len();
            let pending_start = self.pending.len();
            self.frames.push(Frame {
                entered_by,
                pending_start,
                child_limit: 0,
            });
            if remaining == 0 || depth >= MAX_DEPTH {
                return false;
            }
            remaining -= 1;

            let attack = pos.side_to_move() == attacker;
            self.generated.clear();
            if !attack {
                if !pos.in_check() {
                    return false;
                }
                pos.generate(false, &mut self.generated);
            }
            let mated = !attack && self.generated.is_empty();
            if !allowed(pos, depth, mated) {
                return false;
            }
            if mated {
                if depth > line.len() {
                    line.clear();
                    line.extend(self.frames.iter().skip(1).map(|frame| frame.entered_by));
                }
            } else {
                let Some(mut child_limit) = len_limit.checked_sub(1) else {
                    return false;
                };
                if attack {
                    let Some((mv, len)) =
                        self.choose_attack(pos, table, mode, attacker, child_limit)
                    else {
                        return false;
                    };
                    child_limit = len;
                    self.generated.clear();
                    self.generated.push(mv);
                }
                // 待機中の応手もそれぞれ最低 1 ノードを使う。
                if pending_start + self.generated.len() > remaining {
                    return false;
                }
                self.frames[depth].child_limit = child_limit;
                self.pending.extend(self.generated.iter().rev());
            }

            while let Some(frame) = self.frames.last() {
                if self.pending.len() > frame.pending_start {
                    entered_by = self.pending.pop().expect("a child is pending");
                    len_limit = frame.child_limit;
                    MateState::do_move(pos, entered_by);
                    continue 'visit;
                }
                let frame = self.frames.pop().expect("current proof frame");
                if !frame.entered_by.is_none() {
                    pos.undo_move(frame.entered_by);
                }
            }
            return true;
        }
    }

    fn choose_attack(
        &mut self,
        pos: &mut Position,
        table: &MateTable,
        mode: MateMode,
        attacker: Color,
        child_limit: u16,
    ) -> Option<(Move, u16)> {
        // 1 手詰めの近道で確定した局面では、子は置換表に無いことがある。
        if let Some(mv) = MateState::mate_1ply(pos) {
            return Some((mv, 0));
        }
        pos.generate(true, &mut self.generated);
        self.generated
            .iter()
            .filter_map(|&mv| {
                let value = match mode {
                    MateMode::Speed => table.probe::<false>(exact_key(pos.key_after(mv))),
                    MateMode::Power => table.probe::<true>(pos.table_key_after(mv, attacker)),
                }?;
                (value.pn == 0 && value.mate_len <= child_limit).then_some((mv, value.mate_len))
            })
            .min_by_key(|&(_, len)| len)
    }
}
