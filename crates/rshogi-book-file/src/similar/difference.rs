//! 探した形と見つかった局面の違いを、人が言葉にする単位に分ける。

use rshogi_core::types::{Color, Piece, PieceType};

use super::Query;
use super::cost::steps;
use crate::key::Board;

/// 升と、そこにある駒。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placed {
    /// 升。(筋 - 1) * 9 + (段 - 1)。
    pub square: u8,
    /// 駒。
    pub piece: Piece,
}

impl Placed {
    fn is_pawn_on(self, color: Color, file: u8) -> bool {
        self.piece == Piece::new(color, PieceType::Pawn) && self.square / 9 == file
    }
}

/// 違いの 1 項目。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Difference {
    /// 同じ駒が別の升にあるか、同じ升で成りだけが違う。
    Moved {
        /// 探した形での升と駒。
        from: Placed,
        /// 見つかった局面での升と駒。
        to: Placed,
    },
    /// 探した形にだけある駒。
    Missing(Placed),
    /// 見つかった局面にだけある駒。
    Added(Placed),
    /// 同じ筋の歩が、先手・後手とも一方の盤にだけある。
    PawnsTraded {
        /// 歩のある盤での、先手・後手の歩の升。
        squares: [u8; 2],
        /// 見つかった局面のほうで歩が無くなっているか。
        traded: bool,
    },
    /// 持ち駒の枚数の差。歩の交換で増えた分と減った分は除いてある。
    Hand {
        /// 持ち主。
        color: Color,
        /// 駒。
        piece_type: PieceType,
        /// 見つかった局面のほうが何枚多いか。
        change: i8,
    },
    /// 手番。
    Turn {
        /// 見つかった局面の手番。
        found: Color,
    },
}

/// 違いの大きさ ([`gap`]) がこれより小さい局面は、並べて見せるほどの違いが無い。
///
/// 歩なら 2 つ、角や金銀なら 1 つが近くへ動いたくらいまで。
pub const SAME_SHAPE: u32 = 250;

impl Difference {
    /// 違いの大きさ。歩が 1 つ動いたときを 100 とする。
    ///
    /// 似た局面を並べる近さ ([`Measure`](super::Measure)) とは別のもので、見せる順番と、[`Groups`] の
    /// まとめ方に使う。
    pub fn weight(&self) -> u32 {
        let of = |piece: Piece| match piece.piece_type().unpromote() {
            PieceType::Pawn | PieceType::Lance => 100,
            PieceType::Knight => 120,
            PieceType::Bishop => 200,
            PieceType::Rook | PieceType::King => 250,
            _ => 160,
        };
        match *self {
            Self::Moved { from, to } => {
                let file = from.square / 9;
                let same_file = file == to.square / 9;
                match from.piece.piece_type().unpromote() {
                    PieceType::Pawn if matches!(file, 0 | 8) => 50,
                    PieceType::Pawn => 100,
                    PieceType::Rook if same_file => 120,
                    _ => {
                        let steps = steps(usize::from(from.square), usize::from(to.square));
                        of(from.piece) + 30 * steps.saturating_sub(1) as u32
                    }
                }
            }
            Self::Missing(placed) | Self::Added(placed) => {
                if placed.piece.piece_type() == PieceType::Pawn {
                    120
                } else {
                    of(placed.piece) * 3 / 2
                }
            }
            Self::PawnsTraded { .. } => 120,
            Self::Hand {
                piece_type, change, ..
            } => {
                let each = if piece_type == PieceType::Pawn {
                    30
                } else {
                    50
                };
                each * u32::from(change.unsigned_abs())
            }
            Self::Turn { .. } => 40,
        }
    }
}

/// 違いの大きさの和。
pub fn gap(differences: &[Difference]) -> u32 {
    differences.iter().map(Difference::weight).sum()
}

impl Query {
    /// 見つかった局面との違いを、大きい順に返す。
    ///
    /// 見ない升と、分からない持ち駒・手番は比べない。候補の確率がある升では、一番確率の高い駒があるものと
    /// して比べ、見つかった駒の確率も同じなら違いに数えない。`found` は、[`Hit::key`](super::Hit::key) の
    /// ように探した形と同じ向きの局面にする。
    pub fn differences(&self, found: &Board) -> Vec<Difference> {
        let (mut gone, mut come) = (Vec::new(), Vec::new());
        for ((square, cell), &piece) in (0..).zip(&self.squares).zip(&found.squares) {
            let Some((wanted, _)) = cell.guess().filter(|_| cell.doubt(piece.raw()) > 0) else {
                continue;
            };
            for (piece, list) in [(wanted, &mut gone), (piece, &mut come)] {
                if piece.is_some() {
                    list.push(Placed { square, piece });
                }
            }
        }
        let mut differences = Vec::new();
        while let Some((i, j)) = nearest_pair(&gone, &come) {
            let (from, to) = (gone.remove(i), come.remove(j));
            differences.push(Difference::Moved { from, to });
        }
        // 先手・後手の持ち歩が、歩の交換だけで何枚変わるか。
        let mut from_trades = 0;
        for (list, traded) in [(&mut gone, true), (&mut come, false)] {
            for file in 0..9 {
                let find = |color| list.iter().position(|placed| placed.is_pawn_on(color, file));
                if let Some((black, white)) = find(Color::Black).zip(find(Color::White)) {
                    let squares = [list[black].square, list[white].square];
                    differences.push(Difference::PawnsTraded { squares, traded });
                    list.retain(|placed| !squares.contains(&placed.square));
                    from_trades += if traded { 1 } else { -1 };
                }
            }
        }
        differences.extend(gone.into_iter().map(Difference::Missing));
        differences.extend(come.into_iter().map(Difference::Added));
        let hands = self.hands.into_iter().flat_map(|hands| hands.into_iter().zip(found.hands));
        for (color, (wanted, found)) in [Color::Black, Color::White].into_iter().zip(hands) {
            for piece_type in PieceType::HAND_PIECES {
                let expected = if piece_type == PieceType::Pawn {
                    from_trades
                } else {
                    0
                };
                let change =
                    found.count(piece_type) as i8 - wanted.count(piece_type) as i8 - expected;
                if change != 0 {
                    differences.push(Difference::Hand {
                        color,
                        piece_type,
                        change,
                    });
                }
            }
        }
        if self.turn.is_some_and(|turn| turn != found.turn) {
            differences.push(Difference::Turn { found: found.turn });
        }
        differences.sort_by_key(|difference| std::cmp::Reverse(difference.weight()));
        differences
    }
}

/// 同じ駒 (成りは問わない) の組のうち、一番近いもの。歩は同じ筋だけを組にする。
fn nearest_pair(gone: &[Placed], come: &[Placed]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize, usize)> = None;
    for (i, from) in gone.iter().enumerate() {
        for (j, to) in come.iter().enumerate() {
            let same = from.piece.unpromote() == to.piece.unpromote();
            let is_pawn = from.piece.piece_type().unpromote() == PieceType::Pawn;
            if !same || is_pawn && from.square / 9 != to.square / 9 {
                continue;
            }
            let steps = steps(usize::from(from.square), usize::from(to.square));
            if best.is_none_or(|(least, ..)| steps < least) {
                best = Some((steps, i, j));
            }
        }
    }
    best.map(|(_, i, j)| (i, j))
}

/// 近いもの同士をまとめ、代表だけを並べるために使う。
///
/// 近い順に [`Groups::add`] へ渡すと、違いの大きさが上限より小さい代表がすでにあれば、その組に入れる。
#[derive(Clone, Debug)]
pub struct Groups {
    limit: u32,
    leaders: Vec<Query>,
}

impl Groups {
    /// 違いの大きさ ([`gap`]) が `limit` より小さいものをまとめる。普段は [`SAME_SHAPE`]。
    pub fn new(limit: u32) -> Self {
        Self {
            limit,
            leaders: Vec::new(),
        }
    }

    /// 局面を足し、入った組の番号を返す。番号が足す前の [`Groups::len`] と同じなら、新しい組の代表。
    pub fn add(&mut self, board: &Board) -> usize {
        let joins = |leader: &Query| gap(&leader.differences(board)) < self.limit;
        self.leaders.iter().position(joins).unwrap_or_else(|| {
            self.leaders.push(Query::of(board));
            self.leaders.len() - 1
        })
    }

    /// 組の数。
    pub fn len(&self) -> usize {
        self.leaders.len()
    }

    /// まだ 1 つも足していないか。
    pub fn is_empty(&self) -> bool {
        self.leaders.is_empty()
    }
}
