//! DenseConcat の L1 より後ろ (活性化 → 32x64 → 活性化 → 160x1) を、途中の値をレジスタに持ったまま計算する。
//!
//! 活性化は i32 を i16 に飽和させてから求める。範囲外の値は 32767 か -32768 になり、二乗の
//! `(x * x) >> 19` は 2047 か 2048、線形の `x >> 6` は 511 か -512 である。どちらも 0..=127 に
//! 切り詰めた値は、元の値の 127 (負の線形は 0) と等しいので、全 i32 で i64 の式と一致する。
//!
//! AVX2 だけの経路で、AVX-512 と他の CPU では層ごとに計算する。

#[cfg(any(
    test,
    not(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        not(target_feature = "avx512f")
    ))
))]
use super::accumulator::Aligned;
use super::layers::AffineTransform;

pub(super) const FC1_IN: usize = 32;
pub(super) const FC2_IN: usize = 160;

#[derive(Clone)]
pub(super) struct Tail<const FC1_OUT: usize> {
    l2: AffineTransform<FC1_IN, FC1_OUT>,
    output: AffineTransform<FC2_IN, 1>,
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        not(target_feature = "avx512f")
    ))]
    l2_words: Option<avx2::L2Words<FC1_OUT>>,
}

impl<const FC1_OUT: usize> Tail<FC1_OUT> {
    pub(super) fn new(
        l2: AffineTransform<FC1_IN, FC1_OUT>,
        output: AffineTransform<FC2_IN, 1>,
    ) -> Self {
        Self {
            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "avx2",
                not(target_feature = "avx512f")
            ))]
            l2_words: avx2::l2_words(&l2),
            l2,
            output,
        }
    }

    /// skip を足す前の生スコアを返す。`activations` には 160x1 の入力を書く。
    #[inline]
    pub(super) fn propagate<const FC0_OUT: usize>(
        &self,
        fc0: &[i32; FC0_OUT],
        activations: Option<&mut [u8; FC2_IN]>,
    ) -> i32 {
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512f")
        ))]
        return avx2::propagate(fc0, &self.l2, self.l2_words.as_ref(), &self.output, activations);
        #[cfg(not(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512f")
        )))]
        self.propagate_generic(fc0, activations)
    }

    #[cfg(any(
        test,
        not(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512f")
        ))
    ))]
    fn propagate_generic<const FC0_OUT: usize>(
        &self,
        fc0: &[i32; FC0_OUT],
        activations: Option<&mut [u8; FC2_IN]>,
    ) -> i32 {
        let mut concat = Aligned([0u8; FC2_IN]);
        let (c0, c1) = concat.0.split_at_mut(FC1_IN);
        pair_activations(fc0, c0);

        let mut fc1 = [0; FC1_OUT];
        self.l2.propagate_7bit(c0, &mut fc1);
        pair_activations(&fc1, c1);

        let mut fc2 = [0];
        self.output.propagate_7bit(&concat.0, &mut fc2);
        if let Some(activations) = activations {
            *activations = concat.0;
        }
        fc2[0]
    }
}

#[cfg(any(
    test,
    not(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        not(target_feature = "avx512f")
    ))
))]
#[inline]
fn pair_activations(input: &[i32], output: &mut [u8]) {
    let (squared, clipped) = output.split_at_mut(input.len());
    for ((squared, clipped), &value) in squared.iter_mut().zip(clipped).zip(input) {
        // 絶対値が 46340 を超えると、i32 では二乗がオーバーフローする。
        let wide = i64::from(value);
        *squared = ((wide * wide) >> 19).clamp(0, 127) as u8;
        *clipped = (value >> 6).clamp(0, 127) as u8;
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
mod avx2 {
    use super::{FC1_IN, FC2_IN};
    use crate::nnue::accumulator::Aligned;
    use crate::nnue::layers::{AffineTransform, hsum_i32_avx2, m256_add_dpbusd_epi32};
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

    /// fc0 の活性 (二乗 16 個、線形 16 個)。
    #[inline]
    fn activate_fc0<const FC0_OUT: usize>(fc0: &[i32; FC0_OUT]) -> __m256i {
        const { assert!(FC0_OUT == 16 && FC1_IN == 2 * FC0_OUT) };
        // SAFETY: cfg が AVX2 を保証する。fc0 は 16 個の i32 で、非整列の load を使う。
        unsafe {
            let input = fc0.as_ptr().cast::<__m256i>();
            let words = packs_epi32(_mm256_loadu_si256(input), _mm256_loadu_si256(input.add(1)));
            let (squared, linear) = activate(words);
            let bytes = _mm256_max_epi8(packs_epi16(squared, linear), _mm256_setzero_si256());
            _mm256_permutevar8x32_epi32(bytes, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7))
        }
    }

    const CHUNKS: usize = FC1_IN / 4;

    /// 32x64 の 8 chunk 分の `maddubs` を、i16 のまま全部足すための初期値とバイアス。
    ///
    /// i16 の加算は 2^16 を法とするので、途中の桁あふれは結果に影響しない。最後の和の取り得る範囲の
    /// 幅が 65535 以下なら、範囲が i16 に収まるだけずらした値を初期値に入れ、i32 のバイアスで戻す。
    #[derive(Clone)]
    pub(super) struct L2Words<const OUT: usize> {
        initial: Aligned<[[i16; 2]; OUT]>,
        biases: Aligned<[i32; OUT]>,
    }

    /// 1 要素でも和の幅が i16 を超えるなら `None`。
    pub(super) fn l2_words<const OUT: usize>(
        l2: &AffineTransform<FC1_IN, OUT>,
    ) -> Option<L2Words<OUT>> {
        let mut words = L2Words {
            initial: Aligned([[0; 2]; OUT]),
            biases: Aligned(l2.biases),
        };
        for (output, (initial, bias)) in
            words.initial.0.iter_mut().zip(&mut words.biases.0).enumerate()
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

    /// 生スコア (skip を足す前) を返す。`activations` には 160 個の活性を書く。
    #[inline]
    pub(super) fn propagate<const FC0_OUT: usize, const FC1_OUT: usize>(
        fc0: &[i32; FC0_OUT],
        l2: &AffineTransform<FC1_IN, FC1_OUT>,
        l2_words: Option<&L2Words<FC1_OUT>>,
        output: &AffineTransform<FC2_IN, 1>,
        activations: Option<&mut [u8; FC2_IN]>,
    ) -> i32 {
        const { assert!(FC1_OUT == 64) };
        assert!(l2.weights.len() >= FC1_IN * FC1_OUT && output.weights.len() >= FC2_IN);
        let weights = l2.weights.as_ptr().cast::<__m256i>();
        // 和の取り方は重みで決まるので、出力ごとではなくここで 1 回だけ分ける。
        if let Some(words) = l2_words {
            finish(fc0, output, activations, |inputs, k| {
                // SAFETY: cfg が AVX2 を保証する。k < FC1_OUT / 8 で、重みは 32 バイト境界の
                // [CHUNKS][FC1_OUT][4]、初期値とバイアスは 64 バイト境界の FC1_OUT * 4 バイト。
                unsafe {
                    let initial = words.initial.0.as_ptr().cast::<__m256i>();
                    let biases = words.biases.0.as_ptr().cast::<__m256i>();
                    let mut sum = _mm256_load_si256(initial.add(k));
                    for (chunk, &input) in inputs.iter().enumerate() {
                        let weight = _mm256_load_si256(weights.add(chunk * (FC1_OUT / 8) + k));
                        sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(input, weight));
                    }
                    let sum = _mm256_madd_epi16(sum, _mm256_set1_epi16(1));
                    _mm256_add_epi32(sum, _mm256_load_si256(biases.add(k)))
                }
            })
        } else {
            finish(fc0, output, activations, |inputs, k| {
                // SAFETY: 上の経路と同じ。バイアスは非整列の load で読む。
                unsafe {
                    let mut sum = _mm256_loadu_si256(l2.biases.as_ptr().cast::<__m256i>().add(k));
                    for (chunk, &input) in inputs.iter().enumerate() {
                        let weight = _mm256_load_si256(weights.add(chunk * (FC1_OUT / 8) + k));
                        m256_add_dpbusd_epi32::<false>(&mut sum, input, weight);
                    }
                    sum
                }
            })
        }
    }

    /// `fc1` は、各 chunk を全要素に広げた入力と k から、32x64 の出力 8k..8k+8 を返す。
    #[inline]
    fn finish<const FC0_OUT: usize>(
        fc0: &[i32; FC0_OUT],
        output: &AffineTransform<FC2_IN, 1>,
        activations: Option<&mut [u8; FC2_IN]>,
        fc1: impl Fn(&[__m256i; CHUNKS], usize) -> __m256i,
    ) -> i32 {
        let c0 = activate_fc0(fc0);
        // SAFETY: cfg が AVX2 を保証する。重みは 32 バイト境界の FC2_IN バイト (propagate で検証済み) で、
        // activations へは非整列の store で FC2_IN バイトを書く。
        unsafe {
            let inputs: [__m256i; CHUNKS] = std::array::from_fn(|chunk| {
                _mm256_permutevar8x32_epi32(c0, _mm256_set1_epi32(chunk as i32))
            });
            // 32 出力ごとの (二乗, 線形)。
            let half = |k: usize| {
                let (squared0, linear0) =
                    activate(packs_epi32(fc1(&inputs, k), fc1(&inputs, k + 1)));
                let (squared1, linear1) =
                    activate(packs_epi32(fc1(&inputs, k + 2), fc1(&inputs, k + 3)));
                let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
                let linear = _mm256_max_epi8(packs_epi16(linear0, linear1), _mm256_setzero_si256());
                (
                    _mm256_permutevar8x32_epi32(packs_epi16(squared0, squared1), order),
                    _mm256_permutevar8x32_epi32(linear, order),
                )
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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn l2_words_accepts_exactly_the_ranges_that_fit_in_i16() {
            let check = |first_lane: [i8; 16], expected: Option<(i16, i32)>| {
                let mut l2 = AffineTransform::<FC1_IN, 64>::new();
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
    }
}

#[cfg(all(
    test,
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};
    use rand_xoshiro::Xoshiro256PlusPlus;

    fn check(fc0: &[i32; 16], tail: &Tail<64>) {
        let mut expected = [0; FC2_IN];
        let score = tail.propagate_generic(fc0, Some(&mut expected));
        let mut actual = [0; FC2_IN];
        let actual_score = tail.propagate(fc0, Some(&mut actual));
        assert_eq!(actual, expected, "{fc0:?}");
        assert_eq!(actual_score, score, "{fc0:?}");
        assert_eq!(tail.propagate(fc0, None), score, "{fc0:?}");
    }

    /// 32x64 の重みを 0 にし、バイアスをそのまま 2 段目の活性の入力にして、両方の段を調べる。
    #[test]
    fn tail_activations_match_i64_formula_over_i32_range() {
        let l2 = AffineTransform::<FC1_IN, 64>::new();
        let mut output = AffineTransform::<FC2_IN, 1>::new();
        for (i, weight) in output.weights.make_mut().iter_mut().enumerate() {
            *weight = (i as i32 * 37 % 256 - 128) as i8;
        }
        let mut tail = Tail::new(l2, output);
        // 出力が変わる点 (二乗は sqrt(k << 19)、線形は k << 6)、i16 と i32 の端、2 の冪の前後。
        let mut points = vec![0, i32::MIN, i32::MAX, 46_340, -46_340, 1 << 16, -(1 << 16)];
        points.extend((0..=130).map(|k| k << 6));
        points.extend((0..=130).map(|k| f64::from(k << 19).sqrt() as i32));
        points.extend((0..31).map(|k| 1 << k));
        let mut values: Vec<i32> = points
            .iter()
            .flat_map(|&p| {
                (-2..=2).flat_map(move |d| [p.wrapping_add(d), p.wrapping_neg().wrapping_add(d)])
            })
            .chain(-70_000..70_000)
            .chain((i32::MIN..=i32::MAX).step_by(9_973))
            .collect();
        values.resize(values.len().next_multiple_of(64), 0);
        for values in values.as_chunks::<64>().0 {
            tail.l2.biases = *values;
            tail = Tail::new(tail.l2, tail.output);
            for fc0 in values.as_chunks::<16>().0 {
                check(fc0, &tail);
            }
        }
    }

    /// 正の和だけ、負の和だけなら i16 をずらして表せるが、両方を取り得るので幅が収まらない重み。
    #[test]
    fn tail_matches_generic_when_only_the_combined_range_is_too_wide() {
        let mut l2 = AffineTransform::<FC1_IN, 64>::new();
        for (i, weight) in l2.weights.make_mut().iter_mut().enumerate() {
            *weight = if i < FC1_IN * 64 / 2 { 50 } else { -50 };
        }
        let mut output = AffineTransform::<FC2_IN, 1>::new();
        output.weights.make_mut().fill(1);
        let tail = Tail::new(l2, output);
        assert!(tail.l2_words.is_none());
        // 二乗の側だけ、両方、線形の一部だけが 127 になる入力。
        check(&[-20_000; 16], &tail);
        check(&[20_000; 16], &tail);
        check(&std::array::from_fn(|i| if i < 8 { 8_128 } else { 0 }), &tail);
    }

    #[test]
    fn tail_matches_generic_for_small_large_and_extreme_weights() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x7a11);
        // 重みの絶対値の上限。32 までは和が必ず i16 の幅に収まり、127 の一様乱数はまず収まらない。
        for limit in [32, 48, 127, 128] {
            for round in 0..16 {
                let mut l2 = AffineTransform::<FC1_IN, 64>::new();
                let mut output = AffineTransform::<FC2_IN, 1>::new();
                // 乱数以外の 2 つは、1 要素に入る 16 個の重みの符号を揃えて和を端に寄せる。
                let mut weight = |i: usize| match (limit, round) {
                    (128, _) => [i8::MIN, i8::MAX][(i / 2 + round) % 2],
                    (_, 0..4) => {
                        if (i / 2 + round) % 2 == 0 {
                            limit as i8
                        } else {
                            -limit as i8
                        }
                    }
                    _ => rng.random_range(-limit..=limit) as i8,
                };
                for (i, value) in l2.weights.make_mut().iter_mut().enumerate() {
                    *value = weight(i);
                }
                for (i, value) in output.weights.make_mut().iter_mut().enumerate() {
                    *value = weight(i);
                }
                for bias in l2.biases.iter_mut().chain(&mut output.biases) {
                    *bias = rng.random_range(-20_000..20_000);
                }
                let tail = Tail::new(l2, output);
                if limit != 48 {
                    assert_eq!(tail.l2_words.is_some(), limit == 32);
                }
                for sample in 0..64 {
                    let range = [100, 3_000, 10_000, 100_000][sample % 4];
                    let fc0 = if sample == 0 {
                        [i32::MAX; 16]
                    } else {
                        std::array::from_fn(|_| rng.random_range(-range..=range))
                    };
                    check(&fc0, &tail);
                }
            }
        }
    }
}
