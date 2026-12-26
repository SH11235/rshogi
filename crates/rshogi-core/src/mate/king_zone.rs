//! 近接王手で詰む可能性が残る升を、受け方の玉の周り 8 升だけを見て絞り込む。

use crate::bitboard::{
    BISHOP_STEP, Bitboard, KING_EFFECT, PAWN_EFFECT, ROOK_STEP, bishop_effect, lance_effect,
    rook_effect,
};
use crate::position::Position;
use crate::types::{Color, PieceType, Square};

/// 玉の周り 8 升へ利きを付けられる駒の位置（盤上の駒による遮断は考えない）
#[derive(Clone, Copy)]
#[repr(align(32))]
struct KingZone {
    /// 近接駒の範囲（左右 2 筋、上下 3 段）
    near: Bitboard,
    rook: Bitboard,
    bishop: Bitboard,
    /// `[攻める側]`
    lance: [Bitboard; Color::NUM],
    /// 3x3 升のうち盤内の升（玉の升は除く）
    ring: u16,
}

static KING_ZONES: [KingZone; Square::NUM] = {
    const fn or(a: Bitboard, b: Bitboard) -> Bitboard {
        Bitboard::new(a.p0() | b.p0(), a.p1() | b.p1())
    }
    const EMPTY: KingZone = KingZone {
        near: Bitboard::EMPTY,
        rook: Bitboard::EMPTY,
        bishop: Bitboard::EMPTY,
        lance: [Bitboard::EMPTY; Color::NUM],
        ring: 0,
    };
    let mut table = [EMPTY; Square::NUM];
    let mut king = 0;
    while king < Square::NUM {
        let mut zone = EMPTY;
        let mut sq = 0;
        while sq < Square::NUM {
            let bb = Bitboard::new(
                if sq < 63 { 1 << sq } else { 0 },
                if sq < 63 { 0 } else { 1 << (sq - 63) },
            );
            let df = sq as i32 / 9 - king as i32 / 9;
            let dr = sq as i32 % 9 - king as i32 % 9;
            if -2 <= df && df <= 2 && -3 <= dr && dr <= 3 {
                zone.near = or(zone.near, bb);
            }
            if KING_EFFECT[king].as_u128() & bb.as_u128() != 0 {
                zone.ring |= 1 << (df * 3 + dr + 4);
                zone.rook = or(zone.rook, ROOK_STEP[sq]);
                zone.bishop = or(zone.bishop, BISHOP_STEP[sq]);
                let mut us = 0;
                while us < Color::NUM {
                    let mut step = PAWN_EFFECT[us ^ 1][sq];
                    while step.is_not_empty() {
                        zone.lance[us] = or(zone.lance[us], step);
                        step = PAWN_EFFECT[us ^ 1][step.lsb_unchecked().index()];
                    }
                    us += 1;
                }
            }
            sq += 1;
        }
        table[king] = zone;
        king += 1;
    }
    table
};

/// 玉を中心とする 3x3 升（bit = 筋の差 * 3 + 段の差 + 4）の空きをすべて、1 枚の駒の利きと
/// 占有だけで塞げる王手の位置
#[derive(Clone, Copy)]
struct Covering {
    /// どの駒種でも、近接王手の利きは飛・角のステップ利きと玉の利きの和に含まれる。
    any: u16,
    rook: u16,
    bishop: u16,
    gold: u16,
    silver: u16,
}

/// `[攻める側][塞ぐ空き]`
static COVERING: [[Covering; 512]; Color::NUM] =
    [build_covering(Color::Black), build_covering(Color::White)];

const fn build_covering(us: Color) -> [Covering; 512] {
    const fn attacks_rook(df: i32, dr: i32) -> bool {
        df == 0 || dr == 0
    }
    const fn attacks_bishop(df: i32, dr: i32) -> bool {
        df == dr || df == -dr
    }
    const fn adjacent(df: i32, dr: i32) -> bool {
        -1 <= df && df <= 1 && -1 <= dr && dr <= 1
    }
    // forward は駒の進む向きへの段の差
    const fn attacks_gold(df: i32, forward: i32) -> bool {
        adjacent(df, forward) && (df == 0 || forward >= 0)
    }
    const fn attacks_silver(df: i32, forward: i32) -> bool {
        adjacent(df, forward) && (forward == 1 || (forward == -1 && df != 0))
    }

    let mut table = [Covering {
        any: 0,
        rook: 0,
        bishop: 0,
        gold: 0,
        silver: 0,
    }; 512];
    // 先手は段が減る向きに進む。
    let up = if us as usize == Color::Black as usize {
        -1
    } else {
        1
    };
    let mut free = 0;
    while free < 512 {
        // 玉の升への利きも要求して、王手になる位置だけを残す。
        let targets = free | (1 << 4);
        let entry = &mut table[free];
        let mut to = 0;
        while to < 9 {
            let mut any = to != 4;
            let mut rook = any;
            let mut bishop = any;
            let mut gold = any;
            let mut silver = any;
            let mut sq = 0;
            while sq < 9 {
                if targets & (1 << sq) != 0 && sq != to {
                    let df = sq / 3 - to / 3;
                    let dr = sq % 3 - to % 3;
                    any &= attacks_rook(df, dr) || attacks_bishop(df, dr);
                    rook &= attacks_rook(df, dr);
                    bishop &= attacks_bishop(df, dr);
                    gold &= attacks_gold(df, dr * up);
                    silver &= attacks_silver(df, dr * up);
                }
                sq += 1;
            }
            entry.any |= (any as u16) << to;
            entry.rook |= (rook as u16) << to;
            entry.bishop |= (bishop as u16) << to;
            entry.gold |= (gold as u16) << to;
            entry.silver |= (silver as u16) << to;
            to += 1;
        }
        free += 1;
    }
    table
}

/// 玉の升を [`WINDOW_KING`] に置いた、周りの 5 筋を並べた窓
const WINDOW_KING: u32 = 22;

/// `bb` は玉から左右 2 筋以内の升だけを含むこと（回り込むビットが無いことの前提）。
#[inline(always)]
fn window(bb: Bitboard, king: Square) -> u64 {
    let start = (king.index() as u32).wrapping_sub(WINDOW_KING);
    // 上位ワードは升番号 63 から始まる。
    bb.p0().rotate_right(start) | bb.p1().rotate_left(63u32.wrapping_sub(start))
}

/// 窓の中央の 3x3 升を 9 bit に詰める。
#[inline(always)]
fn ring_of_window(window: u64) -> u16 {
    compact((window >> (WINDOW_KING - 10)) as u32)
}

/// 玉の周り 3x3 升を 9 bit に詰める。段の端を越えた升が混ざるので、盤内の升で絞って使う。
#[inline(always)]
fn ring_of_board(bb: Bitboard, king: Square) -> u16 {
    let board = ((bb.p1() as u128) << 63) | (bb.p0() & (u64::MAX >> 1)) as u128;
    compact(((board << 10) >> king.index()) as u32)
}

#[inline(always)]
fn compact(bits: u32) -> u16 {
    let bits = bits & 0o7_007_007;
    ((bits | (bits >> 6) | (bits >> 12)) & 0o777) as u16
}

/// 9 bit に詰めた 3x3 升を盤に戻す。盤内の升だけを含むこと。
#[inline(always)]
fn expand(ring: u16, king: Square) -> Bitboard {
    let ring = ring as u32;
    let bits = (ring & 0o7) | ((ring & 0o70) << 6) | ((ring & 0o700) << 12);
    let board = ((bits as u128) << king.index()) >> 10;
    Bitboard::new(board as u64 & (u64::MAX >> 1), (board >> 63) as u64)
}

/// 近接王手の候補を絞り込んだ結果。除いた升への王手は必ず詰まない。
#[derive(Clone, Copy)]
pub(super) struct MateTargets {
    king: Square,
    /// 必ず逃げられる升。王手の駒がここを 1 つでも残せば詰まない。
    free: u16,
    /// 打った駒に味方の利きが付きうる空き升
    drops: u16,
    /// 動かした駒に、それ以外の味方の利きが付きうる升（自駒の升は含まない）
    moves: u16,
    covering: Covering,
}

impl MateTargets {
    #[inline(always)]
    pub(super) fn new(pos: &Position, us: Color) -> Self {
        let them = !us;
        let king = pos.king_square(them);
        let zone = &KING_ZONES[king.index()];
        let reach = attack_upper_bound(pos, us, king, zone);
        let ours = ring_of_window(window(pos.pieces_c(us) & zone.near, king));
        let theirs = ring_of_window(window(pos.pieces_c(them) & zone.near, king));
        let free = zone.ring & !theirs & !reach.once;
        Self {
            king,
            free,
            drops: zone.ring & !ours & !theirs & reach.once,
            // 動かす駒自身の利きが、移動元からの分として 1 枚に数えられている。
            moves: zone.ring & !ours & reach.twice,
            covering: COVERING[us.index()][free as usize & 0o777],
        }
    }

    /// 絞り込みをしない。
    pub(super) fn unfiltered(pos: &Position, us: Color) -> Self {
        let king = pos.king_square(!us);
        let ring = KING_ZONES[king.index()].ring;
        Self {
            king,
            free: 0,
            drops: ring,
            moves: ring,
            covering: COVERING[us.index()][0],
        }
    }

    /// 桂の不成の王手で詰みうるか（玉の周りに、必ず逃げられる升が無い）
    #[inline(always)]
    pub(super) fn sealed(&self) -> bool {
        self.free == 0
    }

    /// 桂以外を打つ王手の候補があるか
    #[inline(always)]
    pub(super) fn has_drops(&self) -> bool {
        // 香を打つ升は飛を打つ升に含まれる。
        let covering = &self.covering;
        (covering.rook | covering.bishop | covering.gold | covering.silver) & self.drops != 0
    }

    /// 桂の不成以外の、駒を動かす王手の候補があるか
    #[inline(always)]
    pub(super) fn has_moves(&self) -> bool {
        self.covering.any & self.moves != 0
    }

    /// 飛・香を打つ王手の候補の升
    #[inline(always)]
    pub(super) fn rook_drops(&self) -> Bitboard {
        expand(self.covering.rook & self.drops, self.king)
    }

    /// 角を打つ王手の候補の升
    #[inline(always)]
    pub(super) fn bishop_drops(&self) -> Bitboard {
        expand(self.covering.bishop & self.drops, self.king)
    }

    /// 金を打つ王手の候補の升
    #[inline(always)]
    pub(super) fn gold_drops(&self) -> Bitboard {
        expand(self.covering.gold & self.drops, self.king)
    }

    /// 銀を打つ王手の候補の升
    #[inline(always)]
    pub(super) fn silver_drops(&self) -> Bitboard {
        expand(self.covering.silver & self.drops, self.king)
    }

    /// 駒種を問わず、駒を動かす王手の候補の升
    #[inline(always)]
    pub(super) fn moves(&self) -> Bitboard {
        expand(self.covering.any & self.moves, self.king)
    }

    /// 金の利きの駒を動かす王手の候補の升
    #[inline(always)]
    pub(super) fn gold_moves(&self) -> Bitboard {
        expand(self.covering.gold & self.moves, self.king)
    }

    /// 銀の利きの駒を動かす王手の候補の升
    #[inline(always)]
    pub(super) fn silver_moves(&self) -> Bitboard {
        expand(self.covering.silver & self.moves, self.king)
    }

    /// `to` に置いた駒の利き `attacks` が、必ず逃げられる升をすべて塞ぐか
    #[inline(always)]
    pub(super) fn covered_by(&self, to: Square, attacks: Bitboard) -> bool {
        (expand(self.free, self.king) & !(attacks | Bitboard::from_square(to))).is_empty()
    }
}

/// 1 枚以上・2 枚以上の駒が利いている升の集合
#[derive(Clone, Copy)]
struct Reach<T> {
    once: T,
    twice: T,
}

impl Reach<u64> {
    #[inline(always)]
    fn of(a: u64, b: u64) -> Self {
        Self {
            once: a | b,
            twice: a & b,
        }
    }

    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        Self {
            once: self.once | other.once,
            twice: self.twice | other.twice | (self.once & other.once),
        }
    }
}

/// `us` の駒が 1 枚動くか打たれた後に、元の位置の駒が玉の周り 3x3 升へ付けうる利きの上界
///
/// 動いた駒の後ろと玉の後ろに利きが通るので、遠方駒は攻める側の駒と玉を透過させる。
#[inline(always)]
fn attack_upper_bound(pos: &Position, us: Color, king: Square, zone: &KingZone) -> Reach<u16> {
    let ours = pos.pieces_c(us);
    let near = zone.near & ours;
    let silvers = pos.pieces_pt(PieceType::Silver);
    let hdk = pos.horse_dragon_king();
    // 竜の縦横と馬の斜めの隣は、遠方駒の利きの方で数える。
    let straights = pos.golds() | (hdk & !pos.rook_dragon());
    let diagonals = silvers | (hdk & !pos.bishop_horse());
    let forward = window((pos.pieces_pt(PieceType::Pawn) | silvers) & near, king);
    let gold = window(pos.golds() & near, king);
    let straight = window(straights & near, king);
    let diagonal = window(diagonals & near, king);
    let knight = window(pos.pieces_pt(PieceType::Knight) & near, king);

    // 段は 1、筋は 9 ずつ升番号が離れる。先手は段が減る向きに進む。
    // 向きで変わる分だけを色のマスクで選び、色での分岐を避ける。
    let black = (us.index() as u64).wrapping_sub(1);
    let up = straight | (forward & black);
    let down = straight | (forward & !black);
    let up_side = diagonal | (gold & black);
    let down_side = diagonal | (gold & !black);
    let up_jump = knight & black;
    let down_jump = knight & !black;
    // 1 つの項の中では、同じ升に利く駒は 1 枚しかない。
    let ranks = Reach::of(up >> 1, down << 1);
    let files = Reach::of(straight >> 9, straight << 9);
    let up_sides = Reach::of(up_side >> 10, up_side << 8);
    let down_sides = Reach::of(down_side << 10, down_side >> 8);
    let up_jumps = Reach::of(up_jump >> 11, up_jump << 7);
    let down_jumps = Reach::of(down_jump << 11, down_jump >> 7);
    let steps = (ranks.plus(files))
        .plus(up_sides.plus(down_sides))
        .plus(up_jumps.plus(down_jumps));

    let blockers = pos.pieces_c(!us) & !Bitboard::from_square(king);
    let mut reach = Reach {
        once: ring_of_window(steps.once),
        twice: ring_of_window(steps.twice),
    };
    let mut add = |effect: Bitboard| {
        let effect = ring_of_board(effect, king);
        reach.twice |= reach.once & effect;
        reach.once |= effect;
    };
    for from in (pos.rook_dragon() & zone.rook & ours).iter() {
        add(rook_effect(from, blockers));
    }
    for from in (pos.bishop_horse() & zone.bishop & ours).iter() {
        add(bishop_effect(from, blockers));
    }
    for from in (pos.pieces_pt(PieceType::Lance) & zone.lance[us.index()] & ours).iter() {
        add(lance_effect(us, from, blockers));
    }
    reach
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mate::helpers::MatePins;
    use crate::mate::{drop_mate, mate_1ply, move_mate};
    use crate::position::playout_test_support::RandomPlayout;
    use crate::types::Move;

    #[test]
    fn ring_bits_round_trip_on_every_king_square() {
        for king in Square::all() {
            for sq in KING_EFFECT[king.index()].iter() {
                let bb = Bitboard::from_square(sq);
                let df = sq.index() as i32 / 9 - king.index() as i32 / 9;
                let dr = sq.index() as i32 % 9 - king.index() as i32 % 9;
                let mask = 1 << (df * 3 + dr + 4);
                assert_eq!(ring_of_board(bb, king), mask, "{king:?} {sq:?}");
                assert_eq!(ring_of_window(window(bb, king)), mask, "{king:?} {sq:?}");
                assert_eq!(expand(mask, king), bb, "{king:?} {sq:?}");
            }
        }
    }

    fn unfiltered(pos: &Position, us: Color) -> Option<Move> {
        let pins = MatePins::<false>::new(pos);
        drop_mate::check_drop_mate_with_pins(pos, us, &pins, MateTargets::unfiltered(pos, us))
            .or_else(|| {
                move_mate::check_move_mate_with_pins(
                    pos,
                    us,
                    &pins,
                    MateTargets::unfiltered(pos, us),
                )
            })
    }

    /// 上界が実際の利きを必ず含み、絞り込みの有無で返す手が変わらないこと
    #[test]
    fn filtered_search_returns_the_same_move() {
        use crate::types::Piece;
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let mut found = [0u32; Color::NUM];
        let mut check = |pos: &mut Position, context: &dyn Fn() -> String| {
            if pos.in_check() {
                return;
            }
            let us = pos.side_to_move();
            let expected = unfiltered(pos, us);
            assert_eq!(mate_1ply(pos), expected, "{}", context());
            found[us.index()] += u32::from(expected.is_some());

            let king = pos.king_square(!us);
            let zone = &KING_ZONES[king.index()];
            let reach = attack_upper_bound(pos, us, king, zone);
            let once = expand(reach.once & zone.ring, king);
            let twice = expand(reach.twice & zone.ring, king);
            let transparent = pos.pieces_c(!us) & !Bitboard::from_square(king);
            for sq in KING_EFFECT[king.index()].iter() {
                let attackers = pos.attackers_to_color_occ(us, sq, transparent);
                assert_eq!(once.contains(sq), attackers.is_not_empty(), "{} {sq:?}", context());
                assert_eq!(twice.contains(sq), attackers.count() >= 2, "{} {sq:?}", context());
                let actual = pos.attackers_to_color_occ(us, sq, pos.occupied());
                assert!((actual & !attackers).is_empty(), "{} {sq:?}", context());
            }
        };

        for index in 0..60 {
            let mut playout = RandomPlayout::new(0x5A4F_4E45, index);
            for _ in 0..300 {
                let context = playout.describe();
                check(&mut playout.pos, &|| context.clone());
                if playout.step().is_none() {
                    break;
                }
            }
        }

        // 玉の近くに攻め駒を集めた局面。詰みと、駒の後ろや玉の後ろに利きが通る形を多く含む。
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x4E45_4152);
        let kinds = [
            PieceType::Pawn,
            PieceType::Lance,
            PieceType::Knight,
            PieceType::Silver,
            PieceType::Gold,
            PieceType::Bishop,
            PieceType::Rook,
            PieceType::Horse,
            PieceType::Dragon,
            PieceType::ProPawn,
        ];
        for _ in 0..200_000 {
            let mut board = [Piece::NONE; Square::NUM];
            let us = if rng.random_bool(0.5) {
                Color::Black
            } else {
                Color::White
            };
            let target = rng.random_range(0..Square::NUM);
            // 受け方の玉が無い局面も混ぜる。
            if rng.random_bool(0.95) {
                board[target] = Piece::new(!us, PieceType::King);
            }
            let own = (target + 40) % Square::NUM;
            board[own] = Piece::new(us, PieceType::King);
            for _ in 0..rng.random_range(2..14) {
                let file = (target / 9) as i32 + rng.random_range(-4..=4);
                let rank = (target % 9) as i32 + rng.random_range(-4..=4);
                if !(0..9).contains(&file) || !(0..9).contains(&rank) {
                    continue;
                }
                let sq = (file * 9 + rank) as usize;
                let pt = kinds[rng.random_range(0..kinds.len())];
                let color = if rng.random_bool(0.5) { us } else { !us };
                let from_top = if color == Color::Black {
                    rank
                } else {
                    8 - rank
                };
                let stuck = match pt {
                    PieceType::Pawn | PieceType::Lance => from_top == 0,
                    PieceType::Knight => from_top <= 1,
                    _ => false,
                };
                if board[sq] == Piece::NONE && !stuck {
                    board[sq] = Piece::new(color, pt);
                }
            }
            let mut sfen = String::new();
            for rank in 0..9 {
                for file in (0..9).rev() {
                    let piece = board[file * 9 + rank];
                    if piece == Piece::NONE {
                        sfen.push('1');
                    } else {
                        sfen.push_str(&sfen_piece(piece));
                    }
                }
                if rank < 8 {
                    sfen.push('/');
                }
            }
            let hand: String = ["R", "B", "G", "S", "N", "L"]
                .iter()
                .filter(|_| rng.random_bool(0.3))
                .map(|name| {
                    if us == Color::Black {
                        name.to_string()
                    } else {
                        name.to_lowercase()
                    }
                })
                .collect();
            let turn = if us == Color::Black { "b" } else { "w" };
            let hand = if hand.is_empty() { "-" } else { &hand };
            let sfen = format!("{sfen} {turn} {hand} 1");
            let mut pos = Position::new();
            if pos.set_sfen(&sfen).is_err() {
                continue;
            }
            check(&mut pos, &|| sfen.clone());
        }
        assert!(found.iter().all(|&count| count > 1000), "{found:?}");
    }

    fn sfen_piece(piece: crate::types::Piece) -> String {
        let (promoted, letter) = match piece.piece_type() {
            PieceType::Pawn => ("", 'P'),
            PieceType::Lance => ("", 'L'),
            PieceType::Knight => ("", 'N'),
            PieceType::Silver => ("", 'S'),
            PieceType::Gold => ("", 'G'),
            PieceType::Bishop => ("", 'B'),
            PieceType::Rook => ("", 'R'),
            PieceType::King => ("", 'K'),
            PieceType::ProPawn => ("+", 'P'),
            PieceType::Horse => ("+", 'B'),
            PieceType::Dragon => ("+", 'R'),
            other => panic!("未対応の駒種: {other:?}"),
        };
        let letter = if piece.color() == Color::Black {
            letter
        } else {
            letter.to_ascii_lowercase()
        };
        format!("{promoted}{letter}")
    }
}
