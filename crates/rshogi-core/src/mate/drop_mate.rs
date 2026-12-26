// 駒打ちによる1手詰め判定

use crate::bitboard::{
    Bitboard, gold_effect, knight_effect, lance_effect, pawn_effect, silver_effect,
};
use crate::mate::helpers::{MatePins, can_king_escape, can_piece_capture};
use crate::mate::king_zone::MateTargets;
use crate::mate::{bishop_step_effect, cross45_step_effect, rook_step_effect};
use crate::position::Position;
use crate::types::{Color, Move, PieceType};

/// 駒打ちによる1手詰めを判定
///
/// # Arguments
/// * `pos` - 局面（手番側が us の前提）
/// * `us` - 攻撃側の色
///
/// # Returns
/// 1手詰めの手があれば`Some(Move)`、なければ`None`
pub fn check_drop_mate(pos: &Position, us: Color) -> Option<Move> {
    check_drop_mate_with_pins(
        pos,
        us,
        &MatePins::<false>::new(pos),
        MateTargets::unfiltered(pos, us),
    )
}

pub(super) fn check_drop_mate_with_pins<const LAZY: bool>(
    pos: &Position,
    us: Color,
    pins: &MatePins<'_, LAZY>,
    targets: MateTargets,
) -> Option<Move> {
    let them = !us;
    let sq_king = pos.king_square(them);

    let pinned = || pins.blockers(them) & pos.pieces_c(them);
    let our_hand = pos.hand(us);
    let occupied = pos.occupied();
    let bb_drop = !occupied;

    // 飛車を短く打つ場合
    if our_hand.has(PieceType::Rook) {
        let mut bb = rook_step_effect(sq_king) & targets.rook_drops() & bb_drop;
        while bb.is_not_empty() {
            let to = bb.pop();
            if !pos.has_attacker(us, to, occupied) {
                continue;
            }
            let bb_attacks = rook_step_effect(to);
            if can_king_escape(pos, them, to, bb_attacks, occupied) {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), occupied) {
                continue;
            }
            return Some(Move::new_drop(PieceType::Rook, to));
        }
    }

    // 香を短く打つ場合
    if our_hand.has(PieceType::Lance) {
        let mut bb = pawn_effect(them, sq_king) & targets.rook_drops() & bb_drop;
        if bb.is_not_empty() {
            let to = bb.pop();
            if pos.has_attacker(us, to, occupied) {
                let bb_attacks = lance_effect(us, to, Bitboard::EMPTY);
                if !can_king_escape(pos, them, to, bb_attacks, occupied)
                    && !can_piece_capture(pos, them, to, pinned(), occupied)
                {
                    return Some(Move::new_drop(PieceType::Lance, to));
                }
            }
        }
    }

    // 角を短く打つ
    if our_hand.has(PieceType::Bishop) {
        let mut bb = cross45_step_effect(sq_king) & targets.bishop_drops() & bb_drop;
        while bb.is_not_empty() {
            let to = bb.pop();
            if !pos.has_attacker(us, to, occupied) {
                continue;
            }
            let bb_attacks = bishop_step_effect(to);
            if can_king_escape(pos, them, to, bb_attacks, occupied) {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), occupied) {
                continue;
            }
            return Some(Move::new_drop(PieceType::Bishop, to));
        }
    }

    // 金打ち
    if our_hand.has(PieceType::Gold) {
        let mut bb = gold_effect(them, sq_king) & targets.gold_drops() & bb_drop;
        if our_hand.has(PieceType::Rook) {
            bb &= !pawn_effect(us, sq_king);
        }
        while bb.is_not_empty() {
            let to = bb.pop();
            if !pos.has_attacker(us, to, occupied) {
                continue;
            }
            let bb_attacks = gold_effect(us, to);
            if can_king_escape(pos, them, to, bb_attacks, occupied) {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), occupied) {
                continue;
            }
            return Some(Move::new_drop(PieceType::Gold, to));
        }
    }

    // 銀打ち
    if our_hand.has(PieceType::Silver) {
        let mut bb = if our_hand.has(PieceType::Gold) {
            if our_hand.has(PieceType::Bishop) {
                Bitboard::EMPTY
            } else {
                silver_effect(them, sq_king) & (bb_drop & !gold_effect(them, sq_king))
            }
        } else {
            silver_effect(them, sq_king) & bb_drop
        };

        bb &= targets.silver_drops();
        while bb.is_not_empty() {
            let to = bb.pop();
            if !pos.has_attacker(us, to, occupied) {
                continue;
            }
            let bb_attacks = silver_effect(us, to);
            if can_king_escape(pos, them, to, bb_attacks, occupied) {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), occupied) {
                continue;
            }
            return Some(Move::new_drop(PieceType::Silver, to));
        }
    }

    // 桂打ち
    if targets.sealed() && our_hand.has(PieceType::Knight) {
        let mut bb = knight_effect(them, sq_king) & bb_drop;
        while bb.is_not_empty() {
            let to = bb.pop();
            if can_king_escape(pos, them, to, Bitboard::EMPTY, occupied) {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), occupied) {
                continue;
            }
            return Some(Move::new_drop(PieceType::Knight, to));
        }
    }

    None
}
