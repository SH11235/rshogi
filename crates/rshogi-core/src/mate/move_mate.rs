// 駒移動による1手詰め判定（近接王手のみを探索）
//
// 離し角・飛車による王手は未対応。

use crate::bitboard::{
    Bitboard, bishop_effect, dragon_effect, gold_effect, horse_effect, king_effect, knight_effect,
    lance_effect, rook_effect, silver_effect,
};
use crate::mate::helpers::{MatePins, can_king_escape_with_from, can_piece_capture};
use crate::mate::tables::{PieceTypeCheck, check_cand_bb};
use crate::mate::{
    aligned, bishop_step_effect, can_promote, cross45_step_effect, lance_step_effect,
    rook_step_effect,
};
use crate::position::Position;
use crate::types::{Color, Move, PieceType, Rank, Square};

/// 駒移動による1手詰めを判定（非打ち手のみ対象）
pub fn check_move_mate(pos: &Position, us: Color) -> Option<Move> {
    check_move_mate_with_pins(pos, us, &MatePins::<false>::new(pos))
}

pub(super) fn check_move_mate_with_pins<const LAZY: bool>(
    pos: &Position,
    us: Color,
    pins: &MatePins<'_, LAZY>,
) -> Option<Move> {
    if pos.in_check() {
        return None;
    }

    let them = !us;
    let sq_king = pos.king_square(them);
    let occupied = pos.occupied();

    // 両王手候補（相手玉をpinしている我駒）
    let dc_candidates = || pins.blockers(them);
    // 相手玉側でpinされている駒
    let pinned = || pins.blockers(them) & pos.pieces_c(them);
    // 自玉側のpin駒
    let our_pinned = || pins.blockers(us);
    let our_king = pos.king_square(us);

    // 移動可能先（自駒以外）
    let bb_move = !pos.pieces_c(us);
    let near_king = king_effect(sq_king);
    let targets = bb_move & near_king;

    // DRAGON
    for from in pos.pieces(us, PieceType::Dragon).iter() {
        if ((rook_step_effect(from) | king_effect(from)) & targets).is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut bb_check = dragon_effect(from, slide) & targets;
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            if !pos.has_attacker_except(us, to, slide, from) {
                continue;
            }
            let bb_attacks = if cross45_step_effect(sq_king).contains(to) {
                dragon_effect(to, slide)
            } else {
                rook_step_effect(to) | king_effect(to)
            };
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if can_piece_capture(
                pos,
                them,
                to,
                *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                slide,
            ) {
                continue;
            }
            return Some(Move::new_move(from, to, false));
        }
    }

    // ROOK
    for from in pos.pieces(us, PieceType::Rook).iter() {
        if (rook_step_effect(from) & targets).is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut bb_check = rook_effect(from, slide) & targets;
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            let promote = can_promote(us, from, to);
            if (!promote && !rook_step_effect(sq_king).contains(to))
                || !pos.has_attacker_except(us, to, slide, from)
            {
                continue;
            }
            let bb_attacks = if promote {
                if cross45_step_effect(sq_king).contains(to) {
                    dragon_effect(to, slide)
                } else {
                    rook_step_effect(to) | king_effect(to)
                }
            } else {
                rook_step_effect(to)
            };
            if !bb_attacks.contains(sq_king) {
                continue;
            }
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if dc_candidates().contains(from) {
                // 両王手なので合い利かず
            } else if can_piece_capture(
                pos,
                them,
                to,
                *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                slide,
            ) {
                continue;
            }

            return Some(Move::new_move(from, to, promote));
        }
    }

    // HORSE
    for from in pos.pieces(us, PieceType::Horse).iter() {
        if ((bishop_step_effect(from) | king_effect(from)) & targets).is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut bb_check = horse_effect(from, slide) & targets;
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            if !pos.has_attacker_except(us, to, slide, from) {
                continue;
            }
            let bb_attacks = bishop_step_effect(to) | king_effect(to);
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if dc_candidates().contains(from) && !aligned(from, to, sq_king) {
                // 両王手なので合い利かず
            } else if can_piece_capture(
                pos,
                them,
                to,
                *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                slide,
            ) {
                continue;
            }

            return Some(Move::new_move(from, to, false));
        }
    }

    // BISHOP
    for from in pos.pieces(us, PieceType::Bishop).iter() {
        if (bishop_step_effect(from) & targets).is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut bb_check = bishop_effect(from, slide) & targets;
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            let promote = can_promote(us, from, to);
            if (!promote && !bishop_step_effect(sq_king).contains(to))
                || !pos.has_attacker_except(us, to, slide, from)
            {
                continue;
            }
            let bb_attacks = if promote {
                bishop_step_effect(to) | king_effect(to)
            } else {
                bishop_step_effect(to)
            };
            if !bb_attacks.contains(sq_king) {
                continue;
            }
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if dc_candidates().contains(from) {
                // 両王手なので合い利かず
            } else if can_piece_capture(
                pos,
                them,
                to,
                *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                slide,
            ) {
                continue;
            }

            return Some(Move::new_move(from, to, promote));
        }
    }

    // LANCE（成りで詰まない場合、不成り串刺しも試す）
    let mut bb =
        check_cand_bb(us, PieceTypeCheck::Lance, sq_king) & pos.pieces(us, PieceType::Lance);
    while bb.is_not_empty() {
        let from = bb.pop();
        let slide = occupied ^ Bitboard::from_square(from);
        let bb_attacks_from = lance_effect(us, from, slide);
        let mut bb_check = bb_attacks_from & bb_move & gold_effect(them, sq_king);

        while bb_check.is_not_empty() {
            let to = bb_check.pop();

            let bb_attacks = if can_promote(us, from, to) {
                gold_effect(us, to)
            } else {
                lance_step_effect(us, to)
            };

            // 成り（または不成り）の利きが王を含むか
            if !bb_attacks.contains(sq_king) {
                // 成りでは王手にならない場合、直接 LANCE_NO_PRO へ
            } else {
                // toに味方の利きがfrom以外にない場合はスキップ
                // （toの駒が取られると王手が残らない）
                let attackers_to_us =
                    pos.attackers_to_color_occ(us, to, slide) ^ Bitboard::from_square(from);
                if attackers_to_us.is_empty() {
                    // toが味方利きで守られていない → LANCE_NO_PRO へ
                } else if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide) {
                    // 玉が逃げられる → LANCE_NO_PRO へ
                } else if pos.discovered(from, to, our_king, our_pinned()) {
                    // 自玉が素抜かれる → LANCE_NO_PRO へ
                } else if dc_candidates().contains(from) {
                    // 両王手なので合い利かず → 詰み
                    return Some(Move::new_move(from, to, can_promote(us, from, to)));
                } else if can_piece_capture(pos, them, to, pinned(), slide) {
                    // toの駒が取れる → LANCE_NO_PRO へ
                } else {
                    // 成りで詰み
                    return Some(Move::new_move(from, to, can_promote(us, from, to)));
                }
            }

            // LANCE_NO_PRO: 敵陣で不成りで串刺しにする王手
            if (us == Color::Black && to.rank() == Rank::Rank3)
                || (us == Color::White && to.rank() == Rank::Rank7)
            {
                let bb_skewer = lance_step_effect(us, to);
                if !bb_skewer.contains(sq_king) {
                    continue;
                }
                let attackers_to_us =
                    pos.attackers_to_color_occ(us, to, slide) ^ Bitboard::from_square(from);
                if attackers_to_us.is_empty() {
                    continue;
                }
                if can_king_escape_with_from(pos, them, from, to, bb_skewer, slide)
                    || pos.discovered(from, to, our_king, our_pinned())
                {
                    continue;
                }
                // 串刺しでの両王手はありえない
                if can_piece_capture(pos, them, to, pinned(), slide) {
                    continue;
                }
                return Some(Move::new_move(from, to, false));
            }
        }
    }

    // GOLD相当（Gold/ProPawn/ProLance/ProKnight/ProSilver）
    let gold_like = pos.golds_c(us);
    let mut bb = check_cand_bb(us, PieceTypeCheck::Gold, sq_king) & gold_like;
    while bb.is_not_empty() {
        let from = bb.pop();
        let mut bb_check = gold_effect(us, from) & gold_effect(them, sq_king) & bb_move; // 近接のみ
        if bb_check.is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            if !pos.has_attacker_except(us, to, slide, from) {
                continue;
            }
            let bb_attacks = gold_effect(us, to);
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if dc_candidates().contains(from) && !aligned(from, to, sq_king) {
                // 両王手なので合い利かず
            } else if can_piece_capture(
                pos,
                them,
                to,
                *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                slide,
            ) {
                continue;
            }
            return Some(Move::new_move(from, to, false));
        }
    }

    // SILVER
    let mut bb =
        check_cand_bb(us, PieceTypeCheck::Silver, sq_king) & pos.pieces(us, PieceType::Silver);
    while bb.is_not_empty() {
        let from = bb.pop();
        let mut bb_check = silver_effect(us, from) & targets;
        if bb_check.is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            let bb_attacks_s = silver_effect(us, to);
            if bb_attacks_s.contains(sq_king)
                && pos.has_attacker_except(us, to, slide, from)
                && !can_king_escape_with_from(pos, them, from, to, bb_attacks_s, slide)
                && !pos.discovered(from, to, our_king, our_pinned())
                && (dc_candidates().contains(from) && !aligned(from, to, sq_king)
                    || !can_piece_capture(
                        pos,
                        them,
                        to,
                        *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                        slide,
                    ))
            {
                return Some(Move::new_move(from, to, false));
            }

            if can_promote(us, from, to) {
                let bb_attacks_g = gold_effect(us, to);
                if bb_attacks_g.contains(sq_king)
                    && pos.has_attacker_except(us, to, slide, from)
                    && !can_king_escape_with_from(pos, them, from, to, bb_attacks_g, slide)
                    && !pos.discovered(from, to, our_king, our_pinned())
                    && (dc_candidates().contains(from) && !aligned(from, to, sq_king)
                        || !can_piece_capture(
                            pos,
                            them,
                            to,
                            *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                            slide,
                        ))
                {
                    return Some(Move::new_move(from, to, true));
                }
            }
        }
    }

    // KNIGHT
    let mut bb =
        check_cand_bb(us, PieceTypeCheck::Knight, sq_king) & pos.pieces(us, PieceType::Knight);
    while bb.is_not_empty() {
        let from = bb.pop();
        let mut bb_check = knight_effect(us, from) & bb_move; // 近接のみ
        if bb_check.is_empty() {
            continue;
        }
        let slide = occupied ^ Bitboard::from_square(from);
        let mut new_pin = None;

        while bb_check.is_not_empty() {
            let to = bb_check.pop();
            let bb_attacks = knight_effect(us, to);
            if bb_attacks.contains(sq_king)
                && !can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                && !pos.discovered(from, to, our_king, our_pinned())
                && (dc_candidates().contains(from)
                    || !can_piece_capture(
                        pos,
                        them,
                        to,
                        *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                        slide,
                    ))
            {
                return Some(Move::new_move(from, to, false));
            }

            if can_promote(us, from, to) {
                let bb_attacks_g = gold_effect(us, to);
                if bb_attacks_g.contains(sq_king)
                    && pos.has_attacker_except(us, to, slide, from)
                    && !can_king_escape_with_from(pos, them, from, to, bb_attacks_g, slide)
                    && !pos.discovered(from, to, our_king, our_pinned())
                    && (dc_candidates().contains(from)
                        || !can_piece_capture(
                            pos,
                            them,
                            to,
                            *new_pin.get_or_insert_with(|| pos.pinned_pieces_excluding(them, from)),
                            slide,
                        ))
                {
                    return Some(Move::new_move(from, to, true));
                }
            }
        }
    }

    // PAWN（不成）
    if (check_cand_bb(us, PieceTypeCheck::PawnWithNoPro, sq_king) & pos.pieces(us, PieceType::Pawn))
        .is_not_empty()
    {
        let delta_to = if us == Color::Black {
            Square::DELTA_D
        } else {
            Square::DELTA_U
        };
        if let Some(to) = sq_king.offset(delta_to) {
            if pos.pieces_c(us).contains(to) {
                // 味方駒がいる
            } else if let Some(from) = to.offset(delta_to) {
                if !pos.pieces(us, PieceType::Pawn).contains(from) {
                    // 候補に歩がない
                } else if can_promote(us, from, to) {
                    // 成りでの判定に任せる
                } else {
                    let slide = occupied ^ Bitboard::from_square(from);
                    if pos.has_attacker_except(us, to, slide, from)
                        && !can_king_escape_with_from(pos, them, from, to, Bitboard::EMPTY, slide)
                        && !pos.discovered(from, to, our_king, our_pinned())
                        && !can_piece_capture(pos, them, to, pinned(), slide)
                    {
                        return Some(Move::new_move(from, to, false));
                    }
                }
            }
        }
    }

    // PAWN（成り）
    let mut bb =
        check_cand_bb(us, PieceTypeCheck::PawnWithPro, sq_king) & pos.pieces(us, PieceType::Pawn);
    while bb.is_not_empty() {
        let from = bb.pop();
        let delta_to = if us == Color::Black {
            Square::DELTA_U
        } else {
            Square::DELTA_D
        };
        if let Some(to) = from.offset(delta_to) {
            if pos.pieces_c(us).contains(to) {
                continue;
            }

            let bb_attacks = gold_effect(us, to);
            if !bb_attacks.contains(sq_king) {
                continue;
            }
            let slide = occupied ^ Bitboard::from_square(from);
            if !pos.has_attacker_except(us, to, slide, from) {
                continue;
            }
            if can_king_escape_with_from(pos, them, from, to, bb_attacks, slide)
                || pos.discovered(from, to, our_king, our_pinned())
            {
                continue;
            }
            if can_piece_capture(pos, them, to, pinned(), slide) {
                continue;
            }
            return Some(Move::new_move(from, to, true));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use crate::position::Position;

    #[test]
    fn test_lance_promo_mate_6f6g() {
        // 後手番: 6fの後手香が6g成で詰み (成金が7gの先手玉に王手)
        // RS の mate_1ply がこの詰みを検出できないバグの再現テスト
        let sfen =
            "1+B1g3nl/3r1kg2/1s2pp1p1/2p2bs1p/p4Np2/1SPl1P1PP/1GK1PS3/7R1/1N3G2L w NL3P3p 56";
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();

        let mv = super::check_move_mate(&pos, crate::types::Color::White);
        assert!(mv.is_some(), "mate_1ply should find 6f6g+ (lance promotion to gold)");
        let mv = mv.unwrap();
        assert_eq!(mv.to_usi(), "6f6g+", "expected move 6f6g+");
    }

    #[test]
    fn test_knight_promo_gold_check_from_candidate_table() {
        // 先手: 桂2四・銀3二・金2三・玉5九 / 後手: 玉1一
        // 桂2四→1二成（金）と金2三→1二の両方が有効な詰みとして検出される
        // CHECK_CAND_BB由来で金相当の駒が候補として列挙されることの確認
        let sfen = "8k/6S2/7G1/7N1/9/9/9/9/4K4 b - 1";
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();

        let mv = super::check_move_mate(&pos, crate::types::Color::Black);
        assert!(mv.is_some(), "mate should be found");
    }
}
