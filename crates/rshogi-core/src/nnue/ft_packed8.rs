//! SIMD で駒 FT の i8 行を符号拡張し、i16 の累積値に加減算する。

#[cfg(all(
    not(all(target_feature = "avx512f", target_feature = "avx512bw")),
    feature = "nnue-runtime-dimensions",
    feature = "nnue-threat"
))]
use std::arch::x86_64::_mm256_setzero_si256 as zero;
#[cfg(all(
    target_feature = "avx512f",
    target_feature = "avx512bw",
    feature = "nnue-runtime-dimensions",
    feature = "nnue-threat"
))]
use std::arch::x86_64::_mm512_setzero_si512 as zero;
#[cfg(not(all(target_feature = "avx512f", target_feature = "avx512bw")))]
use std::arch::x86_64::{
    _mm_loadu_si128 as load_weights, _mm256_add_epi16 as add_i16, _mm256_cvtepi8_epi16 as widen,
    _mm256_loadu_si256 as load_acc, _mm256_storeu_si256 as store_acc, _mm256_sub_epi16 as sub_i16,
};
#[cfg(all(target_feature = "avx512f", target_feature = "avx512bw"))]
use std::arch::x86_64::{
    _mm256_loadu_si256 as load_weights, _mm512_add_epi16 as add_i16, _mm512_cvtepi8_epi16 as widen,
    _mm512_loadu_si512 as load_acc, _mm512_storeu_si512 as store_acc, _mm512_sub_epi16 as sub_i16,
};

use super::accumulator::IndexList;
use super::piece_list::PieceNumber;
use super::piece_weights::{LANES, PieceWeight};

#[inline(always)]
fn row(weights: &[i8], width: usize, index: usize) -> &[i8] {
    let offset = index.checked_mul(width).expect("FT row offset overflow");
    &weights[offset..][..width]
}

/// `W` は行の形を選ぶ。`weights` は `W::packed` の戻り値を渡す。
#[inline(always)]
pub(super) fn update<W: PieceWeight, const R: usize, const A: usize>(
    weights: &[i8],
    source: Option<&[i16]>,
    output: &mut [i16],
    removed: [usize; R],
    added: [usize; A],
) {
    let width = output.len();
    #[cfg(ls_paired_columns)]
    if W::PAIRED {
        super::ft_pair::apply::<2>(
            source.map_or(super::ft_pair::Start::Output, super::ft_pair::Start::From),
            output,
            None,
            removed.iter().map(|&index| row(weights, width, index)),
            added.iter().map(|&index| row(weights, width, index)),
        );
        return;
    }
    let removed = removed.map(|index| row(weights, width, index).as_ptr());
    let added = added.map(|index| row(weights, width, index).as_ptr());
    apply_tiles::<1>(source, output, None, &removed, &added);
}

#[inline]
pub(super) fn refresh<W: PieceWeight, const WIDTH: usize>(
    cache: &mut [i16; WIDTH],
    biases: Option<&[i16; WIDTH]>,
    output: &mut [i16; WIDTH],
    weights: &[i8],
    removed: &IndexList<{ PieceNumber::NB }>,
    added: &IndexList<{ PieceNumber::NB }>,
) {
    #[cfg(ls_paired_columns)]
    if W::PAIRED {
        use super::ft_pair::{Start, apply};
        let start = biases.map_or(Start::Output, |row| Start::From(row));
        let removed = removed.iter().map(|index| row(weights, WIDTH, index));
        let added = added.iter().map(|index| row(weights, WIDTH, index));
        if WIDTH.is_multiple_of(LANES * 8) {
            apply::<8>(start, cache, Some(output), removed, added);
        } else {
            apply::<2>(start, cache, Some(output), removed, added);
        }
        return;
    }
    let pointers = |indices: &IndexList<{ PieceNumber::NB }>| {
        let mut rows = [std::ptr::null(); PieceNumber::NB];
        for (slot, index) in rows.iter_mut().zip(indices.iter()) {
            *slot = row(weights, WIDTH, index).as_ptr();
        }
        rows
    };
    let sub = pointers(removed);
    let add = pointers(added);
    let removed = &sub[..removed.len()];
    let added = &add[..added.len()];
    let biases = biases.map(|row| row.as_slice());
    if WIDTH.is_multiple_of(LANES * 8) {
        apply_tiles::<8>(biases, cache, Some(output), removed, added);
    } else {
        apply_tiles::<1>(biases, cache, Some(output), removed, added);
    }
}

#[inline(always)]
fn apply_tiles<const REGS: usize>(
    source: Option<&[i16]>,
    output: &mut [i16],
    second: Option<&mut [i16]>,
    removed: &[*const i8],
    added: &[*const i8],
) {
    let width = output.len();
    let tile_width = LANES * REGS;
    let vector_width = width - width % tile_width;
    assert!(source.is_none_or(|row| row.len() == width));
    assert!(second.as_ref().is_none_or(|row| row.len() == width));
    let output = output.as_mut_ptr();
    let source = source.map_or(output.cast_const(), |s| s.as_ptr());
    let second = second.map(|s| s.as_mut_ptr());
    // SAFETY: cfg が使用する SIMD 命令を保証する。呼び出し元は各ポインタを幅分の
    // 検証済みスライスから作る。入出力は長さを検証し、非整列 load/store を使う。
    // source が output と同じ場合も tile 内を読み終えてから上書きする。
    unsafe {
        for offset in (0..vector_width).step_by(tile_width) {
            let mut values: [_; REGS] =
                std::array::from_fn(|lane| load_acc(source.add(offset + lane * LANES).cast()));
            for &row in removed {
                for (lane, value) in values.iter_mut().enumerate() {
                    let ptr = row.add(offset + lane * LANES).cast();
                    let weight = widen(load_weights(ptr));
                    *value = sub_i16(*value, weight);
                }
            }
            for &row in added {
                for (lane, value) in values.iter_mut().enumerate() {
                    let ptr = row.add(offset + lane * LANES).cast();
                    let weight = widen(load_weights(ptr));
                    *value = add_i16(*value, weight);
                }
            }
            for (lane, result) in values.into_iter().enumerate() {
                let column = offset + lane * LANES;
                store_acc(output.add(column).cast(), result);
                if let Some(second) = second {
                    store_acc(second.add(column).cast(), result);
                }
            }
        }
        for column in vector_width..width {
            let mut result = *source.add(column);
            for &row in removed {
                result = result.wrapping_sub(i16::from(*row.add(column)));
            }
            for &row in added {
                result = result.wrapping_add(i16::from(*row.add(column)));
            }
            *output.add(column) = result;
            if let Some(second) = second {
                *second.add(column) = result;
            }
        }
    }
}

#[cfg(all(feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
use super::dynamic_layer_stacks::ThreatStart;

/// Threat の i8 行を `start` の値に足し引きして `output` へ書く。
///
/// 行は何本でもよい。レジスタ 8 本分の列ごとに全部の行を足してから書くので、累積値の読み書きは
/// 行の本数によらず 1 回で済む。
#[cfg(all(feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
#[inline(never)]
pub(super) fn update_threat(
    weights: &[i8],
    start: ThreatStart<'_>,
    output: &mut [i16],
    removed: &[u32],
    added: &[u32],
) {
    const REGS: usize = 8;
    const TILE: usize = LANES * REGS;
    let width = output.len();
    let rows = weights.len().checked_div(width).unwrap_or(0);
    let output = output.as_mut_ptr();
    let source = match start {
        ThreatStart::Zero => std::ptr::null(),
        ThreatStart::Output => output.cast_const(),
        ThreatStart::From(row) => {
            assert_eq!(row.len(), width);
            row.as_ptr()
        }
    };
    assert!(removed.iter().chain(added).all(|&index| (index as usize) < rows));
    let vector_width = width - width % TILE;
    // SAFETY: cfg が使用する SIMD 命令を保証する。行番号は rows 未満で、各行は weights の中の
    // width バイト。source は null か width 要素の列で、output と同じときも区切りごとに読み終えてから
    // 上書きする。列は width 以下で区切り、非整列 load/store を使う。
    unsafe {
        let row = |index: u32| weights.as_ptr().add(index as usize * width);
        for offset in (0..vector_width).step_by(TILE) {
            let mut values: [_; REGS] = if source.is_null() {
                [zero(); REGS]
            } else {
                std::array::from_fn(|lane| load_acc(source.add(offset + lane * LANES).cast()))
            };
            for &index in removed {
                let row = row(index).add(offset);
                for (lane, value) in values.iter_mut().enumerate() {
                    *value = sub_i16(*value, widen(load_weights(row.add(lane * LANES).cast())));
                }
            }
            for &index in added {
                let row = row(index).add(offset);
                for (lane, value) in values.iter_mut().enumerate() {
                    *value = add_i16(*value, widen(load_weights(row.add(lane * LANES).cast())));
                }
            }
            for (lane, value) in values.into_iter().enumerate() {
                store_acc(output.add(offset + lane * LANES).cast(), value);
            }
        }
        for column in vector_width..width {
            let weight = |&index: &u32| i16::from(*row(index).add(column));
            let start = if source.is_null() {
                0
            } else {
                *source.add(column)
            };
            let value = removed.iter().map(weight).fold(start, i16::wrapping_sub);
            *output.add(column) = added.iter().map(weight).fold(value, i16::wrapping_add);
        }
    }
}

#[cfg(all(test, feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
#[test]
fn threat_tiles_match_wrapping_updates() {
    let removed: Vec<u32> = (0..200).map(|i| i % 3).collect();
    let added: Vec<u32> = (0..200).map(|i| 3 + i % 2).collect();
    for width in [8, 256, 512, 768, 1536, 1552] {
        let weights: Vec<i8> = (0..5 * width).map(|i| (i * 71 + i / width * 13) as i8).collect();
        let start = vec![i16::MAX; width];
        for (removals, additions) in [(0, 0), (1, 1), (17, 0), (0, 200), (200, 199)] {
            let (removed, added) = (&removed[..removals], &added[..additions]);
            for source in [
                ThreatStart::Zero,
                ThreatStart::Output,
                ThreatStart::From(&start),
            ] {
                let mut actual = vec![1; width];
                update_threat(&weights, source, &mut actual, removed, added);
                for (j, value) in actual.into_iter().enumerate() {
                    let weight = |&i: &u32| i16::from(weights[i as usize * width + j]);
                    let start = match source {
                        ThreatStart::Zero => 0,
                        ThreatStart::Output => 1,
                        ThreatStart::From(row) => row[j],
                    };
                    let sub = removed.iter().map(weight).fold(start, i16::wrapping_sub);
                    assert_eq!(value, added.iter().map(weight).fold(sub, i16::wrapping_add));
                }
            }
        }
    }
}
