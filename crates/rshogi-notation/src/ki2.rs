use std::cmp::Ordering;

use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move, PieceType, Square};

use crate::{moving_piece, piece_name, previous_destination, push_square, turn_mark};

/// 合法手を先後の記号付きの KI2 表記にする。局面は指す前のものを渡す。
///
/// 「同」の判定には局面に記録された直前手を使う。
pub fn move_to_ki2(pos: &Position, mv: Move) -> String {
    move_to_ki2_with_previous(pos, mv, previous_destination(pos))
}

/// 「同」の基準となる直前手の移動先を明示して KI2 表記にする。
///
/// SFEN から読み込んだ局面など、局面に直前手が記録されていない場合に使う。
pub fn move_to_ki2_with_previous(
    pos: &Position,
    mv: Move,
    previous_dest: Option<Square>,
) -> String {
    let label = move_label(pos, mv);
    let mut text = String::new();
    text.push(turn_mark(pos.side_to_move()));
    if previous_dest == Some(mv.to()) {
        text.push('同');
        if label.chars().count() == 1 {
            text.push('　');
        }
    } else {
        push_square(&mut text, mv.to());
    }
    text.push_str(&label);
    text
}

pub(crate) fn move_label(pos: &Position, mv: Move) -> String {
    let piece = moving_piece(pos, mv);
    let mut label = piece_name(piece).to_owned();
    let to = mv.to();
    let origins = pos.attackers_to_c(to, pos.side_to_move()) & pos.pieces_pt(piece);
    if mv.is_drop() {
        // 打は盤上から同種の駒を合法に動かせるときにだけ付ける。
        if origins.iter().any(|from| {
            [false, true].into_iter().any(|promote| {
                let candidate = Move::new_move(from, to, promote);
                pos.pseudo_legal(candidate) && pos.is_legal(candidate)
            })
        }) {
            label.push('打');
        }
        return label;
    }

    let from = mv.from();
    // 移動元の区別にはピンされた駒も含め、成・不成で同じ移動元を二重に数えない。
    let mut counts = DirectionCounts::default();
    for origin in origins.iter() {
        if [false, true]
            .into_iter()
            .any(|promote| pos.pseudo_legal(Move::new_move(origin, to, promote)))
        {
            let (relative, motion) = directions(pos.side_to_move(), origin, to);
            counts.add(relative, motion);
        }
    }
    let (relative, motion) = directions(pos.side_to_move(), from, to);
    counts.push_suffix(&mut label, piece, relative, motion);

    if mv.is_promote() {
        label.push('成');
    } else if pos.pseudo_legal(Move::new_move(from, to, true)) {
        label.push_str("不成");
    }
    label
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relative {
    Right,
    Straight,
    Left,
}

impl Relative {
    const fn glyph(self) -> char {
        match self {
            Self::Right => '右',
            Self::Straight => '直',
            Self::Left => '左',
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Motion {
    Pull,
    Sideways,
    Advance,
}

impl Motion {
    const ALL: [Self; 3] = [Self::Pull, Self::Sideways, Self::Advance];

    const fn glyph(self) -> char {
        match self {
            Self::Pull => '引',
            Self::Sideways => '寄',
            Self::Advance => '上',
        }
    }
}

fn directions(color: Color, from: Square, to: Square) -> (Relative, Motion) {
    let (from, to) = match color {
        Color::Black => (from, to),
        Color::White => (from.inverse(), to.inverse()),
    };
    let relative = match from.file().cmp(&to.file()) {
        Ordering::Less => Relative::Right,
        Ordering::Equal => Relative::Straight,
        Ordering::Greater => Relative::Left,
    };
    let motion = match from.rank().cmp(&to.rank()) {
        Ordering::Less => Motion::Pull,
        Ordering::Equal => Motion::Sideways,
        Ordering::Greater => Motion::Advance,
    };
    (relative, motion)
}

#[derive(Default)]
struct DirectionCounts {
    by_direction: [[usize; 3]; 3],
    by_motion: [usize; 3],
    total: usize,
}

impl DirectionCounts {
    fn add(&mut self, relative: Relative, motion: Motion) {
        self.by_direction[relative as usize][motion as usize] += 1;
        self.by_motion[motion as usize] += 1;
        self.total += 1;
    }

    fn push_suffix(
        &self,
        label: &mut String,
        piece: PieceType,
        relative: Relative,
        motion: Motion,
    ) {
        if self.total <= 1 {
            return;
        }
        if self.by_motion[motion as usize] == 1 {
            label.push(motion.glyph());
            return;
        }

        if relative == Relative::Straight && matches!(piece, PieceType::Horse | PieceType::Dragon) {
            // 馬・龍の同じ筋からの移動は、他の候補が居ない側の「右」「左」で表す。
            let has_right = self.by_direction[Relative::Right as usize] != [0; 3];
            let has_left = self.by_direction[Relative::Left as usize] != [0; 3];
            label.push(match (has_right, has_left) {
                (true, false) => Relative::Left.glyph(),
                (false, true) => Relative::Right.glyph(),
                _ => motion.glyph(),
            });
            return;
        }

        label.push(relative.glyph());
        let counts = self.by_direction[relative as usize];
        let needs_motion = counts[motion as usize] > 1
            || Motion::ALL.into_iter().any(|other| {
                other != motion
                    && counts[other as usize] > 0
                    && ((motion == Motion::Advance && relative != Relative::Straight)
                        || self.by_motion[other as usize] > 1)
            });
        if needs_motion {
            label.push(motion.glyph());
        }
    }
}
