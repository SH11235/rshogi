//! Bitboard256（256bit、角の4方向同時計算用）

use super::Bitboard;

/// byte_reverse用シャッフルマスク（各128bitレーン内でバイト順反転）
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
const BYTE_REVERSE_SHUFFLE: std::arch::x86_64::__m256i = unsafe {
    // SAFETY: [u8; 32] と __m256i は同じサイズで、全ビットパターンが有効。値として変換する。
    std::mem::transmute::<[u8; 32], std::arch::x86_64::__m256i>([
        15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, // 下位128bitレーン
        15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, // 上位128bitレーン
    ])
};

/// Bitboard256（256bit、32バイトアライン）
///
/// 角の利き計算で4方向（左上・左下・右上・右下）を同時に計算するために使用。
/// 内部的には2つのBitboardまたは4つのu64で表現される。
///
/// 格納形式は `[u64; 4]`。x86_64 で AVX2 が有効な場合、演算には `__m256i` を使う。
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C, align(32))]
pub struct Bitboard256 {
    p: [u64; 4],
}

impl Bitboard256 {
    /// ゼロで初期化
    pub const ZERO: Bitboard256 = Bitboard256 { p: [0, 0, 0, 0] };

    /// 4つのu64から生成
    #[inline]
    pub const fn from_u64_array(p: [u64; 4]) -> Bitboard256 {
        Bitboard256 { p }
    }

    /// 単一のBitboardを複製して256bitに拡張
    ///
    /// 結果: `[bb.p[0], bb.p[1], bb.p[0], bb.p[1]]`
    #[inline]
    pub fn new(bb: Bitboard) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            // _mm_set_epi64xでアライメント問題を回避（引数順序: 上位, 下位）
            let bb_m = _mm_set_epi64x(bb.extract64::<1>() as i64, bb.extract64::<0>() as i64);
            let result_m = _mm256_broadcastsi128_si256(bb_m);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard256 {
                p: [
                    bb.extract64::<0>(),
                    bb.extract64::<1>(),
                    bb.extract64::<0>(),
                    bb.extract64::<1>(),
                ],
            }
        }
    }

    /// 2つのBitboardから生成
    ///
    /// # Arguments
    /// * `bb0` - 下位128bit
    /// * `bb1` - 上位128bit
    ///
    /// 結果: `[bb0.p[0], bb0.p[1], bb1.p[0], bb1.p[1]]`
    #[inline]
    pub fn from_bitboards(bb0: Bitboard, bb1: Bitboard) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            // _mm_set_epi64xでアライメント問題を回避（引数順序: 上位, 下位）
            let bb0_m = _mm_set_epi64x(bb0.extract64::<1>() as i64, bb0.extract64::<0>() as i64);
            let bb1_m = _mm_set_epi64x(bb1.extract64::<1>() as i64, bb1.extract64::<0>() as i64);
            let result_m = _mm256_castsi128_si256(bb0_m);
            let result_m = _mm256_inserti128_si256::<1>(result_m, bb1_m);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard256 {
                p: [
                    bb0.extract64::<0>(),
                    bb0.extract64::<1>(),
                    bb1.extract64::<0>(),
                    bb1.extract64::<1>(),
                ],
            }
        }
    }

    /// 2つのBitboardに分割
    ///
    /// # Returns
    /// `(下位128bit, 上位128bit)`
    #[inline]
    pub fn to_bitboards(self) -> (Bitboard, Bitboard) {
        (
            Bitboard::from_u64_pair(self.p[0], self.p[1]),
            Bitboard::from_u64_pair(self.p[2], self.p[3]),
        )
    }

    /// 単一のBitboardに統合（OR演算）
    ///
    /// 角の利き計算の最終段階で使用。
    #[inline]
    pub fn merge(self) -> Bitboard {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 4], __m256i>(self.p);
            // 上位128bitを抽出
            let hi = _mm256_extracti128_si256::<1>(m);
            // 下位128bitを取得
            let lo = _mm256_castsi256_si128(m);
            // OR演算
            let result_m = _mm_or_si128(lo, hi);
            let result_p: [u64; 2] = std::mem::transmute(result_m);
            Bitboard::from_u64_pair(result_p[0], result_p[1])
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard::from_u64_pair(self.p[0] | self.p[2], self.p[1] | self.p[3])
        }
    }

    /// バイト順序を反転
    ///
    /// 2つのBitboardを個別に反転。
    #[inline]
    pub fn byte_reverse(self) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let m = std::mem::transmute::<[u64; 4], __m256i>(self.p);
            let result_m = _mm256_shuffle_epi8(m, BYTE_REVERSE_SHUFFLE);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let bb0 = Bitboard::from_u64_pair(self.p[0], self.p[1]);
            let bb1 = Bitboard::from_u64_pair(self.p[2], self.p[3]);
            Bitboard256::from_bitboards(bb0.byte_reverse(), bb1.byte_reverse())
        }
    }

    /// 2組のBitboard256ペアで256bit減算（静的メソッド）
    ///
    /// # Algorithm
    /// - `lo_out = lo_in - 1`（4つのu64すべて）
    /// - `hi_out = hi_in + (lo_in == 0 ? -1 : 0)`（各u64ごとに桁借り判定）
    ///
    /// # Performance
    /// - AVX2: `_mm256_add_epi64` + `_mm256_cmpeq_epi64`
    /// - Scalar: 各u64を個別に処理
    #[inline]
    pub fn decrement_pair(hi_in: Bitboard256, lo_in: Bitboard256) -> (Bitboard256, Bitboard256) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let hi_m = std::mem::transmute::<[u64; 4], __m256i>(hi_in.p);
            let lo_m = std::mem::transmute::<[u64; 4], __m256i>(lo_in.p);
            let hi_out_m = _mm256_add_epi64(hi_m, _mm256_cmpeq_epi64(lo_m, _mm256_setzero_si256()));
            let lo_out_m = _mm256_add_epi64(lo_m, _mm256_set1_epi64x(-1));
            let hi_out_p: [u64; 4] = std::mem::transmute(hi_out_m);
            let lo_out_p: [u64; 4] = std::mem::transmute(lo_out_m);
            (Bitboard256 { p: hi_out_p }, Bitboard256 { p: lo_out_p })
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let mut hi_out_p = [0u64; 4];
            let mut lo_out_p = [0u64; 4];
            for i in 0..4 {
                hi_out_p[i] = hi_in.p[i].wrapping_add(if lo_in.p[i] == 0 { u64::MAX } else { 0 });
                lo_out_p[i] = lo_in.p[i].wrapping_sub(1);
            }
            (Bitboard256 { p: hi_out_p }, Bitboard256 { p: lo_out_p })
        }
    }

    /// 256bit unpack命令の実装（静的メソッド）
    ///
    /// 128bit ごとに、2 入力の上位・下位の 64bit レーンを交互に並べる。
    ///
    /// # Algorithm
    /// SSE2のunpackを2回適用：
    /// - `hi_out = unpack_hi(lo_in, hi_in)`
    /// - `lo_out = unpack_lo(lo_in, hi_in)`
    ///
    /// # Performance
    /// - AVX2: `_mm256_unpackhi_epi64` + `_mm256_unpacklo_epi64`
    /// - SSE2: 2組の`_mm_unpackhi_epi64` + `_mm_unpacklo_epi64`
    /// - Scalar: 手動シャッフル
    #[inline]
    pub fn unpack(hi_in: Bitboard256, lo_in: Bitboard256) -> (Bitboard256, Bitboard256) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let hi_m = std::mem::transmute::<[u64; 4], __m256i>(hi_in.p);
            let lo_m = std::mem::transmute::<[u64; 4], __m256i>(lo_in.p);
            let hi_out_m = _mm256_unpackhi_epi64(lo_m, hi_m);
            let lo_out_m = _mm256_unpacklo_epi64(lo_m, hi_m);
            let hi_out_p: [u64; 4] = std::mem::transmute(hi_out_m);
            let lo_out_p: [u64; 4] = std::mem::transmute(lo_out_m);
            (Bitboard256 { p: hi_out_p }, Bitboard256 { p: lo_out_p })
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;

            // 下位128bit
            let hi_lo = _mm_set_epi64x(hi_in.p[1] as i64, hi_in.p[0] as i64);
            let lo_lo = _mm_set_epi64x(lo_in.p[1] as i64, lo_in.p[0] as i64);
            let hi_out_lo = _mm_unpackhi_epi64(lo_lo, hi_lo);
            let lo_out_lo = _mm_unpacklo_epi64(lo_lo, hi_lo);

            // 上位128bit
            let hi_hi = _mm_set_epi64x(hi_in.p[3] as i64, hi_in.p[2] as i64);
            let lo_hi = _mm_set_epi64x(lo_in.p[3] as i64, lo_in.p[2] as i64);
            let hi_out_hi = _mm_unpackhi_epi64(lo_hi, hi_hi);
            let lo_out_hi = _mm_unpacklo_epi64(lo_hi, hi_hi);

            // 結果を配列に変換
            let hi_out_lo_arr: [u64; 2] = std::mem::transmute(hi_out_lo);
            let hi_out_hi_arr: [u64; 2] = std::mem::transmute(hi_out_hi);
            let lo_out_lo_arr: [u64; 2] = std::mem::transmute(lo_out_lo);
            let lo_out_hi_arr: [u64; 2] = std::mem::transmute(lo_out_hi);

            (
                Bitboard256 {
                    p: [
                        hi_out_lo_arr[0],
                        hi_out_lo_arr[1],
                        hi_out_hi_arr[0],
                        hi_out_hi_arr[1],
                    ],
                },
                Bitboard256 {
                    p: [
                        lo_out_lo_arr[0],
                        lo_out_lo_arr[1],
                        lo_out_hi_arr[0],
                        lo_out_hi_arr[1],
                    ],
                },
            )
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            // スカラー版
            // unpackhi: lo[1,3], hi[1,3]
            // unpacklo: lo[0,2], hi[0,2]
            let hi_out = Bitboard256 {
                p: [lo_in.p[1], hi_in.p[1], lo_in.p[3], hi_in.p[3]],
            };
            let lo_out = Bitboard256 {
                p: [lo_in.p[0], hi_in.p[0], lo_in.p[2], hi_in.p[2]],
            };
            (hi_out, lo_out)
        }
    }
}

// ビット演算
impl std::ops::BitAnd for Bitboard256 {
    type Output = Bitboard256;

    #[inline]
    fn bitand(self, rhs: Bitboard256) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let lhs_m = std::mem::transmute::<[u64; 4], __m256i>(self.p);
            let rhs_m = std::mem::transmute::<[u64; 4], __m256i>(rhs.p);
            let result_m = _mm256_and_si256(lhs_m, rhs_m);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard256 {
                p: [
                    self.p[0] & rhs.p[0],
                    self.p[1] & rhs.p[1],
                    self.p[2] & rhs.p[2],
                    self.p[3] & rhs.p[3],
                ],
            }
        }
    }
}

impl std::ops::BitOr for Bitboard256 {
    type Output = Bitboard256;

    #[inline]
    fn bitor(self, rhs: Bitboard256) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let lhs_m = std::mem::transmute::<[u64; 4], __m256i>(self.p);
            let rhs_m = std::mem::transmute::<[u64; 4], __m256i>(rhs.p);
            let result_m = _mm256_or_si256(lhs_m, rhs_m);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard256 {
                p: [
                    self.p[0] | rhs.p[0],
                    self.p[1] | rhs.p[1],
                    self.p[2] | rhs.p[2],
                    self.p[3] | rhs.p[3],
                ],
            }
        }
    }
}

impl std::ops::BitXor for Bitboard256 {
    type Output = Bitboard256;

    #[inline]
    fn bitxor(self, rhs: Bitboard256) -> Bitboard256 {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        unsafe {
            // SAFETY: cfg が必要な SIMD 命令の利用を保証する。整数配列と SIMD 型は
            // 同じサイズで全ビットパターンが有効。全レーンを初期化して値として変換する。
            use std::arch::x86_64::*;
            let lhs_m = std::mem::transmute::<[u64; 4], __m256i>(self.p);
            let rhs_m = std::mem::transmute::<[u64; 4], __m256i>(rhs.p);
            let result_m = _mm256_xor_si256(lhs_m, rhs_m);
            let result_p: [u64; 4] = std::mem::transmute(result_m);
            Bitboard256 { p: result_p }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            Bitboard256 {
                p: [
                    self.p[0] ^ rhs.p[0],
                    self.p[1] ^ rhs.p[1],
                    self.p[2] ^ rhs.p[2],
                    self.p[3] ^ rhs.p[3],
                ],
            }
        }
    }
}
