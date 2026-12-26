//! 探す形を、升ごと・駒ごとの費用の表にする。

use rshogi_core::types::PieceType;

use super::{Cell, Metric, Query, SCALE};
use crate::key::{Board, KING, WHITE};

/// 空きか駒を表す [`Piece`](rshogi_core::types::Piece) の値。
pub(super) const VALUES: [u8; 29] = {
    let mut values = [0; 29];
    let mut i = 1;
    while i < 15 {
        values[i] = i as u8;
        values[i + 14] = i as u8 | WHITE;
        i += 1;
    }
    values
};

/// 局面との近さを足し算で求める表。
#[derive(Clone, Debug)]
pub(super) struct Cost {
    /// 升 → 駒の値 → 費用。
    pub(super) squares: [[u16; 32]; 81],
    /// 先後 → 駒種 → 枚数 → 費用。
    pub(super) hands: [[[u16; 19]; 8]; 2],
    /// 手番 → 費用。
    pub(super) turn: [u16; 2],
}

impl Cost {
    fn new(query: &Query, metric: Metric) -> Self {
        let shape = Shape::new(query);
        let mut cost = Self {
            squares: [[0; 32]; 81],
            hands: [[[0; 19]; 8]; 2],
            turn: [0; 2],
        };
        // 探す形で升が決まっている玉。
        let kings = [KING, KING | WHITE].into_iter().filter(|&king| {
            let only_king = |cell: &Cell| {
                VALUES.iter().all(|&value| (cell.doubt(value) == 0) == (value == king))
            };
            query.squares.iter().any(only_king)
        });
        let kings: Vec<u8> = kings.collect();
        for (sq, (cell, costs)) in query.squares.iter().zip(&mut cost.squares).enumerate() {
            let Some((wanted, _)) = cell.guess() else {
                // 玉は必ず 1 枚ずつあるので、見ない升にいれば、決まった升にはいない。
                for &king in kings.iter().filter(|_| metric == Metric::Weighted) {
                    costs[usize::from(king)] = (shape.stray(king, sq) * SCALE) as u16;
                }
                continue;
            };
            for value in VALUES {
                let points = match metric {
                    Metric::Squares => 1,
                    Metric::Weighted => shape.weight(wanted.raw(), sq) + shape.stray(value, sq),
                };
                costs[usize::from(value)] = (points * cell.doubt(value)) as u16;
            }
        }
        if let Some(hands) = query.hands {
            for (hand, costs) in hands.iter().zip(&mut cost.hands) {
                for piece_type in PieceType::HAND_PIECES {
                    let points = match (metric, piece_type) {
                        (Metric::Squares, _) | (_, PieceType::Pawn) => 1,
                        (_, PieceType::Lance) => 2,
                        (_, PieceType::Bishop) => 4,
                        (_, PieceType::Rook) => 5,
                        _ => 3,
                    };
                    let wanted = hand.count(piece_type);
                    for (count, cost) in (0..).zip(&mut costs[piece_type as usize]) {
                        *cost = (wanted.abs_diff(count) * points * SCALE) as u16;
                    }
                }
            }
        }
        if let Some(turn) = query.turn {
            cost.turn[!turn as usize] = SCALE as u16;
        }
        cost
    }

    /// 持ち駒の費用が全部 0 か。
    pub(super) fn ignores_hands(&self) -> bool {
        self.hands.as_flattened().as_flattened().iter().all(|&cost| cost == 0)
    }

    fn distance(&self, board: &Board) -> u32 {
        let squares = board.squares.iter().zip(&self.squares);
        let squares = squares.map(|(piece, costs)| u32::from(costs[usize::from(piece.raw())]));
        let hands = board.hands.iter().zip(&self.hands).flat_map(|(hand, costs)| {
            PieceType::HAND_PIECES.map(|piece_type| {
                // 駒の数を確かめていない盤も渡せるので、表の外を引かない。
                let count = hand.count(piece_type).min(18) as usize;
                u32::from(costs[piece_type as usize][count])
            })
        });
        u32::from(self.turn[board.turn as usize]) + squares.sum::<u32>() + hands.sum::<u32>()
    }
}

/// 探す形と [`Metric`] から作る、局面との近さの物差し。小さいほど近い。
#[derive(Clone, Debug)]
pub struct Measure {
    /// 探した向きのままと、反転した向き。
    pub(super) costs: [Cost; 2],
}

impl Measure {
    /// 物差しを作る。
    pub fn new(query: &Query, metric: Metric) -> Self {
        Self {
            costs: [query, &query.flipped()].map(|query| Cost::new(query, metric)),
        }
    }

    /// 局面 1 つの近さと、反転した向きのほうが近いか。[`SCALE`] が 1 点。
    ///
    /// 定跡ファイルに無い局面 (足した分など) を、探した結果と並べて比べるときに使う。
    pub fn distance(&self, board: &Board) -> (u32, bool) {
        let [straight, flipped] = [0, 1].map(|i| self.costs[i].distance(board));
        (straight.min(flipped), flipped < straight)
    }
}

/// 探す盤で一番ありそうな駒の並び。
struct Shape {
    /// 見ない升は `None`。
    squares: [Option<u8>; 81],
}

impl Shape {
    fn new(query: &Query) -> Self {
        Self {
            squares: std::array::from_fn(|sq| {
                query.squares[sq].guess().map(|(piece, _)| piece.raw())
            }),
        }
    }

    /// 探す盤で `value` の駒がある升。読み違えた盤では、玉も 1 つとは限らない。
    fn places(&self, value: u8) -> impl Iterator<Item = usize> {
        (0..81).filter(move |&sq| self.squares[sq] == Some(value))
    }

    /// 駒が升 `sq` にあるかどうかの重さ。空きは 0。
    fn weight(&self, value: u8, sq: usize) -> u32 {
        let near_king = || self.places(value & WHITE | KING).any(|king| steps(king, sq) <= 2);
        match PieceType::from_u8(value & 15) {
            None => 0,
            // 残りは、動いた距離として [`Shape::stray`] で数える。
            Some(PieceType::King) => 1,
            Some(PieceType::Pawn) if matches!(sq / 9, 0 | 8) => 1,
            Some(PieceType::Pawn | PieceType::Lance) => 2,
            Some(PieceType::Knight) => 3,
            Some(PieceType::Silver | PieceType::Gold) if !near_king() => 4,
            Some(PieceType::Rook) => 8,
            Some(_) => 6,
        }
    }

    /// 升 `sq` に、探す盤とは違う駒があることの重さ。同じ駒が近くにあったなら、そこから動いたとみて軽くする。
    fn stray(&self, value: u8, sq: usize) -> u32 {
        let full = self.weight(value, sq);
        let nearest = || self.places(value).map(|at| steps(at, sq)).min().unwrap_or(9);
        match PieceType::from_u8(value & 15) {
            None => 0,
            Some(PieceType::King) => {
                // 隅の玉は、隣の升でも別の囲いになる。
                let corner = |sq: usize| matches!(sq, 0 | 8 | 72 | 80);
                let is_close = |from: usize| steps(from, sq) <= 1 && !corner(from);
                match nearest() {
                    _ if !corner(sq) && self.places(value).any(is_close) => 3,
                    0..=2 => 13,
                    _ => 19,
                }
            }
            // 飛の筋が同じなら、戦型は変わらない。
            Some(PieceType::Rook) if self.places(value).any(|at| at / 9 == sq / 9) => 2,
            Some(PieceType::Rook) if nearest() <= 1 => 5,
            Some(PieceType::Rook) => full,
            Some(_) if nearest() <= 1 => full.div_ceil(2),
            Some(_) => full,
        }
    }
}

/// 玉の動きで何手離れているか。
pub(super) fn steps(a: usize, b: usize) -> usize {
    (a / 9).abs_diff(b / 9).max((a % 9).abs_diff(b % 9))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::types::Piece;

    fn board(sfen: &str) -> Board {
        Board::from_sfen(sfen).unwrap().0
    }

    /// 玉が動いた、飛が筋を替えた、金が隣へ動いた、歩を突いた、の順に大きく違う。
    #[test]
    fn differences_people_look_at_weigh_more() {
        let base = "4k4/9/9/9/9/9/1P5P1/7R1/4KG3 b -";
        let distance = |from: &str, to: &str| {
            Measure::new(&Query::of(&board(from)), Metric::Weighted).distance(&board(to)).0
        };
        let far_first = [
            "4k4/9/9/9/9/9/1P5P1/7R1/1K3G3 b -",
            "4k4/9/9/9/9/9/1P5P1/1R7/4KG3 b -",
            "4k4/9/9/9/9/7R1/1P5P1/9/4KG3 b -",
            "4k4/9/9/9/9/9/1P5P1/5G1R1/4K4 b -",
            "4k4/9/9/9/9/1P7/7P1/7R1/4KG3 b -",
            base,
        ]
        .map(|sfen| distance(base, sfen));
        assert!(far_first.is_sorted_by(|a, b| a > b) && far_first[5] == 0, "{far_first:?}");
        // 隅の玉は 1 マスでも遠い。どちらの局面から測っても同じ。
        let [corner, beside, next] = [
            "4k4/9/9/9/9/9/9/9/K8 b -",
            "4k4/9/9/9/9/9/9/9/1K7 b -",
            "4k4/9/9/9/9/9/9/9/2K6 b -",
        ];
        assert!(distance(corner, beside) > distance(beside, next));
        assert_eq!(distance(corner, beside), distance(beside, corner));
        // 玉だけの形でも、玉が見ない升のどこにいるかを比べる。
        let king = Query::pieces_of(&board("9/9/9/9/9/9/9/9/4K4 b -"));
        let king = Measure::new(&king, Metric::Weighted);
        let near = king.distance(&board("k8/9/9/9/9/9/9/9/3K5 b -")).0;
        assert!(0 < near && near < king.distance(&board("k8/9/9/9/9/9/9/9/K8 b -")).0);
    }

    #[test]
    fn doubt_grows_as_the_candidate_gets_less_likely() {
        let candidates = [
            (Piece::B_GOLD, 0.3),
            (Piece::B_SILVER, 0.6),
            (Piece::NONE, 0.05),
        ];
        let cell = Cell::Maybe(candidates.to_vec());
        let likely_first = [Piece::B_SILVER, Piece::B_GOLD, Piece::NONE, Piece::B_PAWN];
        let doubts = likely_first.map(|piece| cell.doubt(piece.raw()));
        assert!(doubts.is_sorted_by(|a, b| a < b), "{doubts:?}");
        assert_eq!((doubts[0], doubts[3]), (0, SCALE));
        for unknown in [vec![], vec![(Piece::B_PAWN, f32::NAN)]] {
            let cell = Cell::Maybe(unknown);
            assert!(VALUES.iter().all(|&value| cell.doubt(value) == 0));
        }
    }
}
