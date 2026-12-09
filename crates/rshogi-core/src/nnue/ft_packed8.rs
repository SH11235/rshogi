//! SIMD で駒 FT の i8 行を符号拡張し、i16 の累積値に加減算する。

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
use super::piece_weights::LANES;

#[inline(always)]
fn row(weights: &[i8], width: usize, index: usize) -> &[i8] {
    let offset = index.checked_mul(width).expect("FT row offset overflow");
    &weights[offset..][..width]
}

#[inline(always)]
pub(super) fn update<const R: usize, const A: usize>(
    weights: &[i8],
    source: Option<&[i16]>,
    output: &mut [i16],
    removed: [usize; R],
    added: [usize; A],
) {
    let width = output.len();
    let removed = removed.map(|index| row(weights, width, index).as_ptr());
    let added = added.map(|index| row(weights, width, index).as_ptr());
    apply_tiles::<1>(source, output, None, &removed, &added);
}

#[inline]
pub(super) fn refresh<const W: usize>(
    cache: &mut [i16; W],
    biases: Option<&[i16; W]>,
    output: &mut [i16; W],
    weights: &[i8],
    removed: &IndexList<{ PieceNumber::NB }>,
    added: &IndexList<{ PieceNumber::NB }>,
) {
    let pointers = |indices: &IndexList<{ PieceNumber::NB }>| {
        let mut rows = [std::ptr::null(); PieceNumber::NB];
        for (slot, index) in rows.iter_mut().zip(indices.iter()) {
            *slot = row(weights, W, index).as_ptr();
        }
        rows
    };
    let sub = pointers(removed);
    let add = pointers(added);
    let removed = &sub[..removed.len()];
    let added = &add[..added.len()];
    let biases = biases.map(|row| row.as_slice());
    if W.is_multiple_of(LANES * 8) {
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
