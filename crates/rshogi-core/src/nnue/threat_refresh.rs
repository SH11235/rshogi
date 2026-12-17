//! 局面から列挙した Threat の行を FT の活性化に直接加える。

use super::accumulator_layer_stacks::AccumulatorLayerStacks;
use super::feature_transformer_layer_stacks::FeatureTransformerLayerStacks;
use super::ls_feature_spec::LsFeatureSpec;
use super::piece_list::PieceNumber;
use super::threat_features::for_each_cross_threat;
use super::threat_width;
use crate::position::Position;
use std::mem::MaybeUninit;

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
use std::arch::x86_64::*;

// 玉を除く各駒からの利きは最大 20 升。
const MAX_ROWS: usize = PieceNumber::KING as usize * 20;

pub(super) fn transform<const L1: usize, const QA: i16, const SHIFT: i32, FT: LsFeatureSpec>(
    ft: &FeatureTransformerLayerStacks<L1, FT>,
    pos: &Position,
    acc: &AccumulatorLayerStacks<L1>,
    output: &mut [u8; L1],
) {
    let mut rows = [[MaybeUninit::<&[i8]>::uninit(); MAX_ROWS]; 2];
    let mut count = 0;
    for_each_cross_threat(pos, ft.threat_defended, |indices| {
        for (index, rows) in indices.into_iter().zip(&mut rows) {
            let row = ft.threat_weight_row(index);
            #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
            for offset in (0..row.len()).step_by(64) {
                // SAFETY: 先読みする番地は必ず行のスライス内にある。
                unsafe { _mm_prefetch(row.as_ptr().add(offset), _MM_HINT_T0) };
            }
            rows[count].write(row);
        }
        count += 1;
    });
    // SAFETY: 列挙時に両視点の行を格納してから count を増やす。
    let rows = rows
        .each_ref()
        .map(|rows| unsafe { std::slice::from_raw_parts(rows.as_ptr().cast::<&[i8]>(), count) });
    let side = pos.side_to_move().index();
    let (us, them) = output.split_at_mut(L1 / 2);
    let threat_half = threat_width::width(L1) / 2;
    for (perspective, out) in [(side, us), (side ^ 1, them)] {
        let (first, second) = acc.get(perspective).split_at(L1 / 2);
        let (active, rest) = out.split_at_mut(threat_half);
        activate::<QA, SHIFT>(
            &first[..threat_half],
            &second[..threat_half],
            rows[perspective],
            threat_half,
            active,
        );
        activate::<QA, SHIFT>(&first[threat_half..], &second[threat_half..], &[], 0, rest);
    }
}

fn activate<const QA: i16, const SHIFT: i32>(
    first: &[i16],
    second: &[i16],
    rows: &[&[i8]],
    row_half: usize,
    out: &mut [u8],
) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if out.len().is_multiple_of(16) {
        for (tile, output) in out.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let col = tile * 16;
            // SAFETY: 各因子と出力に tile の 16 列がある。各行は 2 * row_half 列で、
            // rows が空でない場合は out が row_half 列を処理する。load/store は非整列対応。
            unsafe {
                let a = sum_tile(first.as_ptr().add(col), rows, col);
                let b = sum_tile(second.as_ptr().add(col), rows, row_half + col);
                let max = _mm256_set1_epi16(QA);
                let zero = _mm256_setzero_si256();
                let a = _mm256_max_epi16(zero, _mm256_min_epi16(a, max));
                let b = _mm256_max_epi16(zero, _mm256_min_epi16(b, max));
                let product = _mm256_srli_epi16::<SHIFT>(_mm256_mullo_epi16(a, b));
                let packed = _mm_packus_epi16(
                    _mm256_castsi256_si128(product),
                    _mm256_extracti128_si256::<1>(product),
                );
                _mm_storeu_si128(output.as_mut_ptr().cast(), packed);
            }
        }
        return;
    }

    for (col, ((&a, &b), value)) in first.iter().zip(second).zip(out).enumerate() {
        let (a, b) = rows.iter().fold((a, b), |(a, b), row| {
            (
                a.wrapping_add(i16::from(row[col])),
                b.wrapping_add(i16::from(row[row_half + col])),
            )
        });
        let a = i32::from(a.clamp(0, QA));
        let b = i32::from(b.clamp(0, QA));
        *value = ((a * b) >> SHIFT) as u8;
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
#[inline(always)]
unsafe fn sum_tile(piece: *const i16, rows: &[&[i8]], col: usize) -> __m256i {
    // SAFETY: 呼び出し元は piece と各行の col 以降に連続した 16 要素を保証する。
    unsafe {
        let mut sum = _mm256_loadu_si256(piece.cast());
        let ones = _mm256_set1_epi8(1);
        let (pairs, tail) = rows.as_chunks::<2>();
        for &[first, second] in pairs {
            let a = _mm_loadu_si128(first.as_ptr().add(col).cast());
            let b = _mm_loadu_si128(second.as_ptr().add(col).cast());
            let interleaved = _mm256_set_m128i(_mm_unpackhi_epi8(a, b), _mm_unpacklo_epi8(a, b));
            sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(ones, interleaved));
        }
        if let [last] = tail {
            let a = _mm_loadu_si128(last.as_ptr().add(col).cast());
            sum = _mm256_add_epi16(sum, _mm256_cvtepi8_epi16(a));
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_wraps_signed_rows_before_clipping() {
        fn check<const QA: i16, const SHIFT: i32>(width: usize) {
            let first: [i16; 16] =
                std::array::from_fn(|i| [i16::MIN, i16::MAX, -1, 0, 129, 255, -59, 85][i % 8]);
            let second: [i16; 16] =
                std::array::from_fn(|i| [i16::MAX, i16::MIN, -1, 129, 255, 1, 300, 85][i % 8]);
            let weights: [[i8; 32]; 3] = std::array::from_fn(|row| {
                std::array::from_fn(|i| [-128, 127, -13, 57, 0, 5, -14, 8][(i + row) % 8])
            });
            let rows = weights.each_ref().map(|w| w.as_slice());
            for count in 0..=rows.len() {
                let mut output = [0; 16];
                activate::<QA, SHIFT>(
                    &first[..width],
                    &second[..width],
                    &rows[..count],
                    16,
                    &mut output[..width],
                );
                for (i, &actual) in output[..width].iter().enumerate() {
                    let sum = |start: i16, col: usize| {
                        let value = weights[..count].iter().map(|w| i32::from(w[col])).sum::<i32>()
                            + i32::from(start);
                        i32::from((value as i16).clamp(0, QA))
                    };
                    assert_eq!(
                        actual,
                        ((sum(first[i], i) * sum(second[i], 16 + i)) >> SHIFT) as u8
                    );
                }
            }
        }

        for width in [11, 16] {
            check::<127, 7>(width);
            check::<255, 9>(width);
        }
    }
}
