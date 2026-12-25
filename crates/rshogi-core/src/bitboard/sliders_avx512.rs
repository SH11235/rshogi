//! 飛・角の 4 方向の利きを 1 本の zmm で求める（AVX-512F / CD）

use std::arch::x86_64::*;

use super::Bitboard;
use super::sliders::ray;
use crate::types::Square;

/// 4 方向のレイ。升番号が増える 2 方向、減る 2 方向の順に、各方向を下位・上位ワードで持つ。
#[repr(C, align(64))]
struct Rays([u64; 8]);

impl Rays {
    const fn new(sq: usize, dirs: [(i32, i32); 4]) -> Self {
        let mut words = [0u64; 8];
        let mut i = 0;
        while i < dirs.len() {
            let (df, dr) = dirs[i];
            let bb = ray((sq / 9) as i32, (sq % 9) as i32, df, dr);
            words[2 * i] = bb.p0();
            words[2 * i + 1] = bb.p1();
            i += 1;
        }
        Self(words)
    }
}

const fn build_rays(dirs: [(i32, i32); 4]) -> [Rays; Square::NUM] {
    let mut table = [const { Rays([0; 8]) }; Square::NUM];
    let mut sq = 0;
    while sq < Square::NUM {
        table[sq] = Rays::new(sq, dirs);
        sq += 1;
    }
    table
}

// 升番号は 筋 * 9 + 段。前半 2 方向は増加、後半 2 方向は減少でなければならない。
static ROOK_RAYS: [Rays; Square::NUM] = build_rays([(1, 0), (0, 1), (-1, 0), (0, -1)]);
static BISHOP_RAYS: [Rays; Square::NUM] = build_rays([(1, 1), (1, -1), (-1, -1), (-1, 1)]);

/// 占有を 4 方向分に複製する。
#[inline(always)]
fn broadcast(occupied: Bitboard) -> __m512i {
    // SAFETY: このモジュールは avx512f が有効なときだけコンパイルされる。
    unsafe { _mm512_broadcast_i32x4(_mm_set_epi64x(occupied.p1() as i64, occupied.p0() as i64)) }
}

#[inline(always)]
fn rays_at(table: &[Rays; Square::NUM], sq: Square) -> &Rays {
    // SAFETY: Square::index() は 0..=80、表は Square::NUM 要素。
    unsafe { table.get_unchecked(sq.index()) }
}

#[inline(always)]
fn attacks(rays: &Rays, occupied: __m512i) -> Bitboard {
    // SAFETY: このモジュールは avx512f / avx512cd が有効なときだけコンパイルされ、
    //         avx512f は avx2 を含む。Rays は 64 バイト長・64 バイト境界で、
    //         __m128i と [u64; 2] は同じ大きさでどのビット列も有効。
    unsafe {
        let ray = _mm512_load_si512(rays.0.as_ptr().cast());
        let hits = _mm512_and_si512(ray, occupied);

        // 増加方向は最下位の駒まで、減少方向は最上位の駒から上を残す。
        // 駒が無いワードは、桁借りと、64 以上の算術シフトが符号で埋まることにより全ビットになる。
        let up = _mm512_xor_si512(hits, _mm512_add_epi64(hits, _mm512_set1_epi64(-1)));
        let span = _mm512_mask_srav_epi64(
            up,
            0b1111_0000,
            _mm512_set1_epi64(i64::MIN),
            _mm512_lzcnt_epi64(hits),
        );

        // 駒のある升から見て遠いワード（増加方向は上位、減少方向は下位）は、
        // 近いワードに駒があれば利きが届かない。
        let near = _mm512_shuffle_epi32::<0b01_00_11_10>(hits);
        let open = !_mm512_mask_test_epi64_mask(0b0101_1010, near, near);
        let effect = _mm512_maskz_and_epi64(open, ray, span);

        let half =
            _mm256_or_si256(_mm512_castsi512_si256(effect), _mm512_extracti64x4_epi64::<1>(effect));
        let merged =
            _mm_or_si128(_mm256_castsi256_si128(half), _mm256_extracti128_si256::<1>(half));
        let [lo, hi] = std::mem::transmute::<__m128i, [u64; 2]>(merged);
        Bitboard::from_u64_pair(lo, hi)
    }
}

/// 飛車の利き
#[inline]
pub fn rook_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    attacks(rays_at(&ROOK_RAYS, sq), broadcast(occupied))
}

/// 角の利き
#[inline]
pub fn bishop_effect(sq: Square, occupied: Bitboard) -> Bitboard {
    attacks(rays_at(&BISHOP_RAYS, sq), broadcast(occupied))
}

/// 飛車と角の両方の利き。両方が必ず要る箇所で、それぞれ 1 回だけ参照する。
///
/// 占有の複製を共有し、作成時にまとめて計算する。
#[derive(Clone, Copy)]
pub struct RookBishopEffects {
    rook: Bitboard,
    bishop: Bitboard,
}

impl RookBishopEffects {
    /// `sq` に置いた飛・角の、占有 `occupied` での利きを用意する。
    #[inline(always)]
    pub fn new(sq: Square, occupied: Bitboard) -> Self {
        let occupied = broadcast(occupied);
        Self {
            rook: attacks(rays_at(&ROOK_RAYS, sq), occupied),
            bishop: attacks(rays_at(&BISHOP_RAYS, sq), occupied),
        }
    }

    /// 飛車の利きを返す。
    #[inline(always)]
    pub fn rook(self) -> Bitboard {
        self.rook
    }

    /// 角の利きを返す。
    #[inline(always)]
    pub fn bishop(self) -> Bitboard {
        self.bishop
    }
}
