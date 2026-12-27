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

#[cfg(all(
    feature = "nnue-threat",
    any(test, feature = "layerstack-arch"),
    target_feature = "avx512bw",
    target_feature = "avx512f",
    not(feature = "nnue-psqt"),
    not(feature = "nnue-effect-bucket")
))]
pub(super) fn try_update_chain<const W: usize, const N: usize>(
    weights: &[i8],
    source: &[i16; W],
    output: &mut [i16; W],
    removed: &IndexList<N>,
    added: &IndexList<N>,
    budget: usize,
) -> bool {
    let mut sub = [std::ptr::null(); N];
    let mut add = sub;
    for (slot, x) in sub.iter_mut().zip(removed.iter()) {
        *slot = row(weights, W, x).as_ptr();
    }
    let mut nr = removed.len();
    let mut na = 0;
    // 同じ行の削除と追加を一対ずつ相殺する。加減算は i16 の wrapping。
    for x in added.iter() {
        let y = row(weights, W, x).as_ptr();
        if let Some(j) = sub[..nr].iter().position(|&v| v == y) {
            nr -= 1;
            sub[j] = sub[nr];
        } else {
            add[na] = y;
            na += 1;
        }
    }
    if nr + na > budget {
        return false;
    }
    apply_tiles::<8>(Some(source), output, None, &sub[..nr], &add[..na]);
    true
}

#[cfg(all(
    feature = "nnue-threat",
    any(test, feature = "layerstack-arch"),
    target_feature = "avx512bw",
    target_feature = "avx512f",
    not(feature = "nnue-psqt"),
    not(feature = "nnue-effect-bucket")
))]
#[cfg(test)]
#[test]
fn cancellation_respects_multiplicity_and_budget() {
    const W: usize = 256;
    let mut weights = [127i8; W * 3];
    weights[W..2 * W].fill(-128);
    let mut removed = IndexList::<4>::new();
    let mut added = IndexList::<4>::new();
    removed.extend([0, 1, 1]);
    added.extend([1, 2, 0]);
    let source = [i16::MAX; W];
    let mut output = [0; W];
    assert!(!try_update_chain(&weights, &source, &mut output, &removed, &added, 1));
    assert_eq!(output, [0; W]);
    assert!(try_update_chain(&weights, &source, &mut output, &removed, &added, 2));
    assert_eq!(output, [i16::MAX.wrapping_add(255); W]);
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

// 利きの差分が多いときは呼び出し側で行ごとに処理し、一時配列を小さく保つ。
#[cfg(all(feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
const THREAT_ROWS: usize = 16;

#[cfg(all(feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
#[inline]
pub(super) fn can_tile_threat(removed: usize, added: usize) -> bool {
    removed <= THREAT_ROWS && added <= THREAT_ROWS && removed + added != 0
}

#[cfg(all(feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
#[inline]
pub(super) fn update_threat<const N: usize>(
    weights: &[i8],
    source: &[i16],
    output: &mut [i16],
    removed: &IndexList<N>,
    added: &IndexList<N>,
) {
    let pointers = |indices: &IndexList<N>| {
        let mut rows = [std::ptr::null(); THREAT_ROWS];
        for (slot, index) in rows.iter_mut().zip(indices.iter()) {
            *slot = row(weights, output.len(), index).as_ptr();
        }
        rows
    };
    let sub = pointers(removed);
    let add = pointers(added);
    apply_tiles::<8>(Some(source), output, None, &sub[..removed.len()], &add[..added.len()]);
}

#[cfg(all(test, feature = "nnue-runtime-dimensions", feature = "nnue-threat"))]
#[test]
fn threat_tiles_match_wrapping_updates() {
    assert!(!can_tile_threat(0, 0));
    assert!(!can_tile_threat(THREAT_ROWS + 1, 0));
    assert!(can_tile_threat(THREAT_ROWS, THREAT_ROWS));
    let mut removed = IndexList::<THREAT_ROWS>::new();
    let mut added = IndexList::<THREAT_ROWS>::new();
    for i in 0..THREAT_ROWS {
        assert!(removed.push(i % 3));
        assert!(added.push(3 + i % 2));
    }
    for width in [8, 256, 512, 768, 1536, 1552] {
        let weights: Vec<i8> = (0..5 * width).map(|i| (i * 71 + i / width * 13) as i8).collect();
        let source = vec![i16::MAX; width];
        let mut actual = vec![0; width];
        update_threat(&weights, &source, &mut actual, &removed, &added);
        for (j, value) in actual.into_iter().enumerate() {
            let weight = |i: usize| i16::from(weights[i * width + j]);
            let sub = removed.iter().map(weight).fold(source[j], i16::wrapping_sub);
            assert_eq!(value, added.iter().map(weight).fold(sub, i16::wrapping_add));
        }
    }
}
