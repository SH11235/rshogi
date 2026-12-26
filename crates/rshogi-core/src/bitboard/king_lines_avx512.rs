//! 玉から伸びる 8 方向の線を 1 方向 1 バイトに詰め、ピンと飛・角の利きを求める（AVX-512BW / BITALG）
//!
//! 各バイトは玉に近い升ほど下位のビットに置く。方向ごとの「最も近い駒」が最下位ビットになるので、
//! 8 方向をまとめて分岐なしで処理できる。

use std::arch::x86_64::*;

use super::{BISHOP_STEP, Bitboard, ROOK_STEP};
use crate::types::Square;

/// 1 つの玉位置について、盤面の並びと方向別の並びを変換する表。
#[repr(C, align(64))]
struct KingLines {
    /// 方向別の各ビットの升がある、Bitboard のバイト番号
    byte: [u8; 64],
    /// そのバイトの中のビット。盤外に出た位置は 0
    bit: [u8; 64],
    /// 下位ワードの各升に対応する、方向別のビット番号
    inverse_lo: [u8; 64],
    /// 上位ワードの各升に対応する、方向別のビット番号
    inverse_hi: [u8; 32],
    /// 盤上の升に対応するビット
    valid: u64,
}

impl KingLines {
    const EMPTY: Self = Self {
        byte: [0; 64],
        bit: [0; 64],
        inverse_lo: [0; 64],
        inverse_hi: [0; 32],
        valid: 0,
    };

    const fn new(sq: usize) -> Self {
        const DIRS: [(i32, i32); 8] = [
            (1, 0),
            (0, 1),
            (-1, 0),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, -1),
            (-1, 1),
        ];
        let mut lines = Self::EMPTY;
        let mut dir = 0;
        while dir < DIRS.len() {
            let (df, dr) = DIRS[dir];
            let mut file = (sq / 9) as i32 + df;
            let mut rank = (sq % 9) as i32 + dr;
            let mut index = dir * 8;
            while file >= 0 && file < 9 && rank >= 0 && rank < 9 {
                let target = (file * 9 + rank) as usize;
                // Bitboard は下位ワードに 63 升、上位ワードに残りの 18 升を持つ。
                let position = if target < 63 { target } else { target + 1 };
                lines.byte[index] = (position / 8) as u8;
                lines.bit[index] = 1 << (position % 8);
                lines.valid |= 1 << index;
                file += df;
                rank += dr;
                index += 1;
            }
            dir += 1;
        }

        // 線の外の升は、どの線からも使われず常に 0 のビットへ向ける。
        assert!(lines.valid != u64::MAX);
        let unused = lines.valid.trailing_ones() as u8;
        lines.inverse_lo = [unused; 64];
        lines.inverse_hi = [unused; 32];
        let mut index = 0;
        while index < 64 {
            if lines.valid >> index & 1 != 0 {
                let position =
                    lines.byte[index] as usize * 8 + lines.bit[index].trailing_zeros() as usize;
                if position < 64 {
                    lines.inverse_lo[position] = index as u8;
                } else {
                    lines.inverse_hi[position - 64] = index as u8;
                }
            }
            index += 1;
        }
        lines
    }
}

static KING_LINES: [KingLines; Square::NUM] = {
    let mut table = [const { KingLines::EMPTY }; Square::NUM];
    let mut sq = 0;
    while sq < Square::NUM {
        table[sq] = KingLines::new(sq);
        sq += 1;
    }
    table
};

/// 1 つの玉から見た、方向別に並べ替えた盤面。
pub(crate) struct KingLineView {
    lines: &'static KingLines,
    ksq: Square,
}

#[inline(always)]
fn load(bb: Bitboard) -> __m128i {
    // SAFETY: このモジュールは avx512bw などが有効なときだけコンパイルされ、それらは sse2 を含む。
    unsafe { _mm_set_epi64x(bb.p1() as i64, bb.p0() as i64) }
}

impl KingLineView {
    #[inline(always)]
    pub(crate) fn new(ksq: Square) -> Self {
        // SAFETY: Square::index() は 0..=80、表は Square::NUM 要素。
        let lines = unsafe { KING_LINES.get_unchecked(ksq.index()) };
        Self { lines, ksq }
    }

    /// 盤面のビットを方向別に集める。
    #[inline(always)]
    fn gather(&self, bb: Bitboard) -> __m128i {
        // SAFETY: このモジュールは avx512bw が有効なときだけコンパイルされる。
        //         byte と bit は 64 バイト境界にある 64 バイトの配列。
        unsafe {
            let bytes = _mm512_shuffle_epi8(
                _mm512_broadcast_i32x4(load(bb)),
                _mm512_load_si512(self.lines.byte.as_ptr().cast()),
            );
            let bits = _mm512_load_si512(self.lines.bit.as_ptr().cast());
            _mm_cvtsi64_si128(_mm512_test_epi8_mask(bytes, bits) as i64)
        }
    }

    /// 方向別のビットを盤面へ戻す。盤外の位置のビットは 0 であること。
    #[inline(always)]
    fn scatter(&self, bits: __m128i) -> Bitboard {
        // SAFETY: このモジュールは avx512bitalg / avx512vl が有効なときだけコンパイルされる。
        //         __m128i と Bitboard はどちらも 16 バイトで、どのビット列も有効。
        //         inverse_lo は 64 バイト境界の 64 バイト、inverse_hi はそれに続く 32 バイト境界の 32 バイト。
        unsafe {
            let lo = _mm512_bitshuffle_epi64_mask(
                _mm512_broadcastq_epi64(bits),
                _mm512_load_si512(self.lines.inverse_lo.as_ptr().cast()),
            );
            let hi = _mm256_bitshuffle_epi64_mask(
                _mm256_broadcastq_epi64(bits),
                _mm256_load_si256(self.lines.inverse_hi.as_ptr().cast()),
            );
            // 64 ビットずつ書くと、直後の 128 ビットの読み出しに store-to-load forwarding が効かない。
            std::mem::transmute::<__m128i, Bitboard>(_mm_set_epi64x(i64::from(hi), lo as i64))
        }
    }

    /// 玉へのピンを求め、(間の駒, 飛び駒) を返す。
    ///
    /// `snipers` は、間の駒が無ければこの玉に利く相手の飛び駒。`enemy` は相手の駒全体。
    /// 飛び駒は、間の駒がこの玉の側の駒のときだけ返す。
    #[inline(always)]
    pub(crate) fn pins(
        &self,
        occupied: Bitboard,
        enemy: Bitboard,
        snipers: Bitboard,
    ) -> (Bitboard, Bitboard) {
        let snipers = self.gather(snipers);
        let occupied = self.gather(occupied);
        let enemy = self.gather(enemy);
        // SAFETY: このモジュールは avx512vl が有効なときだけコンパイルされ、それは sse2 を含む。
        let (blockers, pinners) = unsafe {
            let zero = _mm_setzero_si128();
            // 同じ線に飛び駒が重なっても奥の飛び駒のピンを見落とさないよう、飛び駒は占有から除く。
            let others = _mm_andnot_si128(snipers, occupied);
            let first = _mm_and_si128(others, _mm_sub_epi8(zero, others));
            let rest = _mm_xor_si128(others, first);
            let second = _mm_and_si128(rest, _mm_sub_epi8(zero, rest));
            // first 以上 second 未満の範囲。second が無ければ桁あふれで線の端まで、
            // first が無ければ second も無く空になる。
            let between = _mm_sub_epi8(second, first);
            let pinning = _mm_and_si128(snipers, between);
            let blockers = _mm_andnot_si128(_mm_cmpeq_epi8(pinning, zero), first);
            let own = _mm_cmpeq_epi8(_mm_and_si128(first, enemy), zero);
            (blockers, _mm_and_si128(pinning, own))
        };
        (self.scatter(blockers), self.scatter(pinners))
    }

    /// 玉の升に置いた飛・角の利きを (飛, 角) で返す。
    #[inline(always)]
    pub(crate) fn rook_bishop_effects(&self, occupied: Bitboard) -> (Bitboard, Bitboard) {
        let occupied = self.gather(occupied);
        // SAFETY: このモジュールは avx512vl が有効なときだけコンパイルされ、それは sse2 を含む。
        let reach = unsafe {
            let below = _mm_add_epi8(occupied, _mm_set1_epi8(-1));
            let valid = _mm_cvtsi64_si128(self.lines.valid as i64);
            _mm_and_si128(_mm_xor_si128(occupied, below), valid)
        };
        let queen = self.scatter(reach);
        let index = self.ksq.index();
        (queen & ROOK_STEP[index], queen & BISHOP_STEP[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitboard::{SQUARE_BB, between_bb, bishop_effect, rook_effect};

    fn random_board(seed: &mut u64) -> Bitboard {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        Bitboard::from_u64_pair(next() & next(), next() & next()) & Bitboard::ALL
    }

    #[test]
    fn pins_and_effects_match_line_walk() {
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..2000 {
            let occupied = random_board(&mut seed);
            let enemy = occupied & random_board(&mut seed);
            let sliders = enemy & random_board(&mut seed);
            for ksq in Square::all() {
                let lines = ROOK_STEP[ksq.index()] | BISHOP_STEP[ksq.index()];
                let snipers = sliders & lines;
                let others = occupied & !snipers;
                let mut blockers = Bitboard::EMPTY;
                let mut pinners = Bitboard::EMPTY;
                for sniper in snipers.iter() {
                    let between = between_bb(ksq, sniper) & others;
                    if between.count() == 1 {
                        blockers |= between;
                        if (between & enemy).is_empty() {
                            pinners |= SQUARE_BB[sniper.index()];
                        }
                    }
                }
                let view = KingLineView::new(ksq);
                assert_eq!(view.pins(occupied, enemy, snipers), (blockers, pinners), "{ksq:?}");
                assert_eq!(
                    view.rook_bishop_effects(occupied),
                    (rook_effect(ksq, occupied), bishop_effect(ksq, occupied)),
                    "{ksq:?}"
                );
            }
        }
    }
}
