//! LayerStacks の FT 出力変換と L1（出力16）を融合する AVX-512・AVX2 カーネルと、L1 だけの AVX2 カーネル。

/// 入力は 127 以下なので、i16 の 1 要素に足し込む重みの正の和・負の和がともにこの値以下なら飽和しない
/// (127 * 258 = 32766)。
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
const MAX_SIDE_SUM: i32 = 258;

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512bw",
    any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
))]
pub(super) mod avx512 {
    use super::super::accumulator::AlignedBox;
    use super::super::layers::AffineTransform;
    use std::arch::x86_64::*;

    /// reorder だけが構築する、64B 境界の [INPUT / 64][4][4][64] 融合用重み。
    /// 内部バッファの長さ・配置は構築後に変更しない。
    #[derive(Clone)]
    pub(crate) struct FusedWeights<const INPUT: usize>(AlignedBox<i8>);

    // 非 VNNI の融合は、性能を確認した通常 LayerStacks に限る。
    pub(crate) const fn supported<const INPUT: usize, const OUTPUT: usize, const L2: usize>() -> bool
    {
        OUTPUT == 16
            && if cfg!(target_feature = "avx512vnni") {
                #[cfg(ls_dense_concat)]
                if L2 == 64 && super::super::dense_concat::is_supported_ft(INPUT) {
                    return true;
                }
                (INPUT == 1024 && L2 == 64) || matches!(INPUT, 1536 | 2304 | 3072)
            } else {
                !cfg!(any(feature = "nnue-threat", feature = "nnue-psqt")) && matches!(INPUT, 1536)
            }
    }
    pub(crate) fn reorder<const INPUT: usize, const OUTPUT: usize, const L2: usize>(
        l1: &AffineTransform<INPUT, OUTPUT>,
    ) -> Option<FusedWeights<INPUT>> {
        if !supported::<INPUT, OUTPUT, L2>() {
            return None;
        }
        let mut weights = AlignedBox::new_zeroed(INPUT * OUTPUT);
        // packus の lane L / dword j を、出力 4g+d の重みへ対応付ける。
        for k in 0..INPUT / 64 {
            for g in 0..4 {
                for j in 0..4 {
                    for lane in 0..4 {
                        let chunk = 16 * k + 2 * lane + (j & 1) + 8 * (j >> 1);
                        for d in 0..4 {
                            for byte in 0..4 {
                                weights[((k * 4 + g) * 4 + j) * 64 + lane * 16 + d * 4 + byte] =
                                    l1.weights[chunk * 64 + (4 * g + d) * 4 + byte];
                            }
                        }
                    }
                }
            }
        }
        Some(FusedWeights(weights))
    }

    #[inline]
    pub(crate) fn propagate_l1<
        const INPUT: usize,
        const OUTPUT: usize,
        const QA: i16,
        const SHIFT: i32,
    >(
        us: &[i16; INPUT],
        them: &[i16; INPUT],
        l1: &AffineTransform<INPUT, OUTPUT>,
        weights: &FusedWeights<INPUT>,
    ) -> [i32; OUTPUT] {
        #[cfg(all(target_feature = "avx512vnni", not(ls_dense_concat_large)))]
        let output =
            if INPUT == 3072 || (INPUT == 2304 && cfg!(feature = "layerstacks-2304-sparse-l1")) {
                sparse_index_only::<INPUT, OUTPUT, QA, SHIFT>(us, them, &l1.weights[..], &l1.biases)
            } else {
                fused::<INPUT, OUTPUT, QA, SHIFT>(us, them, weights, &l1.biases)
            };
        #[cfg(any(not(target_feature = "avx512vnni"), ls_dense_concat_large))]
        let output = fused::<INPUT, OUTPUT, QA, SHIFT>(us, them, weights, &l1.biases);
        output
    }

    /// 正常終了と unwind のどちらでも、編集した L1 から融合用重みを再構築する。
    pub(crate) fn edit_l1<const INPUT: usize, const OUTPUT: usize, const L2: usize>(
        l1: &mut AffineTransform<INPUT, OUTPUT>,
        weights: &mut Option<FusedWeights<INPUT>>,
        edit: impl FnOnce(&mut AffineTransform<INPUT, OUTPUT>),
    ) {
        struct Rebuild<'a, const INPUT: usize, const OUTPUT: usize, const L2: usize> {
            l1: &'a mut AffineTransform<INPUT, OUTPUT>,
            weights: &'a mut Option<FusedWeights<INPUT>>,
        }
        impl<const INPUT: usize, const OUTPUT: usize, const L2: usize> Drop
            for Rebuild<'_, INPUT, OUTPUT, L2>
        {
            fn drop(&mut self) {
                *self.weights = reorder::<INPUT, OUTPUT, L2>(self.l1);
            }
        }
        let guard = Rebuild::<INPUT, OUTPUT, L2> { l1, weights };
        edit(guard.l1);
    }

    /// # Safety
    /// acc は N 個の i16 を指し、THREAT のとき threat は 2*threat_half 個を指す。
    /// offset は64の倍数で offset+64 <= N/2、THREAT 時は offset+64 <= threat_half。
    #[inline]
    #[target_feature(enable = "avx512f,avx512bw")]
    unsafe fn pack64_impl<const N: usize, const THREAT: bool, const QA: i16, const SHIFT: i32>(
        acc: *const i16,
        threat: *const i16,
        offset: usize,
        threat_half: usize,
    ) -> __m512i {
        // SAFETY: 駒 FT は offset..offset+64 と N/2 先、Threat は同範囲と threat_half 先が有効。
        // THREAT=false では threat を読まない。unaligned load を使う。
        // clamp 後の積は u16 に収まり、論理右シフト後は 0..=127。
        unsafe {
            let zero = _mm512_setzero_si512();
            let max = _mm512_set1_epi16(QA);
            let load = |index: usize| {
                let x = _mm512_loadu_si512(acc.add(index).cast());
                if THREAT {
                    _mm512_add_epi16(
                        x,
                        _mm512_loadu_si512(
                            threat
                                .add(index % (N / 2) + usize::from(index >= N / 2) * threat_half)
                                .cast(),
                        ),
                    )
                } else {
                    x
                }
            };
            let a0 = _mm512_min_epi16(_mm512_max_epi16(load(offset), zero), max);
            let a1 = _mm512_min_epi16(_mm512_max_epi16(load(offset + 32), zero), max);
            let b0 = _mm512_min_epi16(_mm512_max_epi16(load(offset + N / 2), zero), max);
            let b1 = _mm512_min_epi16(_mm512_max_epi16(load(offset + N / 2 + 32), zero), max);
            let prod0 = _mm512_mullo_epi16(a0, b0);
            let prod1 = _mm512_mullo_epi16(a1, b1);
            let (p0, p1) = match SHIFT {
                7 => (_mm512_srli_epi16::<7>(prod0), _mm512_srli_epi16::<7>(prod1)),
                9 => (_mm512_srli_epi16::<9>(prod0), _mm512_srli_epi16::<9>(prod1)),
                _ => unreachable!(),
            };
            _mm512_packus_epi16(p0, p1)
        }
    }

    #[inline]
    unsafe fn pack64<const N: usize, const THREAT: bool, const QA: i16, const SHIFT: i32>(
        acc: *const i16,
        threat: *const i16,
        offset: usize,
    ) -> __m512i {
        // SAFETY: 呼び出し側が N 要素と64要素ブロックの範囲を保証する。
        unsafe { pack64_impl::<N, THREAT, QA, SHIFT>(acc, threat, offset, N / 2) }
    }

    #[inline]
    unsafe fn pack64_partial<const N: usize, const QA: i16, const SHIFT: i32>(
        acc: *const i16,
        threat: *const i16,
        offset: usize,
        threat_half: usize,
    ) -> __m512i {
        // SAFETY: 呼び出し側が両半分に64要素の読み取り範囲を保証する。
        unsafe { pack64_impl::<N, true, QA, SHIFT>(acc, threat, offset, threat_half) }
    }

    // register を固定し、重みロードの load-op 化と spill を避ける。
    #[cfg(target_feature = "avx512vnni")]
    #[inline]
    fn dpbusd_register(mut sum: __m512i, input: __m512i, weight: __m512i) -> __m512i {
        // SAFETY: モジュールの cfg が AVX512VNNI を保証する。すべて512bit registerで、
        // unsigned input × signed weight の非飽和加算だけを行う。メモリ・flagsには触れない。
        unsafe {
            std::arch::asm!(
                "vpdpbusd {sum}, {input}, {weight}",
                sum = inout(zmm_reg) sum,
                input = in(zmm_reg) input,
                weight = in(zmm_reg) weight,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        sum
    }

    #[cfg(not(target_feature = "avx512vnni"))]
    #[inline]
    fn dpbusd_register(sum: __m512i, input: __m512i, weight: __m512i) -> __m512i {
        // SAFETY: cfg が AVX-512F/BW を保証する。input は 0..=127 なので
        // 隣接2項の積和は i16 の範囲に収まり、飽和しない。
        unsafe {
            let pairs = _mm512_maddubs_epi16(input, weight);
            let products = _mm512_madd_epi16(pairs, _mm512_set1_epi16(1));
            _mm512_add_epi32(sum, products)
        }
    }

    #[cfg(all(target_feature = "avx512vnni", any(test, not(ls_dense_concat_large))))]
    pub(crate) fn sparse_index_only<
        const N: usize,
        const OUT: usize,
        const QA: i16,
        const SHIFT: i32,
    >(
        us: &[i16; N],
        them: &[i16; N],
        weights: &[i8],
        biases: &[i32; OUT],
    ) -> [i32; OUT] {
        use std::mem::MaybeUninit;
        assert!(matches!(N, 2304 | 3072));
        assert_eq!(OUT, 16);
        assert!(weights.len() >= N * OUT);
        let mut values = [MaybeUninit::<u32>::uninit(); 768];
        let mut indices = [MaybeUninit::<u16>::uninit(); 768 + 16];
        let mut count = 0usize;
        let mut output = [0; OUT];
        // SAFETY: N は 2304 または 3072。pack64 の参照範囲は両視点の配列内。
        // 各 block は values の 16 要素を初期化し、indices は圧縮結果を最大 16 個ずつ書く。
        // count <= N/4、配列末尾には 16 要素の余白がある。積和では初期化済み index と
        // 対応する values、長さ N*16 の重み行だけを読み、16 要素の output に書く。
        // AVX-512 の L1 重みは [chunk][出力][4 byte] なので、各 chunk は連続 64 byte。
        unsafe {
            let permutation =
                _mm512_setr_epi32(0, 1, 4, 5, 8, 9, 12, 13, 2, 3, 6, 7, 10, 11, 14, 15);
            let lane_indices =
                _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
            for (acc, base) in [(us, 0), (them, N / 128)] {
                for block in 0..N / 128 {
                    let block_index = base + block;
                    let x = pack64::<N, false, QA, SHIFT>(acc.as_ptr(), acc.as_ptr(), block * 64);
                    let x = _mm512_permutexvar_epi32(permutation, x);
                    _mm512_storeu_si512(values.as_mut_ptr().add(block_index * 16).cast(), x);
                    let mask = _mm512_test_epi32_mask(x, x);
                    let offsets = _mm512_add_epi32(
                        lane_indices,
                        _mm512_set1_epi32((block_index * 16) as i32),
                    );
                    let packed = _mm512_maskz_compress_epi32(mask, offsets);
                    _mm256_storeu_si256(
                        indices.as_mut_ptr().add(count).cast(),
                        _mm512_cvtepi32_epi16(packed),
                    );
                    count += mask.count_ones() as usize;
                }
            }
            let mut sums = [_mm512_setzero_si512(); 4];
            let row = |i: usize| {
                let index = *indices.get_unchecked(i).assume_init_ref() as usize;
                let input =
                    _mm512_set1_epi32(*values.get_unchecked(index).assume_init_ref() as i32);
                let weight = _mm512_loadu_si512(weights.as_ptr().add(index * 64).cast());
                (input, weight)
            };
            let mut i = 0;
            while i + 4 <= count {
                for (k, sum) in sums.iter_mut().enumerate() {
                    let (input, weight) = row(i + k);
                    *sum = _mm512_dpbusd_epi32(*sum, input, weight);
                }
                i += 4;
            }
            while i < count {
                let (input, weight) = row(i);
                sums[0] = _mm512_dpbusd_epi32(sums[0], input, weight);
                i += 1;
            }
            let sum = _mm512_add_epi32(
                _mm512_add_epi32(sums[0], sums[1]),
                _mm512_add_epi32(sums[2], sums[3]),
            );
            let bias = _mm512_loadu_si512(biases.as_ptr().cast());
            _mm512_storeu_si512(output.as_mut_ptr().cast(), _mm512_add_epi32(sum, bias));
        }
        output
    }

    #[inline]
    pub(crate) fn fused<const N: usize, const OUT: usize, const QA: i16, const SHIFT: i32>(
        us: &[i16; N],
        them: &[i16; N],
        weights: &FusedWeights<N>,
        biases: &[i32; OUT],
    ) -> [i32; OUT] {
        fused_impl::<N, OUT, false, QA, SHIFT>(us, them, us, them, weights, biases)
    }

    #[cfg(feature = "nnue-threat")]
    #[inline]
    pub(crate) fn fused_with_threat<
        const N: usize,
        const OUT: usize,
        const QA: i16,
        const SHIFT: i32,
    >(
        us: &[i16; N],
        them: &[i16; N],
        us_threat: &[i16],
        them_threat: &[i16],
        weights: &FusedWeights<N>,
        biases: &[i32; OUT],
    ) -> [i32; OUT] {
        assert_eq!(us_threat.len(), them_threat.len());
        assert!(us_threat.len() <= N && us_threat.len().is_multiple_of(128));
        fused_impl::<N, OUT, true, QA, SHIFT>(us, them, us_threat, them_threat, weights, biases)
    }

    #[inline]
    fn fused_impl<
        const N: usize,
        const OUT: usize,
        const THREAT: bool,
        const QA: i16,
        const SHIFT: i32,
    >(
        us: &[i16; N],
        them: &[i16; N],
        us_threat: &[i16],
        them_threat: &[i16],
        weights: &FusedWeights<N>,
        biases: &[i32; OUT],
    ) -> [i32; OUT] {
        assert!(N != 0 && N.is_multiple_of(128));
        assert_eq!(OUT, 16);
        let mut output = [0; OUT];
        // SAFETY: cfg が命令セットを保証する。入力・重み・出力の寸法は確認済み。
        // FusedWeights は reorder の [N / 64][4][4][64] 配置と64B境界を保証する。
        // pack64 は各視点の範囲内だけを読み、store は4出力ずつ行う。
        unsafe {
            const CHAINS: usize = if cfg!(target_feature = "avx512vnni") {
                4
            } else {
                2
            };
            let mut sums = [[_mm512_setzero_si512(); CHAINS]; 4];
            for (acc, threat, base) in [(us, us_threat, 0), (them, them_threat, N / 128)] {
                for block in 0..N / 128 {
                    let x = if THREAT && block * 64 < threat.len() / 2 {
                        pack64_partial::<N, QA, SHIFT>(
                            acc.as_ptr(),
                            threat.as_ptr(),
                            block * 64,
                            threat.len() / 2,
                        )
                    } else {
                        pack64::<N, false, QA, SHIFT>(acc.as_ptr(), acc.as_ptr(), block * 64)
                    };
                    let broadcasts = [
                        _mm512_shuffle_epi32::<0x00>(x),
                        _mm512_shuffle_epi32::<0x55>(x),
                        _mm512_shuffle_epi32::<0xaa>(x),
                        _mm512_shuffle_epi32::<0xff>(x),
                    ];
                    let w = weights.0.as_ptr().add((base + block) * 1024).cast::<__m512i>();
                    for (g, group) in sums.iter_mut().enumerate() {
                        for j in 0..4 {
                            let sum = &mut group[j % CHAINS];
                            *sum = dpbusd_register(
                                *sum,
                                broadcasts[j],
                                _mm512_load_si512(w.add(g * 4 + j)),
                            );
                        }
                    }
                }
            }
            for (g, group) in sums.iter().enumerate() {
                #[cfg(target_feature = "avx512vnni")]
                let sum = _mm512_add_epi32(
                    _mm512_add_epi32(group[0], group[1]),
                    _mm512_add_epi32(group[2], group[3]),
                );
                #[cfg(not(target_feature = "avx512vnni"))]
                let sum = _mm512_add_epi32(group[0], group[1]);
                let halves = _mm256_add_epi32(
                    _mm512_castsi512_si256(sum),
                    _mm512_extracti64x4_epi64::<1>(sum),
                );
                let lanes = _mm_add_epi32(
                    _mm256_castsi256_si128(halves),
                    _mm256_extracti128_si256::<1>(halves),
                );
                let bias = _mm_loadu_si128(biases.as_ptr().add(g * 4).cast());
                _mm_storeu_si128(output.as_mut_ptr().add(g * 4).cast(), _mm_add_epi32(lanes, bias));
            }
        }
        output
    }
}

/// LayerStacks の L1（出力16）を、`maddubs` の結果を i16 のまま足し合わせて計算する AVX2 カーネル。
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
pub(super) mod avx2 {
    use super::super::layers::AffineTransform;
    use super::MAX_SIDE_SUM;
    use std::arch::x86_64::*;

    /// 1 ブロックの入力 chunk（4 バイト）の数。
    const BLOCK_CHUNKS: usize = 8;

    /// 入力 32 バイトのブロックごとに、ブロック内の `maddubs` の結果を i16 のまま全部足してよいか。
    /// `safe_blocks` だけが構築し、長さは INPUT / 32。
    #[derive(Clone)]
    pub(crate) struct SafeBlocks(Box<[bool]>);

    pub(crate) const fn supported<const INPUT: usize, const OUTPUT: usize>() -> bool {
        OUTPUT == 16 && INPUT.is_multiple_of(32)
    }

    /// 重みからブロックごとの可否を求める。
    pub(crate) fn safe_blocks<const INPUT: usize, const OUTPUT: usize>(
        l1: &AffineTransform<INPUT, OUTPUT>,
    ) -> Option<SafeBlocks> {
        // 重みが短い L1 は、積和の側の長さの検証で止める。
        if !supported::<INPUT, OUTPUT>() || l1.weights.len() < INPUT * OUTPUT {
            return None;
        }
        let safe = l1.weights[..INPUT * OUTPUT]
            .chunks_exact(BLOCK_CHUNKS * OUTPUT * 4)
            .map(|block| {
                (0..OUTPUT * 2).all(|lane| {
                    let (plus, minus) = block
                        .chunks_exact(OUTPUT * 4)
                        .flat_map(|column| &column[lane * 2..lane * 2 + 2])
                        .fold((0, 0), |(plus, minus), &weight| {
                            let weight = i32::from(weight);
                            (plus + weight.max(0), minus + (-weight).max(0))
                        });
                    plus <= MAX_SIDE_SUM && minus <= MAX_SIDE_SUM
                })
            })
            .collect();
        Some(SafeBlocks(safe))
    }

    /// 入力が `[0, 127]` に収まる L1 の順伝播。`AffineTransform::propagate_7bit` と同じ値を返す。
    #[inline]
    pub(crate) fn propagate_l1<const INPUT: usize, const OUTPUT: usize>(
        input: &[u8; INPUT],
        l1: &AffineTransform<INPUT, OUTPUT>,
        safe: &SafeBlocks,
    ) -> [i32; OUTPUT] {
        assert!(supported::<INPUT, OUTPUT>());
        debug_assert!(input.iter().all(|&x| x <= 127));
        assert!(l1.weights.len() >= INPUT * OUTPUT);
        assert_eq!(safe.0.len(), INPUT / 32);
        let mut output = [0i32; OUTPUT];
        // SAFETY: cfg が AVX2 を保証する。ブロックは INPUT / 32 個で、各ブロックは入力 32 バイトと
        // 重み 8 chunk × 64 バイト (OUTPUT=16) を読む。重みは 64 バイト整列で長さは上で検証済み。
        // bias と出力は 16 個の i32 で、非整列の load/store を使う。
        // 可のブロックでは、どの i16 要素も全 chunk を足して飽和しない (部分和も同じ範囲に収まる)。
        unsafe {
            let ones = _mm256_set1_epi16(1);
            let bias = l1.biases.as_ptr().cast::<__m256i>();
            let mut acc0 = _mm256_loadu_si256(bias);
            let mut acc1 = _mm256_loadu_si256(bias.add(1));
            let input32 = input.as_ptr().cast::<i32>();
            let weights = l1.weights.as_ptr().cast::<__m256i>();
            for (block, &safe) in safe.0.iter().enumerate() {
                let chunk = block * BLOCK_CHUNKS;
                let product = |index: usize, half: usize| {
                    let x = _mm256_set1_epi32(input32.add(chunk + index).read_unaligned());
                    _mm256_maddubs_epi16(
                        x,
                        _mm256_load_si256(weights.add((chunk + index) * 2 + half)),
                    )
                };
                if safe {
                    // 依存の鎖を短くするため、2 chunk ずつ足してから木の形にまとめる。
                    let sum = |half: usize| {
                        let a = _mm256_add_epi16(product(0, half), product(1, half));
                        let b = _mm256_add_epi16(product(2, half), product(3, half));
                        let c = _mm256_add_epi16(product(4, half), product(5, half));
                        let d = _mm256_add_epi16(product(6, half), product(7, half));
                        _mm256_add_epi16(_mm256_add_epi16(a, b), _mm256_add_epi16(c, d))
                    };
                    acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(sum(0), ones));
                    acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(sum(1), ones));
                } else {
                    for index in 0..BLOCK_CHUNKS {
                        acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(product(index, 0), ones));
                        acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(product(index, 1), ones));
                    }
                }
            }
            let out = output.as_mut_ptr().cast::<__m256i>();
            _mm256_storeu_si256(out, acc0);
            _mm256_storeu_si256(out.add(1), acc1);
        }
        output
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use rand::{RngCore, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        fn check<const INPUT: usize>(
            weight: impl Fn(&mut Xoshiro256PlusPlus, usize) -> i8,
            expected_safe: Option<bool>,
        ) {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x11_5e6);
            let mut l1 = AffineTransform::<INPUT, 16>::new();
            for (index, value) in l1.weights.make_mut().iter_mut().enumerate() {
                *value = weight(&mut rng, index);
            }
            for bias in &mut l1.biases {
                *bias = rng.next_u32() as i32 >> 8;
            }
            let safe = safe_blocks(&l1).unwrap();
            if let Some(expected) = expected_safe {
                assert!(safe.0.iter().all(|&block| block == expected));
            } else {
                assert!(safe.0.contains(&true) && safe.0.contains(&false));
            }
            for pattern in 0..4 {
                let mut input = [0u8; INPUT];
                for value in &mut input {
                    *value = match pattern {
                        0 => 127,
                        1 => (rng.next_u32() % 128) as u8,
                        2 if rng.next_u32().is_multiple_of(3) => 127,
                        _ => 0,
                    };
                }
                let mut expected = [0i32; 16];
                l1.propagate_7bit(&input, &mut expected);
                assert_eq!(propagate_l1(&input, &l1, &safe), expected);
            }
        }

        #[test]
        fn matches_dense_propagate_for_safe_and_unsafe_blocks() {
            check::<2304>(|rng, _| (rng.next_u32() % 9) as i8 - 4, Some(true));
            check::<1024>(|rng, _| rng.next_u32() as i8, Some(false));
            // 1 要素に入る 16 個の重みの和がちょうど上限 (258) のブロックは可、1 超えると不可。
            check::<64>(|_, index| if index % 512 < 2 { 17 } else { 16 }, Some(true));
            check::<64>(|_, index| if index % 512 < 2 { -17 } else { -16 }, Some(true));
            check::<64>(|_, index| if index == 0 { 19 } else { 16 }, None);
            check::<64>(|_, index| if index == 0 { -19 } else { -16 }, None);
            check::<1536>(
                |rng, index| {
                    if index / 512 % 3 == 0 {
                        rng.next_u32() as i8
                    } else {
                        3
                    }
                },
                None,
            );
        }
    }
}

/// DenseConcat の FT 出力変換と L1（出力16）を融合する AVX2 カーネル。
#[cfg(all(
    ls_dense_concat,
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
pub(super) mod avx2_fused {
    use super::super::accumulator::{Aligned, AlignedBox};
    use super::super::layers::AffineTransform;
    use super::MAX_SIDE_SUM;
    use std::arch::x86_64::*;

    /// `packus` 後の各 128 bit lane に入る、32 列ブロック内の chunk (4 列) の番号。
    const LANE_CHUNKS: [[usize; 4]; 2] = [[0, 1, 4, 5], [2, 3, 6, 7]];

    /// 融合用の重みから外し、単独で積和する chunk。
    #[derive(Clone, Copy)]
    struct Residual {
        /// 変換後の入力 (`packus` の並びのまま) を 4 バイト単位で数えた位置。
        input: u16,
        /// L1 の重みの chunk 番号。
        chunk: u16,
    }

    /// `[INPUT / 32][出力 4 個の組][lane 内の chunk][32]` に並べ替えた L1 の重み。
    ///
    /// `reorder` だけが構築する。同じ lane の 4 chunk の `maddubs` の結果は i16 のまま足しても飽和しない。
    /// そのために外した chunk は重みを 0 にして `residuals` に持つ。
    #[derive(Clone)]
    pub(crate) struct FusedWeights<const INPUT: usize> {
        weights: AlignedBox<i8>,
        residuals: Box<[Residual]>,
    }

    pub(crate) const fn supported<const INPUT: usize, const OUTPUT: usize>() -> bool {
        #[cfg(feature = "nnue-threat")]
        {
            let threat = super::super::threat_width::width(INPUT);
            if threat > INPUT || !threat.is_multiple_of(64) {
                return false;
            }
        }
        OUTPUT == 16 && INPUT.is_multiple_of(64) && INPUT / 4 <= 1 << 16
    }

    pub(crate) fn reorder<const INPUT: usize, const OUTPUT: usize>(
        l1: &AffineTransform<INPUT, OUTPUT>,
    ) -> Option<FusedWeights<INPUT>> {
        if !supported::<INPUT, OUTPUT>() {
            return None;
        }
        let mut weights = AlignedBox::new_zeroed(INPUT * OUTPUT);
        let mut residuals = Vec::new();
        for block in 0..INPUT / 32 {
            for (lane, chunks) in LANE_CHUNKS.iter().enumerate() {
                let rows = chunks.map(|chunk| &l1.weights[(block * 8 + chunk) * 64..][..64]);
                let mut fused = [true; 4];
                while let Some(j) = chunk_to_exclude(&rows, &fused) {
                    fused[j] = false;
                    residuals.push(Residual {
                        input: (block * 8 + lane * 4 + j) as u16,
                        chunk: (block * 8 + chunks[j]) as u16,
                    });
                }
                for j in (0..4).filter(|&j| fused[j]) {
                    for (group, row) in rows[j].as_chunks::<16>().0.iter().enumerate() {
                        let start = ((block * 4 + group) * 4 + j) * 32 + lane * 16;
                        weights[start..start + 16].copy_from_slice(row);
                    }
                }
            }
        }
        Some(FusedWeights {
            weights,
            residuals: residuals.into_boxed_slice(),
        })
    }

    /// 残っている chunk の和が飽和し得るとき、超過を最も減らす chunk を返す。
    fn chunk_to_exclude(rows: &[&[i8]; 4], fused: &[bool; 4]) -> Option<usize> {
        let mut relief = [0; 4];
        for pair in 0..32 {
            for sign in [1, -1] {
                let side = |j: usize| -> i32 {
                    let row = &rows[j][pair * 2..pair * 2 + 2];
                    row.iter().map(|&weight| (sign * i32::from(weight)).max(0)).sum()
                };
                let sum: i32 = (0..4).filter(|&j| fused[j]).map(side).sum();
                for j in (0..4).filter(|&j| fused[j]) {
                    relief[j] += side(j).min((sum - MAX_SIDE_SUM).max(0));
                }
            }
        }
        (0..4).max_by_key(|&j| relief[j]).filter(|&j| relief[j] > 0)
    }

    /// `packus` の入力の範囲をコンパイラに見せず、後段の並べ替えとの合成で clamp が足されるのを防ぐ。
    #[inline]
    fn packus_register(a: __m256i, b: __m256i) -> __m256i {
        let packed;
        // SAFETY: モジュールの cfg が AVX2 を保証する。256bit register だけを読み書きし、
        // メモリ・flags には触れない。
        unsafe {
            std::arch::asm!(
                "vpackuswb {packed}, {a}, {b}",
                packed = lateout(ymm_reg) packed,
                a = in(ymm_reg) a,
                b = in(ymm_reg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        packed
    }

    /// 32 列を 0..=127 の u8 に変換する。並びは `packus` のまま ([`LANE_CHUNKS`])。
    ///
    /// # Safety
    /// `acc` は `offset` と `half + offset` から、THREAT のとき `threat` は `offset` と
    /// `threat_half + offset` から、それぞれ 32 個の i16 を読めること。
    #[inline]
    unsafe fn pack32<const THREAT: bool, const QA: i16, const SHIFT: i32>(
        acc: *const i16,
        half: usize,
        threat: *const i16,
        threat_half: usize,
        offset: usize,
    ) -> __m256i {
        const { assert!(matches!((QA, SHIFT), (127, 7) | (255, 9))) };
        // SAFETY: 読み取り範囲は呼び出し側が保証し、非整列 load を使う。
        unsafe {
            let zero = _mm256_setzero_si256();
            let max = _mm256_set1_epi16(QA);
            let load = |acc_index: usize, threat_index: usize| {
                let x = _mm256_loadu_si256(acc.add(acc_index).cast());
                if THREAT {
                    _mm256_add_epi16(x, _mm256_loadu_si256(threat.add(threat_index).cast()))
                } else {
                    x
                }
            };
            let product = |i: usize| {
                let a = load(offset + i, offset + i);
                let b = load(half + offset + i, threat_half + offset + i);
                let a = _mm256_min_epi16(_mm256_max_epi16(a, zero), max);
                let b = _mm256_min_epi16(b, max);
                if QA == 255 {
                    // (a << 7) * b の上位 16 bit は (a * b) >> 9。負の b では 0 以下になり、packus が 0 にする。
                    _mm256_mulhi_epi16(_mm256_slli_epi16::<7>(a), b)
                } else {
                    let b = _mm256_max_epi16(b, zero);
                    _mm256_srli_epi16::<SHIFT>(_mm256_mullo_epi16(a, b))
                }
            };
            packus_register(product(0), product(16))
        }
    }

    /// 駒 (と Threat) の accumulator から L1 の出力を求める。
    ///
    /// Threat が無いときは両方に空の slice を渡す。結果は FT 出力変換と
    /// `AffineTransform::propagate_7bit` を順に適用した値と同じ。
    #[inline]
    pub(crate) fn propagate_l1<
        const INPUT: usize,
        const OUTPUT: usize,
        const QA: i16,
        const SHIFT: i32,
    >(
        accumulators: [&[i16; INPUT]; 2],
        threats: [&[i16]; 2],
        l1: &AffineTransform<INPUT, OUTPUT>,
        fused: &FusedWeights<INPUT>,
    ) -> [i32; OUTPUT] {
        assert!(supported::<INPUT, OUTPUT>());
        assert!(threats[0].len() == threats[1].len());
        assert!(threats[0].len() <= INPUT && threats[0].len().is_multiple_of(64));
        assert!(l1.weights.len() >= INPUT * OUTPUT);
        let half = INPUT / 2;
        let threat_half = threats[0].len() / 2;
        let mut input = std::mem::MaybeUninit::<Aligned<[u8; INPUT]>>::uninit();
        let input = input.as_mut_ptr().cast::<u8>();
        let mut output = [0; OUTPUT];
        // SAFETY: cfg が AVX2 を保証する。
        // - 各視点で half / 32 個のブロックを変換し、Threat は offset < threat_half のブロックだけで読む。
        //   half と threat_half は 32 の倍数なので、どのブロックも境界をまたがない。
        // - input は 64 バイト境界の INPUT バイトで、全ブロックを書き終えてから residuals の分を読む。
        // - 重みは 1 ブロック 512 バイト、全体で INPUT * 16 バイト。64 バイト境界にある。
        // - residuals の位置と chunk は INPUT / 4 未満 (`reorder` が構築)。l1.weights は 1 chunk 64 バイト。
        // - bias と出力は 16 個の i32 で、非整列の load/store を使う。
        unsafe {
            let ones = _mm256_set1_epi16(1);
            let mut sums = [_mm256_setzero_si256(); 4];
            let mut accumulate = |block: usize, x: __m256i| {
                _mm256_store_si256(input.add(block * 32).cast(), x);
                let chunks = [
                    _mm256_shuffle_epi32::<0x00>(x),
                    _mm256_shuffle_epi32::<0x55>(x),
                    _mm256_shuffle_epi32::<0xaa>(x),
                    _mm256_shuffle_epi32::<0xff>(x),
                ];
                let weights = fused.weights.as_ptr().add(block * 512).cast::<__m256i>();
                for (group, sum) in sums.iter_mut().enumerate() {
                    let product = |j: usize| {
                        let weight = _mm256_load_si256(weights.add(group * 4 + j));
                        _mm256_maddubs_epi16(chunks[j], weight)
                    };
                    let pairs = _mm256_add_epi16(
                        _mm256_add_epi16(product(0), product(1)),
                        _mm256_add_epi16(product(2), product(3)),
                    );
                    *sum = _mm256_add_epi32(*sum, _mm256_madd_epi16(pairs, ones));
                }
            };
            for (side, (acc, threat)) in accumulators.into_iter().zip(threats).enumerate() {
                let (acc, threat) = (acc.as_ptr(), threat.as_ptr());
                let base = side * (half / 32);
                for block in 0..threat_half / 32 {
                    let x = pack32::<true, QA, SHIFT>(acc, half, threat, threat_half, block * 32);
                    accumulate(base + block, x);
                }
                for block in threat_half / 32..half / 32 {
                    let x = pack32::<false, QA, SHIFT>(acc, half, threat, threat_half, block * 32);
                    accumulate(base + block, x);
                }
            }

            // 2 つの lane は同じ出力の部分和なので、足し合わせて出力 8 個ずつに並べる。
            let merge = |a: __m256i, b: __m256i| {
                _mm256_add_epi32(
                    _mm256_permute2x128_si256::<0x20>(a, b),
                    _mm256_permute2x128_si256::<0x31>(a, b),
                )
            };
            let mut outputs = [merge(sums[0], sums[1]), merge(sums[2], sums[3])];
            for residual in &fused.residuals {
                let x = input.cast::<i32>().add(usize::from(residual.input)).read();
                let x = _mm256_set1_epi32(x);
                let row = l1.weights.as_ptr().add(usize::from(residual.chunk) * 64);
                for (i, sum) in outputs.iter_mut().enumerate() {
                    let weight = _mm256_load_si256(row.cast::<__m256i>().add(i));
                    let pairs = _mm256_maddubs_epi16(x, weight);
                    *sum = _mm256_add_epi32(*sum, _mm256_madd_epi16(pairs, ones));
                }
            }
            for (i, sum) in outputs.into_iter().enumerate() {
                let bias = _mm256_loadu_si256(l1.biases.as_ptr().cast::<__m256i>().add(i));
                let out = output.as_mut_ptr().cast::<__m256i>().add(i);
                _mm256_storeu_si256(out, _mm256_add_epi32(sum, bias));
            }
        }
        output
    }

    #[cfg(test)]
    mod tests {
        use super::super::super::dense_concat::DENSE_CONCAT_FT;
        use super::super::super::layer_stacks::sqr_clipped_relu_new_quantized;
        use super::*;
        use rand::{RngCore, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const INPUT: usize = DENSE_CONCAT_FT;

        fn layer(mut weight: impl FnMut(usize) -> i8) -> AffineTransform<INPUT, 16> {
            let mut l1 = AffineTransform::<INPUT, 16>::new();
            for (index, value) in l1.weights.make_mut().iter_mut().enumerate() {
                *value = weight(index);
            }
            for (index, bias) in l1.biases.iter_mut().enumerate() {
                *bias = index as i32 * 1234 - 7000;
            }
            l1
        }

        /// 飽和しない整数の積和。
        fn reference(l1: &AffineTransform<INPUT, 16>, input: &[u8; INPUT]) -> [i32; 16] {
            std::array::from_fn(|out| {
                let sum: i32 = (0..INPUT)
                    .map(|i| {
                        i32::from(l1.weights[i / 4 * 64 + out * 4 + i % 4]) * i32::from(input[i])
                    })
                    .sum();
                l1.biases[out] + sum
            })
        }

        fn check<const QA: i16, const SHIFT: i32>(l1: &AffineTransform<INPUT, 16>) {
            let fused = reorder(l1).unwrap();
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x1536);
            let threat_lens = [0, 256, 512, 768, 2816, 3072, INPUT];
            for threat_len in threat_lens.into_iter().filter(|&len| len <= INPUT) {
                for pattern in 0..4 {
                    let mut value = || match pattern {
                        0 => QA,
                        1 => [i16::MIN, i16::MAX, -1, 0, 1, QA - 1, QA, QA + 1]
                            [rng.next_u32() as usize % 8],
                        2 => (rng.next_u32() % 400) as i16 - 100,
                        _ => (rng.next_u32() % 40000) as i16,
                    };
                    let acc: [[i16; INPUT]; 2] =
                        std::array::from_fn(|_| std::array::from_fn(|_| value()));
                    let threat: [Vec<i16>; 2] = std::array::from_fn(|_| {
                        (0..threat_len).map(|_| (rng.next_u32() % 200) as i16 - 100).collect()
                    });
                    let combined: [[i16; INPUT]; 2] = std::array::from_fn(|side| {
                        std::array::from_fn(|i| {
                            let (local, threat_half) = (i % (INPUT / 2), threat_len / 2);
                            let add = if local < threat_half {
                                threat[side][i / (INPUT / 2) * threat_half + local]
                            } else {
                                0
                            };
                            acc[side][i].wrapping_add(add)
                        })
                    });
                    let input = sqr_clipped_relu_new_quantized::<INPUT, QA, SHIFT>(
                        &combined[0],
                        &combined[1],
                    );
                    assert_eq!(
                        propagate_l1::<INPUT, 16, QA, SHIFT>(
                            [&acc[0], &acc[1]],
                            [&threat[0], &threat[1]],
                            l1,
                            &fused,
                        ),
                        reference(l1, &input.0),
                        "QA={QA} threat={threat_len} pattern={pattern}"
                    );
                }
            }
        }

        #[test]
        fn matches_integer_reference_around_saturation() {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x11_5e6);
            let layers = [
                layer(|_| rng.next_u32() as i8),
                layer(|index| ((index * 7919) % 65) as i8 - 32),
                layer(|_| 127),
                layer(|_| -128),
                layer(|index| if index % 4 < 2 { 127 } else { -128 }),
                layer(|index| if index / 64 % 5 == 0 { 127 } else { 2 }),
            ];
            for l1 in &layers {
                check::<127, 7>(l1);
                check::<255, 9>(l1);
            }
        }

        #[test]
        fn excludes_chunks_only_beyond_the_i16_bound() {
            // chunk 0, 1, 4, 5 の 8 個の重みの和が、同じ i16 の要素に入る。
            let with_sum = |sum: i32| {
                layer(move |index| {
                    let (chunk, column) = (index / 64, index % 64);
                    if !matches!(chunk, 0 | 1 | 4 | 5) || column >= 2 {
                        return 0;
                    }
                    let base = sum / 8;
                    (base
                        + if chunk == 0 && column == 0 {
                            sum - base * 8
                        } else {
                            0
                        }) as i8
                })
            };
            for (sum, excluded) in [(258, 0), (-258, 0), (259, 1), (-259, 1)] {
                let l1 = with_sum(sum);
                assert_eq!(reorder(&l1).unwrap().residuals.len(), excluded, "sum={sum}");
                check::<127, 7>(&l1);
                check::<255, 9>(&l1);
            }
        }
    }
}
