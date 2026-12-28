//! DenseConcat の L1 より後ろを、途中の値をレジスタに持ったまま計算する AVX-512 の部品。
//!
//! 活性化は `tail_avx2` と同じく、i32 を i16 に飽和させてから求める。範囲外の値の活性は飽和後の値の
//! 活性と等しいので、全 i32 で i64 の式と一致する。

use super::accumulator::Aligned;
use super::dense_concat_tail::{FC1_IN, FC2_IN};
use super::layers::{AffineTransform, m512_add_dpbusd_epi32};
use std::arch::x86_64::*;

/// 32x64 の入力の 4 バイトの組の数。
const CHUNKS: usize = FC1_IN / 4;
/// 32x64 の出力を持つレジスタの数。
const ROWS: usize = 4;

/// L1 の出力 16 個の活性 (二乗 16 個、線形 16 個)。
#[inline]
fn activate_l1(fc0: &[i32; 16]) -> __m256i {
    // SAFETY: cfg が AVX512BW を保証する。fc0 は 64 バイトで、非整列の load を使う。
    unsafe {
        let words = _mm512_cvtsepi32_epi16(_mm512_loadu_si512(fc0.as_ptr().cast()));
        let squared = _mm256_srli_epi16::<3>(_mm256_mulhi_epi16(words, words));
        let bytes = _mm256_packs_epi16(squared, _mm256_srai_epi16::<6>(words));
        _mm256_permute4x64_epi64::<0b1101_1000>(_mm256_max_epi8(bytes, _mm256_setzero_si256()))
    }
}

/// 32x64 の出力 64 個の活性を (二乗, 線形) で返す。
#[inline]
fn activate_l2(rows: [__m512i; ROWS]) -> (__m512i, __m512i) {
    // SAFETY: cfg が AVX512BW を保証する。
    unsafe {
        let low = _mm512_packs_epi32(rows[0], rows[1]);
        let high = _mm512_packs_epi32(rows[2], rows[3]);
        let squared = |words| _mm512_srli_epi16::<3>(_mm512_mulhi_epi16(words, words));
        let linear = _mm512_packs_epi16(_mm512_srai_epi16::<6>(low), _mm512_srai_epi16::<6>(high));
        // pack は 128 bit lane ごとに並べるので、4 バイトの組を入力の順に戻す。
        let order = _mm512_setr_epi32(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15);
        (
            _mm512_permutexvar_epi32(order, _mm512_packs_epi16(squared(low), squared(high))),
            _mm512_permutexvar_epi32(order, _mm512_max_epi8(linear, _mm512_setzero_si512())),
        )
    }
}

/// DenseConcat の生スコア (skip を足す前) を返す。`activations` には 160 個の活性を書く。
#[inline]
pub(super) fn propagate_dense_concat<const FC0_OUT: usize, const FC1_OUT: usize>(
    fc0: &[i32; FC0_OUT],
    l2: &AffineTransform<FC1_IN, FC1_OUT>,
    output: &AffineTransform<FC2_IN, 1>,
    activations: Option<&mut [u8; FC2_IN]>,
) -> i32 {
    const { assert!(FC0_OUT == 16 && FC1_OUT == 16 * ROWS) };
    assert!(l2.weights.len() >= FC1_IN * FC1_OUT && output.weights.len() >= FC2_IN);
    let c0 = activate_l1(fc0.as_slice().try_into().expect("FC0_OUT is 16"));
    // SAFETY: cfg が AVX512BW を保証する。32x64 の重みは 64 バイト境界の [CHUNKS][FC1_OUT][4]、
    // バイアスは FC1_OUT 個の i32。160x1 の重みと activations は FC2_IN バイトで、非整列で読み書きする。
    // どの活性も 0..=127 なので、dpbusd の代わりの maddubs でも飽和しない。
    unsafe {
        let mut chunks = Aligned([0i32; CHUNKS]);
        _mm256_store_si256(chunks.0.as_mut_ptr().cast(), c0);

        let weights = l2.weights.as_ptr().cast::<__m512i>();
        let biases = l2.biases.as_ptr().cast::<__m512i>();
        let mut rows: [__m512i; ROWS] = std::array::from_fn(|k| _mm512_loadu_si512(biases.add(k)));
        for (chunk, &input) in chunks.0.iter().enumerate() {
            let input = _mm512_set1_epi32(input);
            for (k, row) in rows.iter_mut().enumerate() {
                let weight = _mm512_load_si512(weights.add(chunk * ROWS + k));
                m512_add_dpbusd_epi32::<false>(row, input, weight);
            }
        }
        let (squared, linear) = activate_l2(rows);

        let weights = output.weights.as_ptr();
        let mut sum = _mm512_setzero_si512();
        let head = _mm256_loadu_si256(weights.cast());
        m512_add_dpbusd_epi32::<false>(
            &mut sum,
            _mm512_zextsi256_si512(c0),
            _mm512_zextsi256_si512(head),
        );
        for (k, &values) in [squared, linear].iter().enumerate() {
            let weight = _mm512_loadu_si512(weights.add(FC1_IN + k * 64).cast());
            m512_add_dpbusd_epi32::<false>(&mut sum, values, weight);
        }
        if let Some(activations) = activations {
            let out = activations.as_mut_ptr();
            _mm256_storeu_si256(out.cast(), c0);
            _mm512_storeu_si512(out.add(FC1_IN).cast(), squared);
            _mm512_storeu_si512(out.add(FC1_IN + 64).cast(), linear);
        }
        output.biases[0].wrapping_add(_mm512_reduce_add_epi32(sum))
    }
}
