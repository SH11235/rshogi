
impl DynamicAffine {
    #[inline(never)]
    pub(crate) fn baseline(&self, input: &[u8], output: &mut [i32]) {
        debug_assert!(input.len() >= self.padded_input);
        debug_assert!(output.len() >= self.output_dim);

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw",
            target_feature = "avx512vnni",
        ))]
        if self.input_dim >= 128 && self.input_dim.is_multiple_of(64) {
            use std::arch::x86_64::*;

            // SAFETY: 64-byte chunks cover exactly input_dim, with every weight row
            // padded to at least that length. This cfg guarantees the VNNI instruction.
            unsafe {
                let input = &input[..self.input_dim];
                for (o, out) in output[..self.output_dim].iter_mut().enumerate() {
                    let row = &self.weights[o * self.padded_input..(o + 1) * self.padded_input];
                    let mut acc = _mm512_setzero_si512();
                    for i in (0..self.input_dim).step_by(64) {
                        let x = _mm512_loadu_si512(input.as_ptr().add(i).cast());
                        let w = _mm512_loadu_si512(row.as_ptr().add(i).cast());
                        acc = _mm512_dpbusd_epi32(acc, x, w);
                    }
                    let mut lanes = [0i32; 16];
                    _mm512_storeu_si512(lanes.as_mut_ptr().cast(), acc);
                    *out = lanes.into_iter().fold(self.biases[o], i32::wrapping_add);
                }
            }
            return;
        }

        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        // SAFETY: `input` is re-sliced to `input_dim` and every weight row is a bounds-checked
        // slice of `padded_input >= input_dim` elements. `end` is a multiple of 16 no larger
        // than `input_dim`, so each 128-bit load stays in range. The four-row group
        // is entered only when all four rows and output entries exist.
        unsafe {
            use std::arch::x86_64::*;
            let input = &input[..self.input_dim];
            let end = self.input_dim / 16 * 16;
            // 隣接する4出力で、入力のロードとゼロ拡張を共有する。
            let mut o = 0;
            while o + 4 <= self.output_dim {
                let row0 = self.weights.as_ptr().add(o * self.padded_input);
                let row1 = row0.add(self.padded_input);
                let row2 = row1.add(self.padded_input);
                let row3 = row2.add(self.padded_input);
                let mut a0 = _mm256_setzero_si256();
                let mut a1 = _mm256_setzero_si256();
                let mut a2 = _mm256_setzero_si256();
                let mut a3 = _mm256_setzero_si256();
                for i in (0..end).step_by(16) {
                    let x = _mm256_cvtepu8_epi16(_mm_loadu_si128(input.as_ptr().add(i).cast()));
                    let w0 = _mm256_cvtepi8_epi16(_mm_loadu_si128(row0.add(i).cast()));
                    let w1 = _mm256_cvtepi8_epi16(_mm_loadu_si128(row1.add(i).cast()));
                    let w2 = _mm256_cvtepi8_epi16(_mm_loadu_si128(row2.add(i).cast()));
                    let w3 = _mm256_cvtepi8_epi16(_mm_loadu_si128(row3.add(i).cast()));
                    a0 = _mm256_add_epi32(a0, _mm256_madd_epi16(x, w0));
                    a1 = _mm256_add_epi32(a1, _mm256_madd_epi16(x, w1));
                    a2 = _mm256_add_epi32(a2, _mm256_madd_epi16(x, w2));
                    a3 = _mm256_add_epi32(a3, _mm256_madd_epi16(x, w3));
                }
                for (k, acc) in [a0, a1, a2, a3].into_iter().enumerate() {
                    let mut lanes = [0i32; 8];
                    _mm256_storeu_si256(lanes.as_mut_ptr().cast(), acc);
                    let row =
                        &self.weights[(o + k) * self.padded_input..(o + k + 1) * self.padded_input];
                    let mut sum = lanes.into_iter().fold(self.biases[o + k], i32::wrapping_add);
                    for (&x, &w) in input[end..].iter().zip(&row[end..self.input_dim]) {
                        sum = sum.wrapping_add(i32::from(x) * i32::from(w));
                    }
                    output[o + k] = sum;
                }
                o += 4;
            }
            for (i, out) in output[o..self.output_dim].iter_mut().enumerate() {
                let o = o + i;
                let row = &self.weights[o * self.padded_input..(o + 1) * self.padded_input];
                let mut acc = _mm256_setzero_si256();
                for i in (0..end).step_by(16) {
                    let x = _mm256_cvtepu8_epi16(_mm_loadu_si128(input.as_ptr().add(i).cast()));
                    let w = _mm256_cvtepi8_epi16(_mm_loadu_si128(row.as_ptr().add(i).cast()));
                    acc = _mm256_add_epi32(acc, _mm256_madd_epi16(x, w));
                }
                let mut lanes = [0i32; 8];
                _mm256_storeu_si256(lanes.as_mut_ptr().cast(), acc);
                let mut sum = lanes.into_iter().fold(self.biases[o], i32::wrapping_add);
                for (&x, &w) in input[end..].iter().zip(&row[end..self.input_dim]) {
                    sum = sum.wrapping_add(i32::from(x) * i32::from(w));
                }
                *out = sum;
            }
            return;
        }

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        // SAFETY: `input` covers `padded_input`, every weight row has exactly that padded
        // length, and the four-row/output loops only load or store complete 16-byte groups.
        unsafe {
            use std::arch::wasm32::*;

            use super::layers::{haddx4, hsum_i32x4};

            // 入力をゼロ拡張し重みを符号拡張する。2 積の和は i32 で保持する。
            #[inline]
            fn dot(in_lo: v128, in_hi: v128, weights: v128) -> v128 {
                i32x4_add(
                    i32x4_dot_i16x8(in_lo, i16x8_extend_low_i8x16(weights)),
                    i32x4_dot_i16x8(in_hi, i16x8_extend_high_i8x16(weights)),
                )
            }

            let chunks = self.padded_input / 16;
            let input_ptr = input.as_ptr();
            let weights_ptr = self.weights.as_ptr();
            let mut output_index = 0;

            while output_index + 4 <= self.output_dim {
                let mut acc0 = i32x4_splat(0);
                let mut acc1 = i32x4_splat(0);
                let mut acc2 = i32x4_splat(0);
                let mut acc3 = i32x4_splat(0);
                let row0 = weights_ptr.add(output_index * self.padded_input);
                let row1 = row0.add(self.padded_input);
                let row2 = row1.add(self.padded_input);
                let row3 = row2.add(self.padded_input);
                for chunk in 0..chunks {
                    let offset = chunk * 16;
                    let input_vec = v128_load(input_ptr.add(offset).cast::<v128>());
                    let input_lo = i16x8_extend_low_u8x16(input_vec);
                    let input_hi = i16x8_extend_high_u8x16(input_vec);
                    acc0 = i32x4_add(
                        acc0,
                        dot(input_lo, input_hi, v128_load(row0.add(offset).cast::<v128>())),
                    );
                    acc1 = i32x4_add(
                        acc1,
                        dot(input_lo, input_hi, v128_load(row1.add(offset).cast::<v128>())),
                    );
                    acc2 = i32x4_add(
                        acc2,
                        dot(input_lo, input_hi, v128_load(row2.add(offset).cast::<v128>())),
                    );
                    acc3 = i32x4_add(
                        acc3,
                        dot(input_lo, input_hi, v128_load(row3.add(offset).cast::<v128>())),
                    );
                }
                let sums = haddx4(acc0, acc1, acc2, acc3);
                let biases = v128_load(self.biases.as_ptr().add(output_index).cast::<v128>());
                v128_store(
                    output.as_mut_ptr().add(output_index).cast::<v128>(),
                    i32x4_add(sums, biases),
                );
                output_index += 4;
            }

            while output_index < self.output_dim {
                let mut acc = i32x4_splat(0);
                let row = weights_ptr.add(output_index * self.padded_input);
                for chunk in 0..chunks {
                    let offset = chunk * 16;
                    let input_vec = v128_load(input_ptr.add(offset).cast::<v128>());
                    let weights_vec = v128_load(row.add(offset).cast::<v128>());
                    acc = i32x4_add(
                        acc,
                        dot(
                            i16x8_extend_low_u8x16(input_vec),
                            i16x8_extend_high_u8x16(input_vec),
                            weights_vec,
                        ),
                    );
                }
                output[output_index] = self.biases[output_index] + hsum_i32x4(acc);
                output_index += 1;
            }
            return;
        }

        #[allow(unreachable_code)]
        for (o, out) in output[..self.output_dim].iter_mut().enumerate() {
            let row = &self.weights[o * self.padded_input..(o + 1) * self.padded_input];
            let mut sum = self.biases[o];
            for (&x, &w) in input[..self.input_dim].iter().zip(row) {
                sum = sum.wrapping_add(i32::from(x) * i32::from(w));
            }
            *out = sum;
        }
    }
    #[inline(never)]
    fn candidate(&self, input: &[u8], output: &mut [i32]) { self.propagate(input,output); }
}
#[test]
fn bench_input_bounds() {
    use std::hint::black_box;
    use std::time::Instant;
    for (n,k) in [(1536usize,16usize),(512,32),(32,32)] {
        let mut layer = DynamicAffine {
            input_dim:n, padded_input:n,output_dim:k, biases:AlignedBox::new_zeroed(k),
            weights:AlignedBox::new_zeroed(n*k).into(),
        };
        for (j,w) in layer.weights.make_mut().iter_mut().enumerate() { *w=(37*j+5) as i8; }
        let mut row=vec![0i32;k];
        let mut reference=row.clone();
        let count=250_000_000usize/(n*k);
        let mut data:Vec<u8>=(0..n).map(|i| (i*41%128) as u8).collect();
        for last in [127,128,255] {
            data[n-1]=last;
            layer.baseline(&data,&mut reference);
            layer.candidate(&data,&mut row);
            assert_eq!(reference,row);
            for t in 0..10 {
                let mut times=[0u128;2];
                for j in 0..2 {
                    let ix=(t+j)%2;
                    let f=black_box([DynamicAffine::baseline,DynamicAffine::candidate][ix]);
                    let start=Instant::now();
                    for _ in 0..count {
                        f(black_box(&layer),black_box(&data),black_box(&mut row));
                        black_box(&row);
                    }
                    times[ix]=start.elapsed().as_nanos();
                    assert_eq!(row,reference);
                }
                if t>=2 { println!("BOUND {n} {k} {last} {t} {} {}", times[0],times[1]); }
            }
        }
    }
}
