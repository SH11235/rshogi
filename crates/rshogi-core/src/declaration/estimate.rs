//! 宣言の条件までの遠さの見積もり。

use crate::bitboard::king_effect;
use crate::movegen::{MoveList, generate_legal_all};
use crate::position::Position;
use crate::types::{Color, EnteringKingRule, Move, PieceType, Square};

const BIG_POINTS: i32 = 5;
const ZONE_PIECES: i32 = 10;

pub(super) fn legal_moves(pos: &Position) -> MoveList {
    let mut moves = MoveList::new();
    generate_legal_all(pos, &mut moves);
    moves
}

pub(super) fn has_legal_move(pos: &Position) -> bool {
    // 空いた升は必ずあるので、行き所の制限が無い駒を持ち、王手でなければ必ず打てる。
    let hand = pos.hand(pos.side_to_move());
    let can_drop = !pos.in_check()
        && [
            PieceType::Gold,
            PieceType::Silver,
            PieceType::Bishop,
            PieceType::Rook,
        ]
        .iter()
        .any(|&piece| hand.count(piece) > 0);
    can_drop || !legal_moves(pos).is_empty()
}

pub(super) fn play(pos: &mut Position, mv: Move) {
    let check = pos.gives_check(mv);
    pos.do_move(mv, check);
}

/// 別の局面の手を、この局面の駒で作り直す。指せなければ `None`。
pub(super) fn transfer_move(pos: &Position, mv: Move) -> Option<Move> {
    pos.to_move(mv).filter(|&mv| pos.pseudo_legal(mv) && pos.is_legal(mv))
}

pub(super) fn piece_points(piece: PieceType) -> i32 {
    match piece {
        PieceType::King => 0,
        PieceType::Bishop | PieceType::Rook | PieceType::Horse | PieceType::Dragon => BIG_POINTS,
        _ => 1,
    }
}

/// 升にある駒の点数。空升と玉は 0。
pub(super) fn points_on(pos: &Position, sq: Square) -> i32 {
    let piece = pos.piece_on(sq);
    if piece.is_none() {
        0
    } else {
        piece_points(piece.piece_type())
    }
}

/// 宣言する側から見た局面の特徴。1 手の影響を、局面を動かさずに足し引きできる形で持つ。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Features {
    zone_pieces: i32,
    points: i32,
    /// 盤上のどこにあるかを問わない、持っている全部の駒の点数
    total: i32,
    /// 玉が敵陣に入るまでの段数
    king_rows: i32,
}

/// 誰がどの規則で宣言するか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Goal {
    pub(super) who: Color,
    pub(super) rule: EnteringKingRule,
    required: i32,
}

impl Goal {
    pub(super) fn new(pos: &Position, who: Color, rule: EnteringKingRule) -> Option<Self> {
        let required = pos.declaration_points_required(rule, who)? as i32;
        Some(Self {
            who,
            rule,
            required,
        })
    }

    /// 手番側が今の局面で宣言できるか。
    pub(super) fn declares(&self, pos: &Position) -> bool {
        pos.declaration_win(self.rule) == Move::WIN
    }

    fn rows_to_zone(&self, sq: Square) -> i32 {
        let rank = sq.rank().index() as i32;
        match self.who {
            Color::Black => (rank - 2).max(0),
            Color::White => (6 - rank).max(0),
        }
    }

    pub(super) fn features(&self, pos: &Position) -> Features {
        let who = self.who;
        let info = pos.entering_king_point_info(who);
        let hand = pos.hand(who);
        let small: u32 = [
            PieceType::Pawn,
            PieceType::Lance,
            PieceType::Knight,
            PieceType::Silver,
            PieceType::Gold,
        ]
        .iter()
        .map(|&piece| hand.count(piece))
        .sum();
        let big = hand.count(PieceType::Bishop) + hand.count(PieceType::Rook);
        let board_big: u32 = [
            PieceType::Bishop,
            PieceType::Rook,
            PieceType::Horse,
            PieceType::Dragon,
        ]
        .iter()
        .map(|&piece| pos.pieces(who, piece).count())
        .sum();
        Features {
            zone_pieces: info.enemy_zone_pieces as i32,
            points: info.points as i32,
            total: small as i32 + BIG_POINTS * big as i32 + pos.pieces_c(who).count() as i32 - 1
                + (BIG_POINTS - 1) * board_big as i32,
            king_rows: self.rows_to_zone(pos.king_square(who)),
        }
    }

    /// 宣言までに要る手数の目安。王手が掛かっていなければ、0 は宣言できることと同じ。
    pub(super) fn distance(&self, features: Features) -> u32 {
        let pieces = (ZONE_PIECES - features.zone_pieces).max(0);
        let points = (self.required - features.points).max(0);
        let shortage = (self.required - features.total).max(0);
        (features.king_rows + pieces.max((points + 1) / 2) + 3 * shortage) as u32
    }

    /// 宣言する側が `mv` (取る駒の点数は `captured`) を指した後の特徴。
    pub(super) fn after_own_move(
        &self,
        pos: &Position,
        mut features: Features,
        mv: Move,
        captured: i32,
    ) -> Features {
        let enters = i32::from(self.rows_to_zone(mv.to()) == 0);
        features.points += captured;
        features.total += captured;
        if mv.is_drop() {
            features.zone_pieces += enters;
            if enters == 0 {
                features.points -= piece_points(mv.drop_piece_type());
            }
            return features;
        }
        if pos.piece_on(mv.from()).piece_type() == PieceType::King {
            features.king_rows = self.rows_to_zone(mv.to());
            return features;
        }
        let change = enters - i32::from(self.rows_to_zone(mv.from()) == 0);
        features.zone_pieces += change;
        features.points += points_on(pos, mv.from()) * change;
        features
    }

    /// 相手が `sq` にある `points` 点の駒を取った後の特徴。
    pub(super) fn after_capture(
        &self,
        mut features: Features,
        sq: Square,
        points: i32,
    ) -> Features {
        if self.rows_to_zone(sq) == 0 {
            features.zone_pieces -= 1;
            features.points -= points;
        }
        features.total -= points;
        features
    }

    /// 相手の `mv` の後に、宣言する側が必ず宣言できるか。偽でも宣言できないとは限らない。
    pub(super) fn declares_after_reply(
        &self,
        pos: &Position,
        features: Features,
        mv: Move,
    ) -> bool {
        let captured = points_on(pos, mv.to());
        let features = if captured == 0 {
            features
        } else {
            self.after_capture(features, mv.to(), captured)
        };
        self.distance(features) == 0 && !pos.gives_check(mv)
    }

    /// 相手の駒ごとの脅威の大きさと、取られそうな自分の駒。
    pub(super) fn threats(&self, pos: &Position) -> ([i32; Square::NUM], [bool; Square::NUM]) {
        let (own, opponent) = (self.who, !self.who);
        let mut threat = [0i32; Square::NUM];
        let mut hanging = [false; Square::NUM];
        let king = pos.king_square(own);
        for sq in pos.pieces_c(own).iter() {
            if sq == king || self.rows_to_zone(sq) != 0 {
                continue;
            }
            let attackers = pos.attackers_to_c(sq, opponent);
            if attackers.is_empty() {
                continue;
            }
            let loses = points_on(pos, sq) > 1 || pos.attackers_to_c(sq, own).is_empty();
            hanging[sq.index()] = loses;
            for attacker in attackers.iter() {
                threat[attacker.index()] += if loses { 3 } else { 1 };
            }
        }
        for sq in king_effect(king).iter() {
            for attacker in pos.attackers_to_c(sq, opponent).iter() {
                threat[attacker.index()] += 1;
            }
        }
        (threat, hanging)
    }
}
