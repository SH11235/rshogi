//! L1 より後ろを、途中の値をレジスタに持ったまま計算する AVX2 の部品。
//!
//! 活性化は i32 を i16 に飽和させてから求める。範囲外の値は 32767 か -32768 になり、二乗の
//! `(x * x) >> 19` は 2047 か 2048、線形の `x >> 6` は 511 か -512 である。どちらも 0..=127 に
//! 切り詰めた値は、元の値の 127 (負の線形は 0) と等しいので、全 i32 で i64 の式と一致する。

use super::accumulator::Aligned;
#[cfg(ls_dense_concat)]
use super::dense_concat_tail::{FC1_IN, FC2_IN};
use super::layers::{AffineTransform, hsum_i32_avx2, m256_add_dpbusd_epi32};
use std::arch::x86_64::*;

/// packs の intrinsic は汎用の min / max / shuffle に展開され、前後の shift や並べ替えと混ざって
/// 1 命令に戻らないことがあるので、命令を直接指定する。
macro_rules! packs {
    ($name:ident, $instruction:literal) => {
        #[inline]
        fn $name(a: __m256i, b: __m256i) -> __m256i {
            let packed;
            // SAFETY: cfg が AVX2 を保証する。レジスタだけを読み書きする。
            unsafe {
                std::arch::asm!(
                    concat!($instruction, " {packed}, {a}, {b}"),
                    packed = lateout(ymm_reg) packed,
                    a = in(ymm_reg) a,
                    b = in(ymm_reg) b,
                    options(pure, nomem, nostack, preserves_flags),
                );
            }
            packed
        }
    };
}

packs!(packs_epi32, "vpackssdw");
packs!(packs_epi16, "vpacksswb");

/// i16 に飽和済みの値から、上限を切り詰める前の (二乗, 線形) を返す。
#[inline]
fn activate(words: __m256i) -> (__m256i, __m256i) {
    // SAFETY: cfg が AVX2 を保証する。
    unsafe {
        let squared = _mm256_srli_epi16(_mm256_mulhi_epi16(words, words), 3);
        (squared, _mm256_srai_epi16(words, 6))
    }
}

/// 128 bit lane ごとに並んだ 4 バイトの組を、入力の順に戻す。
#[inline]
fn restore_order(bytes: __m256i) -> __m256i {
    // SAFETY: cfg が AVX2 を保証する。
    unsafe { _mm256_permutevar8x32_epi32(bytes, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7)) }
}

/// L1 の出力 16 個の活性 (二乗 16 個、線形 16 個)。
#[inline]
fn activate_l1<const L1_OUT: usize>(l1_out: &[i32; L1_OUT]) -> __m256i {
    assert!(L1_OUT == 16);
    // SAFETY: cfg が AVX2 を保証する。l1_out は 16 個の i32 で、非整列の load を使う。
    unsafe {
        let input = l1_out.as_ptr().cast::<__m256i>();
        let words = packs_epi32(_mm256_loadu_si256(input), _mm256_loadu_si256(input.add(1)));
        let (squared, linear) = activate(words);
        restore_order(_mm256_max_epi8(packs_epi16(squared, linear), _mm256_setzero_si256()))
    }
}

/// L2 の入力の 4 バイトの組の数。
const CHUNKS: usize = 8;

/// L2 の入力の各 chunk を全要素に広げたもの。
type Inputs = [__m256i; CHUNKS];

#[inline]
fn broadcast_chunks(input: __m256i) -> Inputs {
    // SAFETY: cfg が AVX2 を保証する。
    std::array::from_fn(|chunk| unsafe {
        _mm256_permutevar8x32_epi32(input, _mm256_set1_epi32(chunk as i32))
    })
}

/// L2 の 8 chunk 分の `maddubs` を、i16 のまま全部足すための初期値とバイアス。
///
/// i16 の加算は 2^16 を法とするので、途中の桁あふれは結果に影響しない。最後の和の取り得る範囲の
/// 幅が 65535 以下なら、範囲が i16 に収まるだけずらした値を初期値に入れ、i32 のバイアスで戻す。
#[derive(Clone)]
pub(super) struct L2Words<const OUT: usize> {
    initial: Aligned<[[i16; 2]; OUT]>,
    biases: Aligned<[i32; OUT]>,
}

/// 入力が 32 バイトでないか、1 要素でも和の幅が i16 を超えるなら `None`。
pub(super) fn l2_words<const IN: usize, const OUT: usize>(
    l2: &AffineTransform<IN, OUT>,
) -> Option<L2Words<OUT>> {
    if l2.weights.len() != CHUNKS * 4 * OUT {
        return None;
    }
    let mut words = L2Words {
        initial: Aligned([[0; 2]; OUT]),
        biases: Aligned(l2.biases),
    };
    for (output, (initial, bias)) in words.initial.0.iter_mut().zip(&mut words.biases.0).enumerate()
    {
        for (lane, initial) in initial.iter_mut().enumerate() {
            let (min, max) = l2
                .weights
                .chunks_exact(OUT * 4)
                .flat_map(|column| &column[output * 4 + lane * 2..][..2])
                .map(|&weight| i32::from(weight) * 127)
                .fold((0, 0), |(min, max), v| (min + v.min(0), max + v.max(0)));
            if max - min > i32::from(u16::MAX) {
                return None;
            }
            let shift = (max - i32::from(i16::MAX)).max(0) + (min - i32::from(i16::MIN)).min(0);
            *initial = i16::try_from(-shift).ok()?;
            *bias = bias.wrapping_add(shift);
        }
    }
    Some(words)
}

/// `words` を使い、入力と k から L2 の出力 8k..8k+8 を求める関数を返す。
#[inline]
fn rows_from_words<const IN: usize, const OUT: usize>(
    l2: &AffineTransform<IN, OUT>,
    words: &L2Words<OUT>,
) -> impl Fn(&Inputs, usize) -> __m256i {
    assert!(OUT.is_multiple_of(8) && l2.weights.len() >= CHUNKS * 4 * OUT);
    let weights = l2.weights.as_ptr().cast::<__m256i>();
    let initial = words.initial.0.as_ptr().cast::<__m256i>();
    let biases = words.biases.0.as_ptr().cast::<__m256i>();
    move |inputs, k| {
        assert!(k < OUT / 8);
        // SAFETY: cfg が AVX2 を保証する。k < OUT / 8 で、重みは 32 バイト境界の [CHUNKS][OUT][4]、
        // 初期値とバイアスは 64 バイト境界の OUT * 4 バイト。
        unsafe {
            let mut sum = _mm256_load_si256(initial.add(k));
            for (chunk, &input) in inputs.iter().enumerate() {
                let weight = _mm256_load_si256(weights.add(chunk * (OUT / 8) + k));
                sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(input, weight));
            }
            let sum = _mm256_madd_epi16(sum, _mm256_set1_epi16(1));
            _mm256_add_epi32(sum, _mm256_load_si256(biases.add(k)))
        }
    }
}

/// `rows_from_words` と同じ関数を、chunk ごとに i32 へ広げて足す形で返す。どの重みでも使える。
#[inline]
fn rows_widening<const IN: usize, const OUT: usize>(
    l2: &AffineTransform<IN, OUT>,
) -> impl Fn(&Inputs, usize) -> __m256i {
    assert!(OUT.is_multiple_of(8) && l2.weights.len() >= CHUNKS * 4 * OUT);
    let weights = l2.weights.as_ptr().cast::<__m256i>();
    let biases = l2.biases.as_ptr().cast::<__m256i>();
    move |inputs, k| {
        assert!(k < OUT / 8);
        // SAFETY: cfg が AVX2 を保証する。k < OUT / 8 で、重みは 32 バイト境界の [CHUNKS][OUT][4]、
        // バイアスは OUT 個の i32 で、非整列の load を使う。
        unsafe {
            let mut sum = _mm256_loadu_si256(biases.add(k));
            for (chunk, &input) in inputs.iter().enumerate() {
                let weight = _mm256_load_si256(weights.add(chunk * (OUT / 8) + k));
                m256_add_dpbusd_epi32::<false>(&mut sum, input, weight);
            }
            sum
        }
    }
}

/// DenseConcat の生スコア (skip を足す前) を返す。`activations` には 160 個の活性を書く。
#[cfg(ls_dense_concat)]
#[inline]
pub(super) fn propagate_dense_concat<const FC0_OUT: usize, const FC1_OUT: usize>(
    fc0: &[i32; FC0_OUT],
    l2: &AffineTransform<FC1_IN, FC1_OUT>,
    l2_words: Option<&L2Words<FC1_OUT>>,
    output: &AffineTransform<FC2_IN, 1>,
    activations: Option<&mut [u8; FC2_IN]>,
) -> i32 {
    const { assert!(FC1_OUT == 64) };
    // 和の取り方は重みで決まるので、出力ごとではなくここで 1 回だけ分ける。
    if let Some(words) = l2_words {
        finish_dense_concat(fc0, output, activations, rows_from_words(l2, words))
    } else {
        finish_dense_concat(fc0, output, activations, rows_widening(l2))
    }
}

/// `fc1` は、入力と k から 32x64 の出力 8k..8k+8 を返す。
#[cfg(ls_dense_concat)]
#[inline]
fn finish_dense_concat<const FC0_OUT: usize>(
    fc0: &[i32; FC0_OUT],
    output: &AffineTransform<FC2_IN, 1>,
    activations: Option<&mut [u8; FC2_IN]>,
    fc1: impl Fn(&Inputs, usize) -> __m256i,
) -> i32 {
    assert!(output.weights.len() >= FC2_IN);
    let c0 = activate_l1(fc0);
    let inputs = broadcast_chunks(c0);
    // SAFETY: cfg が AVX2 を保証する。重みは 32 バイト境界の FC2_IN バイトで、
    // activations へは非整列の store で FC2_IN バイトを書く。
    unsafe {
        // 32 出力ごとの (二乗, 線形)。
        let half = |k: usize| {
            let (squared0, linear0) = activate(packs_epi32(fc1(&inputs, k), fc1(&inputs, k + 1)));
            let (squared1, linear1) =
                activate(packs_epi32(fc1(&inputs, k + 2), fc1(&inputs, k + 3)));
            let linear = _mm256_max_epi8(packs_epi16(linear0, linear1), _mm256_setzero_si256());
            (restore_order(packs_epi16(squared0, squared1)), restore_order(linear))
        };
        let (squared0, linear0) = half(0);
        let (squared1, linear1) = half(4);
        let concat = [c0, squared0, squared1, linear0, linear1];

        let weights = output.weights.as_ptr().cast::<__m256i>();
        let mut sum = _mm256_setzero_si256();
        for (k, &values) in concat.iter().enumerate() {
            m256_add_dpbusd_epi32::<false>(&mut sum, values, _mm256_load_si256(weights.add(k)));
        }
        if let Some(activations) = activations {
            for (k, &values) in concat.iter().enumerate() {
                _mm256_storeu_si256(activations.as_mut_ptr().cast::<__m256i>().add(k), values);
            }
        }
        output.biases[0].wrapping_add(hsum_i32_avx2(sum))
    }
}

/// `propagate_split_skip` が使える形か。
pub(super) const fn split_skip_supported<const L1_OUT: usize, const OUT: usize>() -> bool {
    L1_OUT == 16 && (OUT == 32 || OUT == 64)
}

/// L1 の出力の先頭 15 個を活性化して L2 と出力層に通し、skip (16 個目) を足す前の値を返す。
#[inline]
pub(super) fn propagate_split_skip<const L1_OUT: usize, const L2_IN: usize, const OUT: usize>(
    l1_out: &[i32; L1_OUT],
    l2: &AffineTransform<L2_IN, OUT>,
    l2_words: Option<&L2Words<OUT>>,
    output: &AffineTransform<OUT, 1>,
) -> i32 {
    assert!(split_skip_supported::<L1_OUT, OUT>());
    let inputs = broadcast_chunks(drop_skip(activate_l1(l1_out)));
    if let Some(words) = l2_words {
        finish_split_skip(&inputs, output, rows_from_words(l2, words))
    } else {
        finish_split_skip(&inputs, output, rows_widening(l2))
    }
}

/// (二乗 16 個、線形 16 個) からそれぞれの 16 個目を除いて詰め、末尾の 2 個を 0 にする。
#[inline]
fn drop_skip(activations: __m256i) -> __m256i {
    // SAFETY: cfg が AVX2 を保証する。
    unsafe {
        let keep = _mm256_srli_si256::<1>(_mm256_set1_epi8(-1));
        let kept = _mm256_and_si256(activations, keep);
        // 線形の先頭は二乗の 16 個目の位置に入り、残りは 1 バイト前にずれる。
        let first_linear = _mm256_slli_si256::<15>(_mm256_permute2x128_si256::<0x81>(kept, kept));
        let shifted = _mm256_blend_epi32::<0xf0>(kept, _mm256_srli_si256::<1>(kept));
        _mm256_or_si256(shifted, first_linear)
    }
}

/// `rows` は、入力と k から L2 の出力 8k..8k+8 を返す。
#[inline]
fn finish_split_skip<const OUT: usize>(
    inputs: &Inputs,
    output: &AffineTransform<OUT, 1>,
    rows: impl Fn(&Inputs, usize) -> __m256i,
) -> i32 {
    assert!(output.weights.len() >= OUT);
    // SAFETY: cfg が AVX2 を保証する。重みは 32 バイト境界の OUT バイト。
    unsafe {
        let weights = output.weights.as_ptr().cast::<__m256i>();
        let mut sum = _mm256_setzero_si256();
        for block in 0..OUT / 32 {
            let linear = |k: usize| {
                let k = block * 4 + k;
                _mm256_srai_epi16(packs_epi32(rows(inputs, k), rows(inputs, k + 1)), 6)
            };
            let bytes = packs_epi16(linear(0), linear(2));
            let values = restore_order(_mm256_max_epi8(bytes, _mm256_setzero_si256()));
            let weight = _mm256_load_si256(weights.add(block));
            m256_add_dpbusd_epi32::<false>(&mut sum, values, weight);
        }
        output.biases[0] + hsum_i32_avx2(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l2_words_accepts_exactly_the_ranges_that_fit_in_i16() {
        let check = |first_lane: [i8; 16], expected: Option<(i16, i32)>| {
            let mut l2 = AffineTransform::<32, 64>::new();
            for (i, &weight) in first_lane.iter().enumerate() {
                l2.weights.make_mut()[i / 2 * 256 + i % 2] = weight;
            }
            l2.biases[0] = 5;
            let actual = l2_words(&l2).map(|w| (w.initial.0[0][0], w.biases.0[0]));
            assert_eq!(actual, expected);
        };
        let weights = |sum: i32| {
            std::array::from_fn(|i| {
                let (each, rest) = (sum.abs() / 16, sum.abs() % 16);
                ((each + i32::from((i as i32) < rest)) * sum.signum()) as i8
            })
        };
        check(weights(258), Some((0, 5)));
        check(weights(-258), Some((0, 5)));
        check(weights(259), Some((-126, 131)));
        check(weights(-259), Some((125, -120)));
        check(weights(516), Some((-32765, 32770)));
        check(weights(-516), Some((32764, -32759)));
        check(weights(517), None);
        check(weights(-517), None);

        let mixed = |positive: [i8; 8], negative: [i8; 8]| {
            std::array::from_fn(|i| if i < 8 { positive[i] } else { negative[i - 8] })
        };
        check(
            mixed([32, 32, 32, 32, 32, 32, 33, 33], [-32, -32, -32, -32, -32, -32, -33, -33]),
            Some((0, 5)),
        );
        check(
            mixed([32, 32, 32, 32, 32, 32, 33, 33], [-32, -32, -32, -32, -32, -33, -33, -33]),
            None,
        );
        check(mixed([40; 8], [-24, -24, -24, -24, -25, -25, -25, -25]), Some((-7873, 7878)));
    }

    #[test]
    fn drop_skip_removes_the_last_of_each_half() {
        let input: [u8; 32] = std::array::from_fn(|i| i as u8 + 1);
        let mut expected = [0; 32];
        expected[..15].copy_from_slice(&input[..15]);
        expected[15..30].copy_from_slice(&input[16..31]);
        let mut actual = [0u8; 32];
        // SAFETY: 32 バイトの配列への非整列の load/store。
        unsafe {
            let dropped = drop_skip(_mm256_loadu_si256(input.as_ptr().cast()));
            _mm256_storeu_si256(actual.as_mut_ptr().cast(), dropped);
        }
        assert_eq!(actual, expected);
    }
}
