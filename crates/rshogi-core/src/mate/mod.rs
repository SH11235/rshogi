// 1手詰め探索 と df-pn 詰み探索

pub mod dfpn;
pub mod drop_mate;
pub mod helpers;
mod king_zone;
pub mod move_mate;
pub mod tables;

use crate::bitboard::{BISHOP_STEP, Bitboard, RANK_BB, ROOK_STEP, king_effect, line_bb};
use crate::position::Position;
use crate::types::{Color, Move, Square};

/// 成りが選択肢に入るか
#[inline]
pub fn can_promote(c: Color, from: Square, to: Square) -> bool {
    let enemy = enemy_field(c);
    enemy.contains(from) || enemy.contains(to)
}

/// 移動先が敵陣かどうか
#[inline]
pub fn can_promote_to(c: Color, to: Square) -> bool {
    enemy_field(c).contains(to)
}

/// 3点が一直線上に並ぶか
#[inline]
pub fn aligned(s1: Square, s2: Square, s3: Square) -> bool {
    let line = line_bb(s1, s2);
    line.contains(s3)
}

/// 盤上の駒を考慮しない飛車の利き
#[inline]
pub fn rook_step_effect(sq: Square) -> Bitboard {
    ROOK_STEP[sq.index()]
}

/// 盤上の駒を考慮しない角の利き
#[inline]
pub fn bishop_step_effect(sq: Square) -> Bitboard {
    BISHOP_STEP[sq.index()]
}

/// 盤上の駒を考慮しない香の利き
#[inline]
pub fn lance_step_effect(us: Color, sq: Square) -> Bitboard {
    crate::bitboard::lance_step_effect(us, sq)
}

/// 斜め1ステップの利き
#[inline]
pub fn cross45_step_effect(sq: Square) -> Bitboard {
    bishop_step_effect(sq) & king_effect(sq)
}

/// 盤上の駒を考慮しない女王の利き
#[inline]
pub fn queen_step_effect(sq: Square) -> Bitboard {
    rook_step_effect(sq) | bishop_step_effect(sq)
}

/// 敵陣（成りが可能な段）
#[inline]
fn enemy_field(us: Color) -> Bitboard {
    match us {
        Color::Black => RANK_BB[0] | RANK_BB[1] | RANK_BB[2],
        Color::White => RANK_BB[6] | RANK_BB[7] | RANK_BB[8],
    }
}

/// 1手詰め判定（簡易版）
///
/// 王手がかかっていない局面で1手詰めかどうかを判定する。
/// 近接王手の候補をテーブルで絞り込む。
pub fn mate_1ply(pos: &mut Position) -> Option<Move> {
    mate_1ply_impl::<false>(pos)
}

pub(crate) fn mate_1ply_with_lazy_pins(pos: &Position) -> Option<Move> {
    mate_1ply_impl::<true>(pos)
}

fn mate_1ply_impl<const LAZY: bool>(pos: &Position) -> Option<Move> {
    // 王手がかかっている局面では判定しない
    if pos.in_check() {
        return None;
    }

    let us = pos.side_to_move();
    let targets = king_zone::MateTargets::new(pos, us);
    let pins = helpers::MatePins::<LAZY>::new(pos);
    if (targets.has_drops() || targets.sealed())
        && let Some(mv) = drop_mate::check_drop_mate_with_pins(pos, us, &pins, targets)
    {
        return Some(mv);
    }
    if targets.has_moves() || targets.sealed() {
        return move_mate::check_move_mate_with_pins(pos, us, &pins, targets);
    }
    None
}

/// 1手詰め判定の初期化
///
/// CHECK_AROUND_BB、NEXT_SQUAREテーブルを初期化する。
/// この関数は起動時に一度だけ呼ばれる。
pub fn init() {
    // LazyLockを使用するため、最初のアクセス時に自動的に初期化される
    let _ = &*tables::CHECK_AROUND_BB;
    let _ = &*tables::NEXT_SQUARE;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mate_by_new(sfen: &str) -> Option<Move> {
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        super::mate_1ply(&mut pos)
    }

    #[test]
    fn test_move_mate_gold_like_2hop() {
        // 後手番、7gのと金(ProPawn)が6hの金を取って王手→詰み
        // check_cand_bb の Gold 2-hop 計算がないと検出できない
        let sfen = "ln1gk2nl/1rs6/2pppp+R+B1/p7p/9/2P5P/P1+pP+bPP2/3G2S2/LN2KG1NL w GSs5p 38";
        let mv = mate_by_new(sfen);
        assert!(mv.is_some(), "mate_1ply should find 7g6h mate");
        assert_eq!(mv.unwrap().to_usi(), "7g6h");
    }

    #[test]
    fn test_dragon_move_not_false_mate_when_avoid_is_pinner_square() {
        // 回帰テスト:
        // DRAGON近接王手判定で new_pin = pinned_pieces_excluding(them, from) を使う局面。
        // avoid=from が pinner 候補から除外されないと、受け側の駒が偽pinとなり
        // can_piece_capture が誤って失敗して偽の1手詰みを返しうる。
        let sfen = "4k4/4g4/4+R1S2/9/9/9/9/9/K8 b - 1";
        let mv = mate_by_new(sfen);
        assert!(mv.is_none(), "この局面は受けがあるため mate_1ply は None であるべき");
    }

    #[test]
    fn test_lance_nopro_skewer_fallback_after_promote_escape() {
        // 成り王手(成香)では玉に逃げられるが、不成り串刺しで詰む局面。
        // 香7五→7七不成で7八玉に串刺し王手。
        let sfen =
            "l2+R3nl/3s1kg2/3pppsp1/p1p3p1p/2lS3P1/P4PP1P/1PNPP1N2/2K1g1SR1/+b4G2L w BGN2p 46";
        let mv = mate_by_new(sfen);
        assert!(mv.is_some(), "成香では玉に逃げられるが不成り串刺しで1手詰み: {:?}", mv);
    }

    /// `mv` が合法手で、指すと相手玉が詰む（王手がかかり、相手に合法手が無い）ことを確認する。
    ///
    /// 打ち歩詰めは合法手生成の時点で除かれるので、合法手の一覧に無ければ詰み手ではない。
    fn assert_legal_mating_move(pos: &mut Position, mv: Move, context: &str) {
        use crate::movegen::{MoveList, generate_legal_all};

        let mut list = MoveList::new();
        generate_legal_all(pos, &mut list);
        let legal = list.iter().copied().find(|legal| legal.to_u16() == mv.to_u16());
        let Some(legal) = legal else {
            panic!("mate_1ply の {} は合法手ではない: {context}", mv.to_usi());
        };

        let gives_check = pos.gives_check(legal);
        pos.do_move(legal, gives_check);
        let mut replies = MoveList::new();
        generate_legal_all(pos, &mut replies);
        let mated = pos.in_check() && replies.is_empty();
        pos.undo_move(legal);
        assert!(mated, "mate_1ply の {} では詰まない: {context}", mv.to_usi());
    }

    /// ランダムプレイアウトの各局面で、`mate_1ply` が返した手を 1 手読みで検証する。
    ///
    /// `mate_1ply` は近接王手しか調べない（玉から離れた
    /// 飛車・龍の王手による詰みなどは見逃してよい）。そのため保証するのは健全性だけ:
    /// 手を返したなら、その手は合法で実際に詰んでいなければならない。
    /// 見逃しは仕様なので、総当たりでの 1 手詰め列挙はここでは行わない。
    #[test]
    fn mate_1ply_agrees_with_one_ply_search() {
        use crate::position::playout_test_support::RandomPlayout;

        const SEED: u64 = 0x4D41_5445_2026;
        const PLAYOUTS: u64 = 40;
        const MAX_PLIES: usize = 300;

        let mut fast_found = 0u64;
        for index in 0..PLAYOUTS {
            let mut playout = RandomPlayout::new(SEED, index);
            for _ in 0..MAX_PLIES {
                if let Some(mv) = mate_1ply(&mut playout.pos) {
                    fast_found += 1;
                    let context = playout.describe();
                    assert_legal_mating_move(&mut playout.pos, mv, &context);
                }
                if playout.step().is_none() {
                    break;
                }
            }
        }
        // 標本に 1 手詰めが無ければ何も検証していないことになる。
        assert!(fast_found > 0, "標本に mate_1ply が詰みを返す局面が無い");
    }
}
