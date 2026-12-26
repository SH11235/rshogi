//! 局面の 128 bit のハッシュ。1 手進めた局面の値を、動いた駒の分だけの差から求める。

use crate::key::{Board, BookMove, MoveParts};
use rshogi_core::types::{Color, Piece, PieceType};

/// 持ち駒の枚数の種類。0 枚から歩の 18 枚まで。
const COUNTS: usize = 19;

/// 局面と、盤を 180 度回して先後を入れ替えた局面のハッシュ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pair {
    pub direct: u128,
    pub flipped: u128,
}

pub(super) struct Hasher {
    /// 升ごとの、駒の値を添字にした表。
    pieces: Vec<[u128; 32]>,
    /// 先後と駒種ごとの、枚数を添字にした表。
    hands: Vec<[u128; COUNTS]>,
    white: u128,
}

impl Hasher {
    pub fn new() -> Self {
        // splitmix64
        let mut state = 0u64;
        let mut half = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = state;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        };
        let mut random = || u128::from(half()) << 64 | u128::from(half());
        Self {
            pieces: (0..81).map(|_| std::array::from_fn(|_| random())).collect(),
            hands: (0..2 * PieceType::NUM).map(|_| std::array::from_fn(|_| random())).collect(),
            white: random(),
        }
    }

    pub fn of(&self, board: &Board) -> Pair {
        let mut hash = match board.turn {
            Color::Black => Pair {
                direct: 0,
                flipped: self.white,
            },
            Color::White => Pair {
                direct: self.white,
                flipped: 0,
            },
        };
        for (square, &piece) in board.squares.iter().enumerate() {
            if piece.is_some() {
                self.toggle(&mut hash, square, piece);
            }
        }
        for color in [Color::Black, Color::White] {
            for piece_type in PieceType::HAND_PIECES {
                let count = board.hands[color as usize].count(piece_type) as usize;
                self.toggle_hand(&mut hash, color, piece_type, count);
            }
        }
        hash
    }

    /// `board` で合法な `mv` を指した局面のハッシュ。`hash` は `board` のもの。
    pub fn child(&self, board: &Board, mut hash: Pair, mv: BookMove) -> Option<Pair> {
        let turn = board.turn;
        let hand = board.hands[turn as usize];
        hash.direct ^= self.white;
        hash.flipped ^= self.white;
        match mv.parts()? {
            MoveParts::Walk { from, to, promote } => {
                let (from, to) = (usize::from(from), usize::from(to));
                let (piece, target) = (board.squares[from], board.squares[to]);
                self.toggle(&mut hash, from, piece);
                if target.is_some() {
                    self.toggle(&mut hash, to, target);
                    let taken = target.piece_type().unpromote();
                    let count = hand.count(taken) as usize;
                    self.toggle_hand(&mut hash, turn, taken, count);
                    self.toggle_hand(&mut hash, turn, taken, count + 1);
                }
                self.toggle(&mut hash, to, if promote { piece.promote()? } else { piece });
            }
            MoveParts::Drop { piece_type, to } => {
                let count = hand.count(piece_type) as usize;
                self.toggle_hand(&mut hash, turn, piece_type, count);
                self.toggle_hand(&mut hash, turn, piece_type, count.checked_sub(1)?);
                self.toggle(&mut hash, usize::from(to), Piece::new(turn, piece_type));
            }
        }
        Some(hash)
    }

    fn toggle(&self, hash: &mut Pair, square: usize, piece: Piece) {
        let other = Piece::new(!piece.color(), piece.piece_type());
        hash.direct ^= self.pieces[square][usize::from(piece.raw())];
        hash.flipped ^= self.pieces[80 - square][usize::from(other.raw())];
    }

    fn toggle_hand(&self, hash: &mut Pair, color: Color, piece_type: PieceType, count: usize) {
        let hand = |color: Color| {
            &self.hands[color as usize * PieceType::NUM + piece_type as usize - 1][count]
        };
        hash.direct ^= hand(color);
        hash.flipped ^= hand(!color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::movegen::{MoveList, generate_legal};
    use rshogi_core::position::Position;

    #[test]
    fn child_matches_hash_of_the_played_board() {
        let hasher = Hasher::new();
        let mut position = Position::new();
        let mut seed = 1u64;
        let (mut drops, mut captures, mut promotions) = (0, 0, 0);
        for _ in 0..6 {
            position.set_hirate();
            for _ in 0..200 {
                let board = Board::of(&position);
                let hash = hasher.of(&board);
                let flipped = hasher.of(&board.flipped());
                assert_eq!((hash.direct, hash.flipped), (flipped.flipped, flipped.direct));
                let mut moves = MoveList::new();
                generate_legal(&position, &mut moves);
                if moves.is_empty() {
                    break;
                }
                for &mv in moves.iter() {
                    let mv = BookMove::from_move(mv);
                    let next = board.play(mv).unwrap();
                    assert_eq!(hasher.child(&board, hash, mv), Some(hasher.of(&next)));
                    match mv.parts().unwrap() {
                        MoveParts::Drop { .. } => drops += 1,
                        MoveParts::Walk { to, promote, .. } => {
                            captures += u32::from(board.squares[usize::from(to)].is_some());
                            promotions += u32::from(promote);
                        }
                    }
                }
                seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                let mv = moves[(seed >> 33) as usize % moves.len()];
                let check = position.gives_check(mv);
                position.do_move(mv, check);
            }
        }
        assert!(drops.min(captures).min(promotions) > 200, "{drops} {captures} {promotions}");
    }
}
