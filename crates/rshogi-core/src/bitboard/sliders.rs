//! 遠方駒（香・角・飛）の利きをQugiyアルゴリズムで計算する

use crate::types::{Color, Square};

use super::utils::msb64;
use super::{Bitboard, Bitboard256, FILE_BB, RANK_BB};

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512cd"
))]
pub use super::sliders_avx512::{RookBishopEffects, bishop_effect, rook_effect};

#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512cd"
)))]
pub use self::{bishop_effect_qugiy as bishop_effect, rook_effect_qugiy as rook_effect};

const _: () = assert!(std::mem::align_of::<SliderTable>() >= 32);

/// 8方向の単一レイ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direct {
    RU = 0,
    R = 1,
    RD = 2,
    U = 3,
    D = 4,
    LU = 5,
    L = 6,
    LD = 7,
}

impl Direct {
    #[inline]
    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Direct::RU),
            1 => Some(Direct::R),
            2 => Some(Direct::RD),
            3 => Some(Direct::U),
            4 => Some(Direct::D),
            5 => Some(Direct::LU),
            6 => Some(Direct::L),
            7 => Some(Direct::LD),
            _ => None,
        }
    }
}

struct SliderTable {
    lance_step_effect: [[Bitboard; Square::NUM]; Color::NUM],
    qugiy_rook_mask: [[Bitboard; 2]; Square::NUM],
    qugiy_bishop_mask: [[Bitboard256; 2]; Square::NUM],
    qugiy_step_effect: [[Bitboard; Square::NUM]; 6],
}

static SLIDER_TABLE: SliderTable = SliderTable::build();

/// API 互換用。テーブルはコンパイル時に生成されるため、何もしない。
pub fn ensure_slider_initialized() {}

/// コンパイル時に生成した利きテーブルを参照する。
#[inline(always)]
fn slider_attacks() -> &'static SliderTable {
    &SLIDER_TABLE
}

// 盤面の下位レーンは 63 マス、上位レーンは残りの 18 マスを持つ。
pub(super) const fn ray(file: i32, rank: i32, df: i32, dr: i32) -> Bitboard {
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut f = file + df;
    let mut r = rank + dr;
    while f >= 0 && f < 9 && r >= 0 && r < 9 {
        let sq = (f * 9 + r) as usize;
        if sq < 63 {
            lo |= 1u64 << sq;
        } else {
            hi |= 1u64 << (sq - 63);
        }
        f += df;
        r += dr;
    }
    Bitboard::from_u64_pair(lo, hi)
}

impl SliderTable {
    const fn build() -> Self {
        // 128 bit 全体のバイト反転には、各レーンの反転とレーン交換が必要。
        const fn byte_reverse(bb: Bitboard) -> Bitboard {
            Bitboard::from_u64_pair(bb.p1().swap_bytes(), bb.p0().swap_bytes())
        }

        const STEP_DIRS: [(i32, i32); 6] = [
            (-1, -1), // 右上
            (-1, 0),  // 右
            (-1, 1),  // 右下
            (1, -1),  // 左上
            (1, 0),   // 左
            (1, 1),   // 左下
        ];
        let mut table = Self {
            lance_step_effect: [[Bitboard::EMPTY; Square::NUM]; Color::NUM],
            qugiy_rook_mask: [[Bitboard::EMPTY; 2]; Square::NUM],
            qugiy_bishop_mask: [[Bitboard256::ZERO; 2]; Square::NUM],
            qugiy_step_effect: [[Bitboard::EMPTY; Square::NUM]; 6],
        };
        let mut sq = 0;
        while sq < Square::NUM {
            let file = (sq / 9) as i32;
            let rank = (sq % 9) as i32;
            table.lance_step_effect[Color::Black.index()][sq] = ray(file, rank, 0, -1);
            table.lance_step_effect[Color::White.index()][sq] = ray(file, rank, 0, 1);

            let mut dir = 0;
            while dir < STEP_DIRS.len() {
                let (df, dr) = STEP_DIRS[dir];
                let bb = ray(file, rank, df, dr);
                table.qugiy_step_effect[dir][sq] = if df < 0 { byte_reverse(bb) } else { bb };
                dir += 1;
            }

            let right_rev = table.qugiy_step_effect[1][sq];
            let left = table.qugiy_step_effect[4][sq];
            // unpack(right_rev, left) の下位・上位レーンをそれぞれ並べる。
            table.qugiy_rook_mask[sq][0] = Bitboard::from_u64_pair(left.p0(), right_rev.p0());
            table.qugiy_rook_mask[sq][1] = Bitboard::from_u64_pair(left.p1(), right_rev.p1());

            let right_up_rev = table.qugiy_step_effect[0][sq];
            let right_down_rev = table.qugiy_step_effect[2][sq];
            let left_up = table.qugiy_step_effect[3][sq];
            let left_down = table.qugiy_step_effect[5][sq];
            // 各 128 bit レーンに左方向と反転済み右方向を組にして格納する。
            table.qugiy_bishop_mask[sq][0] = Bitboard256::from_u64_array([
                left_up.p0(),
                right_up_rev.p0(),
                left_down.p0(),
                right_down_rev.p0(),
            ]);
            table.qugiy_bishop_mask[sq][1] = Bitboard256::from_u64_array([
                left_up.p1(),
                right_up_rev.p1(),
                left_down.p1(),
                right_down_rev.p1(),
            ]);
            sq += 1;
        }
        table
    }
}

#[cfg(test)]
fn in_bounds(file: i32, rank: i32) -> bool {
    (0..=8).contains(&file) && (0..=8).contains(&rank)
}

#[cfg(test)]
fn square_from_coords(file: i32, rank: i32) -> Square {
    debug_assert!(in_bounds(file, rank), "coordinates out of bounds");
    // SAFETY: 呼び出し元/上のassertで盤内を保証
    unsafe { Square::from_u8_unchecked((file * 9 + rank) as u8) }
}

#[cfg(test)]
fn init_lance_step_effect() -> [[Bitboard; Square::NUM]; Color::NUM] {
    let mut table = [[Bitboard::EMPTY; Square::NUM]; Color::NUM];

    for sq in Square::all() {
        let file = sq.file().index() as i32;
        let rank = sq.rank().index() as i32;

        // 先手: 前方(段-1方向)
        let mut bb_black = Bitboard::EMPTY;
        let mut r = rank - 1;
        while r >= 0 {
            bb_black.set(square_from_coords(file, r));
            r -= 1;
        }
        table[Color::Black.index()][sq.index()] = bb_black;

        // 後手: 前方(段+1方向)
        let mut bb_white = Bitboard::EMPTY;
        let mut r = rank + 1;
        while r < 9 {
            bb_white.set(square_from_coords(file, r));
            r += 1;
        }
        table[Color::White.index()][sq.index()] = bb_white;
    }

    table
}

#[cfg(test)]
fn init_qugiy_rook_mask() -> [[Bitboard; 2]; Square::NUM] {
    let mut mask = [[Bitboard::EMPTY; 2]; Square::NUM];

    for sq in Square::all() {
        let file = sq.file().index() as i32;
        let rank = sq.rank().index() as i32;

        // 左方向（file増加）
        let mut left = Bitboard::EMPTY;
        let mut f = file + 1;
        while f <= 8 {
            left.set(square_from_coords(f, rank));
            f += 1;
        }

        // 右方向（file減少）
        let mut right = Bitboard::EMPTY;
        let mut f = file - 1;
        while f >= 0 {
            right.set(square_from_coords(f, rank));
            f -= 1;
        }

        let right_rev = right.byte_reverse();
        let (hi, lo) = Bitboard::unpack(right_rev, left);

        mask[sq.index()][0] = lo;
        mask[sq.index()][1] = hi;
    }

    mask
}

#[cfg(test)]
fn init_qugiy_bishop_mask() -> [[Bitboard256; 2]; Square::NUM] {
    // 左上, 左下, 右上, 右下（rooksと同じくfile増加方向を「左」とみなす）
    const DIRS: [(i32, i32); 4] = [(1, -1), (1, 1), (-1, -1), (-1, 1)];
    let mut mask = [[Bitboard256::ZERO; 2]; Square::NUM];

    for sq in Square::all() {
        let file = sq.file().index() as i32;
        let rank = sq.rank().index() as i32;
        let mut step_effect = [Bitboard::EMPTY; 4];

        for (i, &(df, dr)) in DIRS.iter().enumerate() {
            let mut bb = Bitboard::EMPTY;
            let mut f = file + df;
            let mut r = rank + dr;
            while in_bounds(f, r) {
                bb.set(square_from_coords(f, r));
                f += df;
                r += dr;
            }
            step_effect[i] = bb;
        }

        // 右上・右下はbyte_reverseしておく
        step_effect[2] = step_effect[2].byte_reverse();
        step_effect[3] = step_effect[3].byte_reverse();

        let lo_pair = Bitboard::from_u64_pair(
            step_effect[0].extract64::<0>(),
            step_effect[2].extract64::<0>(),
        );
        let hi_pair = Bitboard::from_u64_pair(
            step_effect[1].extract64::<0>(),
            step_effect[3].extract64::<0>(),
        );
        mask[sq.index()][0] = Bitboard256::from_bitboards(lo_pair, hi_pair);

        let lo_pair = Bitboard::from_u64_pair(
            step_effect[0].extract64::<1>(),
            step_effect[2].extract64::<1>(),
        );
        let hi_pair = Bitboard::from_u64_pair(
            step_effect[1].extract64::<1>(),
            step_effect[3].extract64::<1>(),
        );
        mask[sq.index()][1] = Bitboard256::from_bitboards(lo_pair, hi_pair);
    }

    mask
}

#[cfg(test)]
fn init_qugiy_step_effect() -> [[Bitboard; Square::NUM]; 6] {
    // DIRECT_U/DIRECT_Dは持たない6方向。byte_reverse前提の方向はreverse=true。
    const STEP_DIRS: [(i32, i32); 6] = [
        (-1, -1), // 右上
        (-1, 0),  // 右
        (-1, 1),  // 右下
        (1, -1),  // 左上
        (1, 0),   // 左
        (1, 1),   // 左下
    ];

    let mut table = [[Bitboard::EMPTY; Square::NUM]; 6];

    for (dd, &(df, dr)) in STEP_DIRS.iter().enumerate() {
        let delta = df * 9 + dr;
        let reverse = delta < 0;

        for sq in Square::all() {
            let mut bb = Bitboard::EMPTY;
            let mut f = sq.file().index() as i32 + df;
            let mut r = sq.rank().index() as i32 + dr;
            while in_bounds(f, r) {
                bb.set(square_from_coords(f, r));
                f += df;
                r += dr;
            }

            table[dd][sq.index()] = if reverse { bb.byte_reverse() } else { bb };
        }
    }

    table
}

/// 盤上の駒を考慮しない香の利きレイ（方向別ルックアップテーブル）
#[inline]
pub fn lance_step_effect(color: Color, sq: Square) -> Bitboard {
    let table = slider_attacks();
    debug_assert!(color.index() < Color::NUM);
    debug_assert!(sq.index() < Square::NUM);
    // SAFETY: Color::index() は 0..=1 (Color::NUM=2)、lance_step_effect の第1次元は Color::NUM。
    //         Square::index() は 0..=80 (Square::NUM=81)、lance_step_effect の第2次元は Square::NUM。
    unsafe { *table.lance_step_effect.get_unchecked(color.index()).get_unchecked(sq.index()) }
}

/// 香の利きを計算（Qugiyアルゴリズム）
#[inline]
pub fn lance_effect(color: Color, sq: Square, occupied: Bitboard) -> Bitboard {
    let table = slider_attacks();
    let part = Bitboard::part(sq);
    // SAFETY: Color::index() は 0..=1、Square::index() は 0..=80。
    //         lance_step_effect は [Color::NUM][Square::NUM] の固定長配列。
    let se =
        unsafe { *table.lance_step_effect.get_unchecked(color.index()).get_unchecked(sq.index()) };

    match color {
        Color::White => {
            let mask = if part == 0 {
                se.extract64::<0>()
            } else {
                se.extract64::<1>()
            };
            let em = (if part == 0 {
                occupied.extract64::<0>()
            } else {
                occupied.extract64::<1>()
            }) & mask;
            let t = em.wrapping_sub(1);
            if part == 0 {
                Bitboard::from_u64_pair((em ^ t) & mask, 0)
            } else {
                Bitboard::from_u64_pair(0, (em ^ t) & mask)
            }
        }
        Color::Black => {
            let se_mask = if part == 0 {
                se.extract64::<0>()
            } else {
                se.extract64::<1>()
            };
            let mocc = se_mask
                & if part == 0 {
                    occupied.extract64::<0>()
                } else {
                    occupied.extract64::<1>()
                };
            let mocc = !0u64 << msb64(mocc | 1);
            if part == 0 {
                Bitboard::from_u64_pair(mocc & se_mask, 0)
            } else {
                Bitboard::from_u64_pair(0, mocc & se_mask)
            }
        }
    }
}

/// 飛車の縦利き（香の利きを合成）
#[inline]
pub fn rook_file_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    let table = slider_attacks();
    // SAFETY: Square::index() は 0..=80、lance_step_effect は [Color::NUM][Square::NUM] の固定長配列。
    let sq_idx = sq.index();
    let white_idx = Color::White.index(); // = 1
    let black_idx = Color::Black.index(); // = 0

    if Bitboard::part(sq) == 0 {
        let mask =
            unsafe { table.lance_step_effect.get_unchecked(white_idx).get_unchecked(sq_idx) }
                .extract64::<0>();
        let em = occupied.extract64::<0>() & mask;
        let t = em.wrapping_sub(1);

        let se = unsafe { table.lance_step_effect.get_unchecked(black_idx).get_unchecked(sq_idx) }
            .extract64::<0>();
        let mocc = se & occupied.extract64::<0>();
        let mocc = !0u64 << msb64(mocc | 1);

        Bitboard::from_u64_pair(((em ^ t) & mask) | (mocc & se), 0)
    } else {
        let mask =
            unsafe { table.lance_step_effect.get_unchecked(white_idx).get_unchecked(sq_idx) }
                .extract64::<1>();
        let em = occupied.extract64::<1>() & mask;
        let t = em.wrapping_sub(1);

        let se = unsafe { table.lance_step_effect.get_unchecked(black_idx).get_unchecked(sq_idx) }
            .extract64::<1>();
        let mocc = se & occupied.extract64::<1>();
        let mocc = !0u64 << msb64(mocc | 1);

        Bitboard::from_u64_pair(0, ((em ^ t) & mask) | (mocc & se))
    }
}

/// 飛車の横利き（Qugiyアルゴリズム）
#[inline]
pub fn rook_rank_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    let table = slider_attacks();
    // SAFETY: Square::index() は 0..=80、qugiy_rook_mask は [Square::NUM][2] の固定長配列。
    let rook_mask = unsafe { table.qugiy_rook_mask.get_unchecked(sq.index()) };
    let mask_lo = rook_mask[0];
    let mask_hi = rook_mask[1];

    let rocc = occupied.byte_reverse();
    let (hi, lo) = Bitboard::unpack(rocc, occupied);

    let hi = hi & mask_hi;
    let lo = lo & mask_lo;

    let (t1, t0) = Bitboard::decrement_pair(hi, lo);

    let t1 = (t1 ^ hi) & mask_hi;
    let t0 = (t0 ^ lo) & mask_lo;

    let (hi, lo) = Bitboard::unpack(t1, t0);

    hi.byte_reverse() | lo
}

/// 飛車の利き（Qugiyアルゴリズム）
#[inline]
pub fn rook_effect_qugiy(sq: Square, occupied: Bitboard) -> Bitboard {
    rook_rank_effect(sq, occupied) | rook_file_effect(sq, occupied)
}

/// 飛車と角の両方の利き。両方が必ず要る箇所で、それぞれ 1 回だけ参照する。
///
/// この経路ではまとめて計算する利点が無いため、参照した時点で個別に計算する。
#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512cd"
)))]
#[derive(Clone, Copy)]
pub struct RookBishopEffects {
    sq: Square,
    occupied: Bitboard,
}

#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512cd"
)))]
impl RookBishopEffects {
    /// `sq` に置いた飛・角の、占有 `occupied` での利きを用意する。
    #[inline(always)]
    pub fn new(sq: Square, occupied: Bitboard) -> Self {
        Self { sq, occupied }
    }

    /// 飛車の利きを返す。
    #[inline(always)]
    pub fn rook(self) -> Bitboard {
        rook_effect(self.sq, self.occupied)
    }

    /// 角の利きを返す。
    #[inline(always)]
    pub fn bishop(self) -> Bitboard {
        bishop_effect(self.sq, self.occupied)
    }
}

/// 方向付きのレイ利き
#[inline]
pub fn ray_effect(dir: Direct, sq: Square, occupied: Bitboard) -> Bitboard {
    match dir {
        Direct::U => lance_effect(Color::Black, sq, occupied),
        Direct::D => lance_effect(Color::White, sq, occupied),
        _ => {
            let idx = match dir {
                Direct::RU => 0,
                Direct::R => 1,
                Direct::RD => 2,
                Direct::LU => 3,
                Direct::L => 4,
                Direct::LD => 5,
                Direct::U | Direct::D => unreachable!(),
            };
            // SAFETY: idx は 0..=5、qugiy_step_effect は [6][Square::NUM] の固定長配列。
            //         Square::index() は 0..=80。
            let mask = unsafe {
                *slider_attacks().qugiy_step_effect.get_unchecked(idx).get_unchecked(sq.index())
            };
            let reverse = matches!(dir, Direct::RU | Direct::R | Direct::RD);

            let mut bb = occupied;
            if reverse {
                bb = bb.byte_reverse();
            }
            bb &= mask;
            let mut bb = (bb ^ bb.decrement()) & mask;
            if reverse {
                bb = bb.byte_reverse();
            }
            bb
        }
    }
}

/// 方向指定の部分利き（ray_effectのエイリアス）
#[inline]
pub fn direct_effect(sq: Square, dir: Direct, occupied: Bitboard) -> Bitboard {
    ray_effect(dir, sq, occupied)
}

/// 角の利き（Qugiyアルゴリズム）
#[inline]
pub fn bishop_effect_qugiy(sq: Square, occupied: Bitboard) -> Bitboard {
    let table = slider_attacks();
    // SAFETY: Square::index() は 0..=80、qugiy_bishop_mask は [Square::NUM][2] の固定長配列。
    let bishop_mask = unsafe { table.qugiy_bishop_mask.get_unchecked(sq.index()) };
    let mask_lo = bishop_mask[0];
    let mask_hi = bishop_mask[1];

    let occ2 = Bitboard256::new(occupied);
    let rocc2 = Bitboard256::new(occupied.byte_reverse());

    let (hi, lo) = Bitboard256::unpack(rocc2, occ2);

    let hi = hi & mask_hi;
    let lo = lo & mask_lo;

    let (t1, t0) = Bitboard256::decrement_pair(hi, lo);

    let t1 = (t1 ^ hi) & mask_hi;
    let t0 = (t0 ^ lo) & mask_lo;

    let (hi, lo) = Bitboard256::unpack(t1, t0);

    (hi.byte_reverse() | lo).merge()
}

/// 馬の利き（角 + 王）
#[inline]
pub fn horse_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    bishop_effect(sq, occupied) | super::king_effect(sq)
}

/// 龍の利き（飛車 + 王）
#[inline]
pub fn dragon_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    rook_effect(sq, occupied) | super::king_effect(sq)
}

/// 2マス間のBitboard（両端を含まない）
#[inline]
pub fn between_bb(sq1: Square, sq2: Square) -> Bitboard {
    let file_diff = sq1.index() as i32 / 9 - sq2.index() as i32 / 9;
    let rank_diff = sq1.index() as i32 % 9 - sq2.index() as i32 % 9;
    if file_diff != 0 && rank_diff != 0 && file_diff.abs() != rank_diff.abs() {
        return Bitboard::EMPTY;
    }
    between_bb_aligned(sq1, sq2)
}

/// 同じ筋・段・斜線上にある2升の間。呼び出し側で整列を保証する。
#[inline(always)]
pub(crate) fn between_bb_aligned(sq1: Square, sq2: Square) -> Bitboard {
    let lo = sq1.index().min(sq2.index());
    let hi = sq1.index().max(sq2.index());
    let file_lo = lo / 9;
    let file_hi = hi / 9;
    let rank_lo = lo % 9;
    let rank_hi = hi % 9;

    // bit 0 から一定間隔で立つ定数を選ぶ。升対の表や実行時の除算は不要。
    // u128::MAX / (2^delta - 1) を、最下位bitが1になるように揃えている。
    let (pattern, delta) = if file_lo == file_hi {
        (u128::MAX, 1)
    } else if rank_lo == rank_hi {
        ((u128::MAX / ((1 << 9) - 1)) >> (128 % 9), 9)
    } else if rank_hi > rank_lo {
        ((u128::MAX / ((1 << 10) - 1)) >> (128 % 10), 10)
    } else {
        (u128::MAX / ((1 << 8) - 1), 8)
    };
    // lo + delta <= 90、hi <= 80。同一升も上限マスクによって空になる。
    let dense = (pattern << (lo + delta)) & ((1u128 << hi) - 1);
    Bitboard::new(dense as u64 & 0x7fff_ffff_ffff_ffff, (dense >> 63) as u64)
}

#[cfg(test)]
fn between_bb_reference(sq1: Square, sq2: Square) -> Bitboard {
    let idx1 = sq1.index() as i32;
    let idx2 = sq2.index() as i32;

    if idx1 == idx2 {
        return Bitboard::EMPTY;
    }

    let file1 = idx1 / 9;
    let rank1 = idx1 % 9;
    let file2 = idx2 / 9;
    let rank2 = idx2 % 9;

    let file_diff = file2 - file1;
    let rank_diff = rank2 - rank1;

    if file_diff != 0 && rank_diff != 0 && file_diff.abs() != rank_diff.abs() {
        return Bitboard::EMPTY;
    }

    let file_step = file_diff.signum();
    let rank_step = rank_diff.signum();

    let mut result = Bitboard::EMPTY;
    let mut f = file1 + file_step;
    let mut r = rank1 + rank_step;

    while f != file2 || r != rank2 {
        let idx = f * 9 + r;
        if (0..81).contains(&idx) {
            result.set(unsafe { Square::from_u8_unchecked(idx as u8) });
        }
        f += file_step;
        r += rank_step;
    }

    result
}

/// 2マスを通る直線上のBitboard
pub fn line_bb(sq1: Square, sq2: Square) -> Bitboard {
    let idx1 = sq1.index() as i32;
    let idx2 = sq2.index() as i32;

    if idx1 == idx2 {
        return Bitboard::EMPTY;
    }

    let file1 = idx1 / 9;
    let rank1 = idx1 % 9;
    let file2 = idx2 / 9;
    let rank2 = idx2 % 9;

    let file_diff = file2 - file1;
    let rank_diff = rank2 - rank1;

    if file_diff != 0 && rank_diff != 0 && file_diff.abs() != rank_diff.abs() {
        return Bitboard::EMPTY;
    }

    if file_diff == 0 {
        return FILE_BB[file1 as usize];
    }

    if rank_diff == 0 {
        return RANK_BB[rank1 as usize];
    }

    let file_step = file_diff.signum();
    let rank_step = rank_diff.signum();

    let mut result = Bitboard::EMPTY;

    let mut f = file1;
    let mut r = rank1;
    while (0..=8).contains(&f) && (0..=8).contains(&r) {
        let idx = f * 9 + r;
        result.set(unsafe { Square::from_u8_unchecked(idx as u8) });
        f -= file_step;
        r -= rank_step;
    }

    let mut f = file1 + file_step;
    let mut r = rank1 + rank_step;
    while (0..=8).contains(&f) && (0..=8).contains(&r) {
        let idx = f * 9 + r;
        result.set(unsafe { Square::from_u8_unchecked(idx as u8) });
        f += file_step;
        r += rank_step;
    }

    result
}

/// sq1から見たsq2の方向（直線上/斜めのみ）を返す
#[inline]
pub fn direct_of(sq1: Square, sq2: Square) -> Option<Direct> {
    const fn signum(v: i32) -> i32 {
        if v < 0 {
            -1
        } else if v > 0 {
            1
        } else {
            0
        }
    }

    const fn build_direct_table() -> [[u8; Square::NUM]; Square::NUM] {
        let mut t = [[255u8; Square::NUM]; Square::NUM];
        let mut s1 = 0;
        while s1 < Square::NUM {
            let f1 = (s1 / 9) as i32;
            let r1 = (s1 % 9) as i32;
            let mut s2 = 0;
            while s2 < Square::NUM {
                let f2 = (s2 / 9) as i32;
                let r2 = (s2 % 9) as i32;
                let df = f2 - f1;
                let dr = r2 - r1;
                let dir = if df == 0 {
                    match signum(dr) {
                        -1 => Some(Direct::U),
                        1 => Some(Direct::D),
                        _ => None,
                    }
                } else if dr == 0 {
                    match signum(df) {
                        -1 => Some(Direct::R),
                        1 => Some(Direct::L),
                        _ => None,
                    }
                } else if (df * df) == (dr * dr) {
                    match (signum(df), signum(dr)) {
                        (-1, -1) => Some(Direct::RU),
                        (-1, 1) => Some(Direct::RD),
                        (1, -1) => Some(Direct::LU),
                        (1, 1) => Some(Direct::LD),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(d) = dir {
                    t[s1][s2] = d as u8;
                }
                s2 += 1;
            }
            s1 += 1;
        }
        t
    }

    static DIRECT_TABLE: [[u8; Square::NUM]; Square::NUM] = build_direct_table();

    debug_assert!(sq1.index() < Square::NUM);
    debug_assert!(sq2.index() < Square::NUM);
    // SAFETY: Square::index() は 0..=80 (Square::NUM=81) で保証されており、
    //         DIRECT_TABLE は [Square::NUM][Square::NUM] の固定長配列。
    unsafe { Direct::from_u8(*DIRECT_TABLE.get_unchecked(sq1.index()).get_unchecked(sq2.index())) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Color, File, Rank};

    #[test]
    fn test_const_slider_table_matches_runtime_bytes() {
        fn bytes(table: &SliderTable) -> Vec<u8> {
            // 構造体のパディングを読まず、全フィールドの全レーンをバイト列にする。
            table
                .lance_step_effect
                .iter()
                .flatten()
                .copied()
                .chain(table.qugiy_rook_mask.iter().flatten().copied())
                .chain(table.qugiy_bishop_mask.iter().flatten().flat_map(|bb| {
                    let (lo, hi) = bb.to_bitboards();
                    [lo, hi]
                }))
                .chain(table.qugiy_step_effect.iter().flatten().copied())
                .flat_map(|bb| [bb.p0(), bb.p1()])
                .flat_map(u64::to_ne_bytes)
                .collect()
        }

        let runtime = SliderTable {
            lance_step_effect: init_lance_step_effect(),
            qugiy_rook_mask: init_qugiy_rook_mask(),
            qugiy_bishop_mask: init_qugiy_bishop_mask(),
            qugiy_step_effect: init_qugiy_step_effect(),
        };
        let actual = bytes(slider_attacks());
        let expected = bytes(&runtime);
        assert_eq!(actual.len(), 81 * (2 * 16 + 2 * 16 + 2 * 32 + 6 * 16));
        assert_eq!(actual, expected);
        assert!(std::mem::align_of::<SliderTable>() >= 32);
    }

    fn slider_naive(sq: Square, occupied: Bitboard, dirs: &[(i32, i32)]) -> Bitboard {
        let mut result = Bitboard::EMPTY;
        let file = sq.file().index() as i32;
        let rank = sq.rank().index() as i32;

        for (df, dr) in dirs {
            let mut f = file + df;
            let mut r = rank + dr;
            while (0..=8).contains(&f) && (0..=8).contains(&r) {
                let target = square_from_coords(f, r);
                result.set(target);
                if occupied.contains(target) {
                    break;
                }
                f += df;
                r += dr;
            }
        }

        result
    }

    fn rook_naive(sq: Square, occupied: Bitboard) -> Bitboard {
        slider_naive(sq, occupied, &[(0, -1), (0, 1), (1, 0), (-1, 0)])
    }

    fn bishop_naive(sq: Square, occupied: Bitboard) -> Bitboard {
        slider_naive(sq, occupied, &[(1, -1), (-1, -1), (1, 1), (-1, 1)])
    }

    fn lance_naive(color: Color, sq: Square, occupied: Bitboard) -> Bitboard {
        let dir = if color == Color::Black {
            (0, -1)
        } else {
            (0, 1)
        };
        slider_naive(sq, occupied, &[dir])
    }

    fn rand64(state: &mut u64) -> u64 {
        *state ^= *state << 7;
        *state ^= *state >> 9;
        *state ^= *state << 8;
        *state
    }

    fn random_bitboard(state: &mut u64) -> Bitboard {
        let mut bb = Bitboard::EMPTY;
        for sq in Square::all() {
            if rand64(state) & 1 == 1 {
                bb.set(sq);
            }
        }
        bb
    }

    #[test]
    fn test_horse_effect() {
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let bb = horse_effect(sq55, Bitboard::EMPTY);
        assert_eq!(bb.count(), 20);
    }

    #[test]
    fn test_dragon_effect() {
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let bb = dragon_effect(sq55, Bitboard::EMPTY);
        assert_eq!(bb.count(), 20);
    }

    #[test]
    fn between_arithmetic_matches_all_square_pairs() {
        for a in Square::all() {
            for b in Square::all() {
                assert_eq!(between_bb(a, b), between_bb_reference(a, b), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn test_between_bb() {
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let bb = between_bb(sq55, sq51);
        assert_eq!(bb.count(), 3);
        assert!(bb.contains(Square::new(File::File5, Rank::Rank4)));
        assert!(bb.contains(Square::new(File::File5, Rank::Rank3)));
        assert!(bb.contains(Square::new(File::File5, Rank::Rank2)));

        let sq54 = Square::new(File::File5, Rank::Rank4);
        let bb = between_bb(sq55, sq54);
        assert!(bb.is_empty());

        let bb = between_bb(sq55, sq55);
        assert!(bb.is_empty());

        let sq64 = Square::new(File::File6, Rank::Rank4);
        let bb = between_bb(sq55, sq64);
        assert!(bb.is_empty());
    }

    #[test]
    fn test_line_bb() {
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let bb = line_bb(sq55, sq51);
        assert_eq!(bb.count(), 9);

        let sq64 = Square::new(File::File6, Rank::Rank4);
        let bb = line_bb(sq55, sq64);
        assert!(bb.contains(sq55));
        assert!(bb.contains(sq64));
    }

    #[test]
    fn test_rook_effect_random_matches_naive() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..32 {
            let occ = random_bitboard(&mut seed);
            for sq in Square::all() {
                let expected = rook_naive(sq, occ);
                assert_eq!(rook_effect(sq, occ), expected, "sq={:?}", sq);
            }
        }
    }

    #[test]
    fn test_bishop_effect_random_matches_naive() {
        let mut seed = 0x0F1E_2D3C_4B5A_6978u64;
        for _ in 0..32 {
            let occ = random_bitboard(&mut seed);
            for sq in Square::all() {
                let expected = bishop_naive(sq, occ);
                assert_eq!(bishop_effect(sq, occ), expected, "sq={:?}", sq);
            }
        }
    }

    #[test]
    fn rook_bishop_effects_random_matches_naive() {
        let mut seed = 0x2468_ACE1_3579_BDF0u64;
        for _ in 0..32 {
            let occ = random_bitboard(&mut seed);
            for sq in Square::all() {
                let both = RookBishopEffects::new(sq, occ);
                assert_eq!(both.rook(), rook_naive(sq, occ), "sq={sq:?}");
                assert_eq!(both.bishop(), bishop_naive(sq, occ), "sq={sq:?}");
            }
        }
    }

    /// `line` の占有の全パターンを、線の外が空の場合と埋まった場合の両方で渡す。
    fn for_each_line_occupancy(line: Bitboard, mut f: impl FnMut(Bitboard, Bitboard)) {
        let line = line.as_u128();
        let outside = Bitboard::ALL.as_u128() & !line;
        let to_bb = |bits: u128| Bitboard::from_u64_pair(bits as u64, (bits >> 64) as u64);
        let mut subset = 0u128;
        loop {
            f(to_bb(subset), to_bb(subset | outside));
            subset = subset.wrapping_sub(line) & line;
            if subset == 0 {
                break;
            }
        }
    }

    // AVX-512 の経路は、avx512f / avx512cd を有効にしてビルドし、対応 CPU で実行したときだけ通る。
    // それ以外のビルドでは汎用の経路を確かめる。
    #[test]
    fn rook_effect_matches_naive_for_every_line_occupancy() {
        for sq in Square::all() {
            let mut patterns = 0;
            for_each_line_occupancy(rook_naive(sq, Bitboard::EMPTY), |sparse, dense| {
                let expected = rook_naive(sq, sparse);
                for occ in [sparse, dense] {
                    assert_eq!(rook_effect(sq, occ), expected, "sq={sq:?} occ={occ:?}");
                    assert_eq!(
                        RookBishopEffects::new(sq, occ).rook(),
                        expected,
                        "sq={sq:?} occ={occ:?}"
                    );
                }
                patterns += 1;
            });
            assert_eq!(patterns, 1 << 16);
        }
    }

    // 通る経路の条件は飛車の全パターンのテストと同じ。
    #[test]
    fn bishop_effect_matches_naive_for_every_line_occupancy() {
        for sq in Square::all() {
            let line = bishop_naive(sq, Bitboard::EMPTY);
            let mut patterns = 0;
            for_each_line_occupancy(line, |sparse, dense| {
                let expected = bishop_naive(sq, sparse);
                for occ in [sparse, dense] {
                    assert_eq!(bishop_effect(sq, occ), expected, "sq={sq:?} occ={occ:?}");
                    assert_eq!(
                        RookBishopEffects::new(sq, occ).bishop(),
                        expected,
                        "sq={sq:?} occ={occ:?}"
                    );
                }
                patterns += 1;
            });
            assert_eq!(patterns, 1 << line.count());
        }
    }

    #[test]
    fn test_lance_effect_random_matches_naive() {
        let mut seed = 0x55AA_A55Au64;
        for _ in 0..32 {
            let occ = random_bitboard(&mut seed);
            for sq in Square::all() {
                let expected_b = lance_naive(Color::Black, sq, occ);
                let expected_w = lance_naive(Color::White, sq, occ);
                assert_eq!(lance_effect(Color::Black, sq, occ), expected_b, "sq={:?}", sq);
                assert_eq!(lance_effect(Color::White, sq, occ), expected_w, "sq={:?}", sq);
            }
        }
    }

    #[test]
    fn test_direct_of_basic() {
        let c = Square::new(File::File5, Rank::Rank5);
        assert_eq!(direct_of(c, Square::new(File::File4, Rank::Rank4)), Some(Direct::RU));
        assert_eq!(direct_of(c, Square::new(File::File6, Rank::Rank5)), Some(Direct::L));
        assert_eq!(direct_of(c, Square::new(File::File5, Rank::Rank7)), Some(Direct::D));
        assert_eq!(direct_of(c, Square::new(File::File7, Rank::Rank4)), None);
    }

    #[test]
    fn test_ray_effect_matches_between_and_step() {
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let blocker = Square::new(File::File7, Rank::Rank7); // on LD ray
        let occ = Bitboard::from_square(blocker);

        let ray = ray_effect(Direct::LD, sq55, occ);
        let expected = between_bb(sq55, Square::new(File::File8, Rank::Rank8));
        assert_eq!(ray, expected);

        let ray_clear = ray_effect(Direct::LD, sq55, Bitboard::EMPTY);
        let mask = slider_attacks().qugiy_step_effect[5][sq55.index()];
        assert_eq!(ray_clear, mask);

        let up = ray_effect(Direct::U, sq55, Bitboard::EMPTY);
        let lance_up = lance_effect(Color::Black, sq55, Bitboard::EMPTY);
        assert_eq!(up, lance_up);
    }

    #[test]
    fn slider_boundaries_match_naive() {
        for sq in Square::all() {
            for occupied in [
                Bitboard::EMPTY,
                Bitboard::ALL,
                Bitboard::from_square(Square::new(File::File5, Rank::Rank3)),
            ] {
                assert_eq!(rook_effect(sq, occupied), rook_naive(sq, occupied));
                assert_eq!(bishop_effect(sq, occupied), bishop_naive(sq, occupied));
                for color in [Color::Black, Color::White] {
                    assert_eq!(lance_effect(color, sq, occupied), lance_naive(color, sq, occupied));
                }
            }
        }
    }
}
