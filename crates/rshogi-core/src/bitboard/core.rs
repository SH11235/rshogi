//! Bitboard（128bit盤面表現）

use crate::types::Square;

/// Bitboard（128bit、16バイトアラインメント）
///
/// 縦型配置:
/// - `p[0]`: 1-7筋 (bit 0-62使用、bit 63未使用)
/// - `p[1]`: 8-9筋 (bit 0-17使用)
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
#[repr(C, align(16))]
pub struct Bitboard {
    p: [u64; 2],
}

impl Bitboard {
    /// 空のBitboard
    pub const EMPTY: Bitboard = Bitboard { p: [0, 0] };

    /// 全マスが立っているBitboard
    /// - `p[0]`: Files 1-7 (63bit使用、bit63未使用)
    /// - `p[1]`: Files 8-9 (18bit使用、bit18-63未使用)
    pub const ALL: Bitboard = Bitboard {
        p: [
            0x7FFF_FFFF_FFFF_FFFF, // Files 1-7: 63bit set
            0x0003_FFFF,           // Files 8-9: bits 0-17 set
        ],
    };

    /// 内部配列を直接指定して生成
    #[inline]
    pub const fn new(p0: u64, p1: u64) -> Bitboard {
        Bitboard { p: [p0, p1] }
    }

    /// u64ペアから生成
    #[inline]
    pub const fn from_u64_pair(p0: u64, p1: u64) -> Bitboard {
        Bitboard::new(p0, p1)
    }

    /// 単一マスのBitboard
    #[inline]
    pub const fn from_square(sq: Square) -> Bitboard {
        let idx = sq.index();
        if idx < 63 {
            Bitboard {
                p: [1u64 << idx, 0],
            }
        } else {
            Bitboard {
                p: [0, 1u64 << (idx - 63)],
            }
        }
    }

    /// 空かどうか
    #[inline]
    pub const fn is_empty(self) -> bool {
        (self.p[0] | self.p[1]) == 0
    }

    /// u128として取得（ハッシュ計算用）
    #[inline]
    pub const fn as_u128(self) -> u128 {
        (self.p[1] as u128) << 64 | self.p[0] as u128
    }

    /// 空でないかどうか
    #[inline]
    pub const fn is_not_empty(self) -> bool {
        !self.is_empty()
    }

    /// ビットが立っている数
    #[inline]
    pub const fn count(self) -> u32 {
        self.p[0].count_ones() + self.p[1].count_ones()
    }

    /// 2つ以上のビットが立っているか
    #[inline]
    pub const fn more_than_one(self) -> bool {
        // p[0]だけで2つ以上、またはp[1]だけで2つ以上、または両方に1つ以上
        if self.p[0] != 0 && (self.p[0] & (self.p[0] - 1)) != 0 {
            return true;
        }
        if self.p[1] != 0 && (self.p[1] & (self.p[1] - 1)) != 0 {
            return true;
        }
        self.p[0] != 0 && self.p[1] != 0
    }

    /// 最下位ビットのSquareを取得して消す
    ///
    /// 空の場合はデバッグビルドで panic し、release では `Square::SQ_11` を返す。
    /// 盤外のビット (`p[1]` の bit 18 以上) が立っていないことが前提。
    // 手生成で 1 手ごとに通るため、取り出した升の範囲は release では検査しない。
    #[inline]
    pub fn pop(&mut self) -> Square {
        if self.is_empty() {
            debug_assert!(!self.is_empty(), "pop() called on empty Bitboard");
            return Square::SQ_11;
        }

        if self.p[0] != 0 {
            let idx = self.p[0].trailing_zeros();
            self.p[0] &= self.p[0] - 1;
            // SAFETY: p[0] の有効ビットは 0..=62 なので idx は 0..=62。
            unsafe { Square::from_u8_unchecked(idx as u8) }
        } else {
            let idx = self.p[1].trailing_zeros();
            self.p[1] &= self.p[1] - 1;
            // SAFETY: p[1] の有効ビットは 0..=17 なので 63 + idx は 63..=80。
            unsafe { Square::from_u8_unchecked(63 + idx as u8) }
        }
    }

    /// 最下位ビットのSquareを取得（消さない）
    ///
    /// 空でないこと、盤外のビットが立っていないことが前提。`pop()` と同じ理由で release では検査しない。
    #[inline]
    pub const fn lsb_unchecked(self) -> Square {
        debug_assert!(self.is_not_empty(), "lsb_unchecked() called on empty Bitboard");
        if self.p[0] != 0 {
            // SAFETY: p[0] の有効ビットは 0..=62。
            unsafe { Square::from_u8_unchecked(self.p[0].trailing_zeros() as u8) }
        } else {
            // SAFETY: 空でなく p[1] の有効ビットは 0..=17 なので 63..=80。
            unsafe { Square::from_u8_unchecked(63 + self.p[1].trailing_zeros() as u8) }
        }
    }

    /// 最下位ビットのSquareを取得（消さない）
    ///
    /// 空の場合はNoneを返す。盤外のビットが立っていないことが前提。
    #[inline]
    pub fn lsb(self) -> Option<Square> {
        if self.is_empty() {
            None
        } else {
            Some(self.lsb_unchecked())
        }
    }

    /// 指定マスにビットが立っているか
    #[inline]
    pub const fn contains(self, sq: Square) -> bool {
        let idx = sq.index();
        if idx < 63 {
            (self.p[0] >> idx) & 1 != 0
        } else {
            (self.p[1] >> (idx - 63)) & 1 != 0
        }
    }

    /// ビットを立てる
    #[inline]
    pub fn set(&mut self, sq: Square) {
        let idx = sq.index();
        if idx < 63 {
            self.p[0] |= 1u64 << idx;
        } else {
            self.p[1] |= 1u64 << (idx - 63);
        }
    }

    /// ビットを消す
    #[inline]
    pub fn clear(&mut self, sq: Square) {
        let idx = sq.index();
        if idx < 63 {
            self.p[0] &= !(1u64 << idx);
        } else {
            self.p[1] &= !(1u64 << (idx - 63));
        }
    }

    /// ビットをXOR（トグル）
    #[inline]
    pub fn toggle(&mut self, sq: Square) {
        let idx = sq.index();
        if idx < 63 {
            self.p[0] ^= 1u64 << idx;
        } else {
            self.p[1] ^= 1u64 << (idx - 63);
        }
    }

    /// `p[0]`を取得
    #[inline]
    pub const fn p0(self) -> u64 {
        self.p[0]
    }

    /// `p[1]`を取得
    #[inline]
    pub const fn p1(self) -> u64 {
        self.p[1]
    }

    /// イテレータを返す
    #[inline]
    pub const fn iter(self) -> BitboardIter {
        BitboardIter(self)
    }

    /// (~self) & rhs を計算
    #[inline]
    pub const fn andnot(self, rhs: Bitboard) -> Bitboard {
        Bitboard {
            p: [
                (!self.p[0] & rhs.p[0]) & 0x7FFF_FFFF_FFFF_FFFF,
                (!self.p[1] & rhs.p[1]) & 0x0003_FFFF,
            ],
        }
    }

    // ==== Qugiyアルゴリズム用メソッド ====

    /// Squareが`p[0]`と`p[1]`のどちらに属するかを返す
    ///
    /// # Returns
    /// - `0`: `p[0]`に属する（1-7筋、index < 63）
    /// - `1`: `p[1]`に属する（8-9筋、index >= 63）
    #[inline]
    pub const fn part(sq: Square) -> usize {
        if sq.index() < 63 { 0 } else { 1 }
    }

    /// `p[N]`を取得（N = 0 or 1）
    ///
    /// # Type Parameters
    /// * `N` - 0 (`p[0]`) または 1 (`p[1]`)
    #[inline]
    pub const fn extract64<const N: usize>(self) -> u64 {
        self.p[N]
    }

    /// 128bit全体で1減算（Qugiyアルゴリズム用）
    ///
    /// # Algorithm
    /// - `p[0]` - 1を計算
    /// - `p[0]`がゼロの場合のみ`p[1]`から桁借り
    ///
    /// # Performance
    /// - SSE4.1: `_mm_cmpeq_epi64` + `_mm_alignr_epi8` + `_mm_add_epi64`
    /// - SSE2: `_mm_sub_epi64` + MSB抽出 + 追加減算
    /// - Scalar: 条件分岐
    #[inline]
    pub fn decrement(self) -> Bitboard {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
        unsafe {
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 2], __m128i>(self.p);
            let t2 = _mm_cmpeq_epi64(m, _mm_setzero_si128());
            let t2 = _mm_alignr_epi8::<8>(t2, _mm_set1_epi64x(-1));
            let t1 = _mm_add_epi64(m, t2);
            let p: [u64; 2] = std::mem::transmute(t1);
            Bitboard { p }
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "sse4.1")
        ))]
        unsafe {
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 2], __m128i>(self.p);
            let c = _mm_set_epi64x(0, 1);
            let t1 = _mm_sub_epi64(m, c);
            let t2 = _mm_srli_epi64::<63>(t1);
            let t2 = _mm_slli_si128::<8>(t2);
            let t1 = _mm_sub_epi64(t1, t2);
            let p: [u64; 2] = std::mem::transmute(t1);
            Bitboard { p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            Bitboard::from_u64_pair(
                self.p[0].wrapping_sub(1),
                if self.p[0] == 0 {
                    self.p[1].wrapping_sub(1)
                } else {
                    self.p[1]
                },
            )
        }
    }

    /// バイト順序を反転（Qugiyアルゴリズム用）
    ///
    /// 飛車の右方向と角の右上・右下方向の利きを求める際に使用。
    ///
    /// # Performance
    /// - SSSE3: `_mm_shuffle_epi8`
    /// - Scalar: `swap_bytes` + `p[0]`/`p[1]`交換
    #[inline]
    pub fn byte_reverse(self) -> Bitboard {
        #[cfg(all(target_arch = "x86_64", target_feature = "ssse3"))]
        unsafe {
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 2], __m128i>(self.p);
            let shuffle = _mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
            let result = _mm_shuffle_epi8(m, shuffle);
            let p: [u64; 2] = std::mem::transmute(result);
            Bitboard { p }
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "ssse3")
        ))]
        unsafe {
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 2], __m128i>(self.p);

            // SSE2でのバイト順反転実装
            // 目標: [b15, b14, ..., b1, b0] → [b0, b1, ..., b14, b15]

            // ステップ1: 各u16内のバイトを入れ替え（ビット単位シャッフル）
            // [b15,b14, b13,b12, ..., b1,b0] → [b14,b15, b12,b13, ..., b0,b1]
            let mask = _mm_set1_epi16(0x00FFu16 as i16);
            let lo = _mm_and_si128(m, mask);
            let hi = _mm_andnot_si128(mask, m);
            let swapped_bytes = _mm_or_si128(_mm_slli_epi16(lo, 8), _mm_srli_epi16(hi, 8));

            // ステップ2: 16bit単位で並び順を反転
            // [w7,w6,w5,w4,w3,w2,w1,w0] → [w0,w1,w2,w3,w4,w5,w6,w7]
            let shuffled = _mm_shufflehi_epi16(swapped_bytes, 0b00_01_10_11);
            let shuffled = _mm_shufflelo_epi16(shuffled, 0b00_01_10_11);

            // ステップ3: 64bitハーフを入れ替え
            // [w0,w1,w2,w3 | w4,w5,w6,w7] → [w4,w5,w6,w7 | w0,w1,w2,w3]
            let shuffled = _mm_shuffle_epi32(shuffled, 0b01_00_11_10);

            let p: [u64; 2] = std::mem::transmute(shuffled);
            Bitboard { p }
        }

        #[cfg(not(any(
            all(target_arch = "x86_64", target_feature = "ssse3"),
            all(target_arch = "x86_64", target_feature = "sse2")
        )))]
        {
            Bitboard::from_u64_pair(self.p[1].swap_bytes(), self.p[0].swap_bytes())
        }
    }

    /// SSE2 unpack命令の実装（静的メソッド）
    ///
    /// # Arguments
    /// * `hi_in`, `lo_in` - 入力Bitboard
    ///
    /// # Returns
    /// `(hi_out, lo_out)` where:
    /// - `hi_out.p[0] = lo_in.p[1]`, `hi_out.p[1] = hi_in.p[1]`
    /// - `lo_out.p[0] = lo_in.p[0]`, `lo_out.p[1] = hi_in.p[0]`
    #[inline]
    pub fn unpack(hi_in: Bitboard, lo_in: Bitboard) -> (Bitboard, Bitboard) {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        unsafe {
            use std::arch::x86_64::*;
            let hi_m = std::mem::transmute::<[u64; 2], __m128i>(hi_in.p);
            let lo_m = std::mem::transmute::<[u64; 2], __m128i>(lo_in.p);
            let hi_out_m = _mm_unpackhi_epi64(lo_m, hi_m);
            let lo_out_m = _mm_unpacklo_epi64(lo_m, hi_m);
            let hi_out_p: [u64; 2] = std::mem::transmute(hi_out_m);
            let lo_out_p: [u64; 2] = std::mem::transmute(lo_out_m);
            (Bitboard { p: hi_out_p }, Bitboard { p: lo_out_p })
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            let hi_out = Bitboard::from_u64_pair(lo_in.p[1], hi_in.p[1]);
            let lo_out = Bitboard::from_u64_pair(lo_in.p[0], hi_in.p[0]);
            (hi_out, lo_out)
        }
    }

    /// 2組のBitboardペアで128bit減算（静的メソッド）
    ///
    /// hi_in, lo_inをそれぞれ128bit整数とみなして1減算。
    ///
    /// # Algorithm
    /// - `lo_out = lo_in - 1`
    /// - `hi_out = hi_in + (lo_in == 0 ? -1 : 0)`（桁借り）
    #[inline]
    pub fn decrement_pair(hi_in: Bitboard, lo_in: Bitboard) -> (Bitboard, Bitboard) {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
        unsafe {
            use std::arch::x86_64::*;
            let hi_m = std::mem::transmute::<[u64; 2], __m128i>(hi_in.p);
            let lo_m = std::mem::transmute::<[u64; 2], __m128i>(lo_in.p);
            let hi_out_m = _mm_add_epi64(hi_m, _mm_cmpeq_epi64(lo_m, _mm_setzero_si128()));
            let lo_out_m = _mm_add_epi64(lo_m, _mm_set1_epi64x(-1));
            let hi_out_p: [u64; 2] = std::mem::transmute(hi_out_m);
            let lo_out_p: [u64; 2] = std::mem::transmute(lo_out_m);
            (Bitboard { p: hi_out_p }, Bitboard { p: lo_out_p })
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.1")))]
        {
            let hi_out_p0 = hi_in.p[0].wrapping_add(if lo_in.p[0] == 0 { u64::MAX } else { 0 });
            let hi_out_p1 = hi_in.p[1].wrapping_add(if lo_in.p[1] == 0 { u64::MAX } else { 0 });
            let lo_out_p0 = lo_in.p[0].wrapping_sub(1);
            let lo_out_p1 = lo_in.p[1].wrapping_sub(1);
            (
                Bitboard::from_u64_pair(hi_out_p0, hi_out_p1),
                Bitboard::from_u64_pair(lo_out_p0, lo_out_p1),
            )
        }
    }
}

// ビット演算
impl std::ops::BitAnd for Bitboard {
    type Output = Bitboard;

    #[inline]
    fn bitand(self, rhs: Bitboard) -> Bitboard {
        Bitboard {
            p: [self.p[0] & rhs.p[0], self.p[1] & rhs.p[1]],
        }
    }
}

impl std::ops::BitAndAssign for Bitboard {
    #[inline]
    fn bitand_assign(&mut self, rhs: Bitboard) {
        self.p[0] &= rhs.p[0];
        self.p[1] &= rhs.p[1];
    }
}

impl std::ops::BitOr for Bitboard {
    type Output = Bitboard;

    #[inline]
    fn bitor(self, rhs: Bitboard) -> Bitboard {
        Bitboard {
            p: [self.p[0] | rhs.p[0], self.p[1] | rhs.p[1]],
        }
    }
}

impl std::ops::BitOrAssign for Bitboard {
    #[inline]
    fn bitor_assign(&mut self, rhs: Bitboard) {
        self.p[0] |= rhs.p[0];
        self.p[1] |= rhs.p[1];
    }
}

impl std::ops::BitXor for Bitboard {
    type Output = Bitboard;

    #[inline]
    fn bitxor(self, rhs: Bitboard) -> Bitboard {
        Bitboard {
            p: [self.p[0] ^ rhs.p[0], self.p[1] ^ rhs.p[1]],
        }
    }
}

impl std::ops::BitXorAssign for Bitboard {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Bitboard) {
        self.p[0] ^= rhs.p[0];
        self.p[1] ^= rhs.p[1];
    }
}

impl std::ops::Not for Bitboard {
    type Output = Bitboard;

    #[inline]
    fn not(self) -> Bitboard {
        // 未使用ビットはマスク
        Bitboard {
            p: [!self.p[0] & 0x7FFF_FFFF_FFFF_FFFF, !self.p[1] & 0x0003_FFFF],
        }
    }
}

impl std::fmt::Debug for Bitboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Bitboard {{")?;
        // 盤面形式で表示（1段目から9段目、9筋から1筋）
        for rank in 0..9 {
            write!(f, "  ")?;
            for file in (0..9).rev() {
                let sq_idx = file * 9 + rank;
                let bit = if sq_idx < 63 {
                    (self.p[0] >> sq_idx) & 1
                } else {
                    (self.p[1] >> (sq_idx - 63)) & 1
                };
                write!(f, "{}", if bit == 1 { "●" } else { "・" })?;
            }
            writeln!(f)?;
        }
        write!(f, "}}")
    }
}

/// Bitboardイテレータ
pub struct BitboardIter(Bitboard);

impl Iterator for BitboardIter {
    type Item = Square;

    #[inline]
    fn next(&mut self) -> Option<Square> {
        if self.0.is_empty() {
            None
        } else {
            Some(self.0.pop())
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let count = self.0.count() as usize;
        (count, Some(count))
    }
}

impl ExactSizeIterator for BitboardIter {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{File, Rank};

    #[test]
    fn lsb_and_pop_return_every_board_square() {
        for index in 0..Square::NUM as u8 {
            let square = Square::from_u8(index).unwrap();
            let mut bb = Bitboard::from_square(square);
            assert_eq!(bb.lsb(), Some(square));
            assert_eq!(bb.pop(), square);
            assert!(bb.is_empty());
        }
        assert_eq!(Bitboard::EMPTY.lsb(), None);
    }

    #[test]
    fn test_bitboard_iter() {
        let sparse = [
            Square::new(File::File1, Rank::Rank1),
            Square::new(File::File5, Rank::Rank5),
            Square::new(File::File9, Rank::Rank9),
        ];
        let bb = sparse.iter().fold(Bitboard::EMPTY, |bb, &sq| bb | Bitboard::from_square(sq));
        for (bb, expected) in [
            (Bitboard::EMPTY, vec![]),
            (Bitboard::ALL, Square::all().collect()),
            (bb, sparse.to_vec()),
        ] {
            assert_eq!(bb.count() as usize, expected.len());
            assert_eq!(bb.is_empty(), expected.is_empty());
            assert_eq!(bb.is_not_empty(), !expected.is_empty());
            let mut iter = bb.iter();
            for (i, sq) in expected.iter().enumerate() {
                assert_eq!(iter.len(), expected.len() - i);
                assert_eq!(iter.next(), Some(*sq));
            }
            assert_eq!(iter.len(), 0);
            assert_eq!(iter.next(), None);
        }
    }

    // ==== Qugiyアルゴリズム用メソッドのテスト ====
}
