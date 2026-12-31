//! LayerStacks の FT を、2 列ずつ組にして加減算する。
//!
//! i8 の重みを i16 へ符号拡張して足すと、列の数だけ拡張が要る。ここでは連続する `2 * LANES` 列を
//! 1 組とし、前半の列 `x` と後半の列 `y` を次の形で持つ。
//!
//! - 重みの行: i16 の `x + 256 * y`。i8 の 2 列分と同じ大きさなので、行の長さは変わらない。
//! - 累積値: 前半の位置に `x + 256 * y`、後半の位置に `y` (どちらも i16 の wrapping 演算)。
//!
//! 行を足すときは、読み込んだ i16 をそのまま前半に足し、`x + 256 * y` を 256 で割って丸めた `y` を
//! 後半に足す。符号拡張 2 回が丸め 1 回で済む。`|x| <= 127` なら丸めた値は必ず `y` になり、
//! `y >= -127` なら `x + 256 * y` は i16 に収まる。
//!
//! どちらの表現も加減算について線形なので、累積値の写し・差分・Finny キャッシュは表現を意識しない。
//! 列ごとの値が要るのは出力変換だけで、`前半 - 256 * 後半` が `x` になる。

use super::piece_weights::LANES;
use super::threat_width::width as threat_width;

#[cfg(not(all(target_feature = "avx512f", target_feature = "avx512bw")))]
use std::arch::x86_64::{
    __m256i as Vector, _mm256_add_epi16 as add_i16, _mm256_loadu_si256 as load,
    _mm256_mulhrs_epi16 as mulhrs, _mm256_set1_epi16 as splat, _mm256_storeu_si256 as store,
    _mm256_sub_epi16 as sub_i16,
};
#[cfg(all(target_feature = "avx512f", target_feature = "avx512bw"))]
use std::arch::x86_64::{
    __m512i as Vector, _mm512_add_epi16 as add_i16, _mm512_loadu_si512 as load,
    _mm512_mulhrs_epi16 as mulhrs, _mm512_set1_epi16 as splat, _mm512_storeu_si512 as store,
    _mm512_sub_epi16 as sub_i16,
};

/// 1 組の列数。
const GROUP: usize = 2 * LANES;

/// 出力変換が読む各視点の半分 (駒は L1 / 2、Threat は幅 / 2) を組がまたがず、
/// Threat の行を 8 レジスタ単位で過不足なく処理できる幅か。
pub(super) const fn supported<const L1: usize>() -> bool {
    L1 != 0
        && L1.is_multiple_of(2 * GROUP)
        && threat_width(L1) != 0
        && threat_width(L1).is_multiple_of(8 * LANES)
}

/// i8 の行を組の形にできる値だけか。
pub(super) fn can_pair_rows(rows: &[i8]) -> bool {
    rows.len().is_multiple_of(GROUP) && !rows.contains(&i8::MIN)
}

/// i8 の行を組の形に並べ替える。`can_pair_rows` を満たすこと。
pub(super) fn pair_rows(rows: &mut [i8]) {
    for group in rows.as_chunks_mut::<GROUP>().0 {
        let columns = *group;
        let (low, high) = columns.split_at(LANES);
        for ((pair, &x), &y) in group.as_chunks_mut::<2>().0.iter_mut().zip(low).zip(high) {
            *pair = (i16::from(x) + (i16::from(y) << 8)).to_le_bytes().map(|b| b as i8);
        }
    }
}

/// i16 の値 (累積値・bias・i16 のままの行) を組の形にする。
pub(super) fn pair_columns(values: &mut [i16]) {
    for group in values.as_chunks_mut::<GROUP>().0 {
        let (low, high) = group.split_at_mut(LANES);
        for (x, &mut y) in low.iter_mut().zip(high) {
            *x = x.wrapping_add(y << 8);
        }
    }
}

/// 組の形の i16 の値を、列ごとの値に戻す。
#[inline]
pub(super) fn unpair_columns(values: &mut [i16]) {
    for group in values.as_chunks_mut::<GROUP>().0 {
        let (low, high) = group.split_at_mut(LANES);
        for (x, &mut y) in low.iter_mut().zip(high) {
            *x = x.wrapping_sub(y << 8);
        }
    }
}

/// `index` の列と、同じ組の相手の列の位置。
fn partner(index: usize) -> (usize, bool) {
    let high = index % GROUP >= LANES;
    (if high { index - LANES } else { index }, high)
}

/// 組の形にした i8 の行から、元の並びで `index` 番目の重みを返す。
pub(super) fn row_coefficient(rows: &[i8], index: usize) -> i8 {
    let (low, high) = partner(index);
    let pair = low / GROUP * GROUP + low % GROUP * 2;
    let [x, y] = [rows[pair], rows[pair + 1]];
    // 上位バイトには、x が負のときの桁借りが入っている。
    if high {
        y.wrapping_add(i8::from(x < 0))
    } else {
        x
    }
}

/// 組の形にした i16 の値から、元の並びで `index` 番目の値を返す。
pub(super) fn column_value(values: &[i16], index: usize) -> i16 {
    let (low, high) = partner(index);
    if high {
        values[index]
    } else {
        values[low].wrapping_sub(values[low + LANES] << 8)
    }
}

/// 行を適用する前の累積値。
#[derive(Clone, Copy)]
pub(super) enum Start<'a> {
    Zero,
    Output,
    From(&'a [i16]),
}

/// `values` に行を足す (`ADD` が偽なら引く)。
///
/// # Safety
/// cfg の SIMD 命令が使えて、各行に `offset` から `REGS * LANES` 要素があること。
#[cfg(ls_merged_threat)]
#[inline(always)]
unsafe fn add_rows<'r, const REGS: usize, const ADD: bool>(
    values: &mut [Vector; REGS],
    offset: usize,
    rows: impl Iterator<Item = &'r [i8]>,
) {
    for row in rows {
        let row = &row[offset..][..REGS * LANES];
        // SAFETY: 命令は呼び出し元が保証する。行は検査済みの REGS * LANES バイトで、
        // LANES * 2 バイトずつ REGS / 2 回、非整列で読む。
        unsafe {
            let round = splat(128);
            for (i, [low, high]) in values.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let pair = load(row.as_ptr().add(i * GROUP).cast());
                let y = mulhrs(pair, round);
                if ADD {
                    *low = add_i16(*low, pair);
                    *high = add_i16(*high, y);
                } else {
                    *low = sub_i16(*low, pair);
                    *high = sub_i16(*high, y);
                }
            }
        }
    }
}

/// `start` から `removed` の行を引き、`added` の行を足した値を `output` (と `second`) に書く。
///
/// `REGS` 本のレジスタに載る列ごとに全部の行を処理する。`output` の長さは `REGS * LANES` の倍数で、
/// 各行と `second` はそれと同じ長さであること。
#[inline(always)]
pub(super) fn apply<'r, const REGS: usize>(
    start: Start<'_>,
    output: &mut [i16],
    mut second: Option<&mut [i16]>,
    removed: impl Iterator<Item = &'r [i8]> + Clone,
    added: impl Iterator<Item = &'r [i8]> + Clone,
) {
    const { assert!(REGS != 0 && REGS.is_multiple_of(2)) };
    let tile = REGS * LANES;
    let width = output.len();
    assert!(width.is_multiple_of(tile));
    assert!(second.as_ref().is_none_or(|row| row.len() == width));
    if let Start::From(source) = start {
        assert_eq!(source.len(), width);
    }
    for offset in (0..width).step_by(tile) {
        // SAFETY: cfg が使用する SIMD 命令を保証する。offset + tile <= width で、累積値の配列は
        // どれも width 要素。行は tile バイトの部分スライスを境界検査つきで作り、LANES * 2 バイトずつ
        // REGS / 2 回読む。すべて非整列の load/store を使う。
        unsafe {
            let round = splat(128);
            let read = |source: &[i16]| -> [Vector; REGS] {
                std::array::from_fn(|i| load(source.as_ptr().add(offset + i * LANES).cast()))
            };
            let mut values = match start {
                Start::Zero => [splat(0); REGS],
                Start::Output => read(output),
                Start::From(source) => read(source),
            };
            // `Chain` は for 文より for_each の方が行ごとの分岐が少ない。
            removed.clone().for_each(|row| {
                let row = &row[offset..][..tile];
                for (i, [low, high]) in values.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let pair = load(row.as_ptr().add(i * GROUP).cast());
                    *low = sub_i16(*low, pair);
                    *high = sub_i16(*high, mulhrs(pair, round));
                }
            });
            added.clone().for_each(|row| {
                let row = &row[offset..][..tile];
                for (i, [low, high]) in values.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let pair = load(row.as_ptr().add(i * GROUP).cast());
                    *low = add_i16(*low, pair);
                    *high = add_i16(*high, mulhrs(pair, round));
                }
            });
            for (i, value) in values.into_iter().enumerate() {
                store(output.as_mut_ptr().add(offset + i * LANES).cast(), value);
                if let Some(second) = second.as_deref_mut() {
                    store(second.as_mut_ptr().add(offset + i * LANES).cast(), value);
                }
            }
        }
    }
}

/// 駒だけの値を Finny キャッシュに保存し、同じタイルに利きを加えて探索用の累積値を出力する。
#[cfg(ls_merged_threat)]
#[inline(always)]
pub(super) fn refresh_joined<'r>(
    cache: &mut [i16],
    bias: Option<&[i16]>,
    output: &mut [i16],
    removed: impl Iterator<Item = &'r [i8]> + Clone,
    added: impl Iterator<Item = &'r [i8]> + Clone,
    threats: impl Iterator<Item = &'r [i8]> + Clone,
) {
    const REGS: usize = 16;
    assert!(cache.len() == 1536 && output.len() == 1536 && bias.is_none_or(|b| b.len() == 1536));
    for offset in (0..1536).step_by(REGS * LANES) {
        // SAFETY: 1536 は 16 * LANES の倍数。キャッシュ、出力、バイアスの長さは上で検査済み。
        // 重み行は add_rows で検査し、すべて非整列の load/store を使う。
        unsafe {
            let src = bias.unwrap_or(cache);
            let mut values: [Vector; REGS] =
                std::array::from_fn(|i| load(src.as_ptr().add(offset + i * LANES).cast()));
            add_rows::<REGS, false>(&mut values, offset, removed.clone());
            add_rows::<REGS, true>(&mut values, offset, added.clone());
            for (i, &value) in values.iter().enumerate() {
                store(cache.as_mut_ptr().add(offset + i * LANES).cast(), value);
            }
            add_rows::<REGS, true>(&mut values, offset, threats.clone());
            for (i, &value) in values.iter().enumerate() {
                store(output.as_mut_ptr().add(offset + i * LANES).cast(), value);
            }
        }
    }
}

/// 玉の移動で使う `replace` のレジスタの本数。累積値と作業中のキャッシュで 2 倍を使う。
#[cfg(ls_merged_threat)]
pub(super) const REPLACE_REGS: usize = if LANES == 32 { 8 } else { 4 };

/// 移動前後の玉の位置のキャッシュ `caches` を更新しながら、`source` の駒の寄与を差し替えて
/// `threats` の行を適用した値を `output` に書く。
///
/// `biases` があるキャッシュは、その値から作り直す。行の組はどれも `(引く行, 足す行)`。
#[cfg(ls_merged_threat)]
#[inline(always)]
pub(super) fn replace<'r, const REGS: usize>(
    source: &[i16],
    output: &mut [i16],
    caches: [&mut [i16]; 2],
    biases: [Option<&[i16]>; 2],
    pieces: [(impl Iterator<Item = &'r [i8]> + Clone, impl Iterator<Item = &'r [i8]> + Clone); 2],
    threats: (impl Iterator<Item = &'r [i8]> + Clone, impl Iterator<Item = &'r [i8]> + Clone),
) {
    const { assert!(REGS != 0 && REGS.is_multiple_of(2)) };
    let tile = REGS * LANES;
    let width = output.len();
    assert!(width.is_multiple_of(tile) && source.len() == width);
    assert!(caches.iter().all(|cache| cache.len() == width));
    assert!(biases.iter().flatten().all(|bias| bias.len() == width));
    let [old_cache, new_cache] = caches;
    let [(old_removed, old_added), (new_removed, new_added)] = pieces;
    // 駒の差分も初期化もないキャッシュは、読み出した値をそのまま使う。
    let dirty = [
        biases[0].is_some()
            || old_removed.size_hint().1 != Some(0)
            || old_added.size_hint().1 != Some(0),
        biases[1].is_some()
            || new_removed.size_hint().1 != Some(0)
            || new_added.size_hint().1 != Some(0),
    ];
    for offset in (0..width).step_by(tile) {
        // SAFETY: cfg が使用する SIMD 命令を保証する。offset + tile <= width で、累積値の配列は
        // どれも width 要素。行の読み込みは add_rows が検査する。すべて非整列の load/store を使う。
        unsafe {
            let read = |source: &[i16]| -> [Vector; REGS] {
                std::array::from_fn(|i| load(source.as_ptr().add(offset + i * LANES).cast()))
            };
            let write = |target: &mut [i16], values: &[Vector; REGS]| {
                for (i, &value) in values.iter().enumerate() {
                    store(target.as_mut_ptr().add(offset + i * LANES).cast(), value);
                }
            };
            let mut values = read(source);
            let mut cached = read(biases[0].unwrap_or(old_cache));
            if dirty[0] {
                add_rows::<REGS, false>(&mut cached, offset, old_removed.clone());
                add_rows::<REGS, true>(&mut cached, offset, old_added.clone());
                write(old_cache, &cached);
            }
            for (value, &old) in values.iter_mut().zip(&cached) {
                *value = sub_i16(*value, old);
            }
            cached = read(biases[1].unwrap_or(new_cache));
            if dirty[1] {
                add_rows::<REGS, false>(&mut cached, offset, new_removed.clone());
                add_rows::<REGS, true>(&mut cached, offset, new_added.clone());
                write(new_cache, &cached);
            }
            for (value, &new) in values.iter_mut().zip(&cached) {
                *value = add_i16(*value, new);
            }
            add_rows::<REGS, false>(&mut values, offset, threats.0.clone());
            add_rows::<REGS, true>(&mut values, offset, threats.1.clone());
            write(output, &values);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(ls_merged_threat)]
    #[test]
    fn replace_handles_unchanged_and_reinitialized_caches() {
        const WIDTH: usize = 2 * REPLACE_REGS * LANES;
        let source = [71; WIDTH];
        let bias = [5; WIDTH];
        let row = [1_i8; WIDTH];
        // 移動前後それぞれについて、変更なし、初期化のみ、削除のみ、追加のみを組み合わせる。
        for old in 0..4 {
            for new in 0..4 {
                let mut before = [17; WIDTH];
                let mut after = [29; WIDTH];
                let mut output = [0; WIDTH];
                let rows = |enabled: bool| enabled.then_some(row.as_slice()).into_iter();
                let changes = |state| (rows(state == 2), rows(state == 3));
                let biases = [old, new].map(|state| (state == 1).then_some(bias.as_slice()));
                let mut expected = [before, after];
                for (i, state) in [old, new].into_iter().enumerate() {
                    let (removed, added) = changes(state);
                    apply::<REPLACE_REGS>(
                        biases[i].map_or(Start::Output, Start::From),
                        &mut expected[i],
                        None,
                        removed,
                        added,
                    );
                }
                replace::<REPLACE_REGS>(
                    &source,
                    &mut output,
                    [&mut before, &mut after],
                    biases,
                    [changes(old), changes(new)],
                    (rows(false), rows(false)),
                );
                assert_eq!([before, after], expected);
                assert_eq!(output, std::array::from_fn(|i| source[i] - before[i] + after[i]));
            }
        }
    }

    #[cfg(all(
        ls_merged_threat,
        target_feature = "avx512f",
        target_feature = "avx512bw"
    ))]
    #[test]
    fn joined_refresh_keeps_only_piece_rows_in_cache() {
        const WIDTH: usize = 1536;
        let mut rows: Vec<i8> = (0..68 * WIDTH)
            .map(|i| (((i * 113 + i / WIDTH) % 255) as i16 - 127) as i8)
            .collect();
        pair_rows(&mut rows);
        let rows = rows.as_chunks::<WIDTH>().0;
        let bias: [i16; WIDTH] = std::array::from_fn(|i| (i as i16).wrapping_mul(30103));
        let mut expected = [i16::MAX; WIDTH];
        let mut cache = expected;
        // 初回は bias から、以降は前回の駒キャッシュから開始する。
        for (step, count) in [64, 1, 0, 63].into_iter().enumerate() {
            let initial = (step == 0).then_some(bias.as_slice());
            let removed = rows[..step].iter().map(|r| r.as_slice());
            let added = rows[step..4].iter().map(|r| r.as_slice());
            let threats = rows[4..4 + count].iter().map(|r| r.as_slice());
            let mut output = [0; WIDTH];
            refresh_joined(
                &mut cache,
                initial,
                &mut output,
                removed.clone(),
                added.clone(),
                threats.clone(),
            );
            apply::<8>(
                initial.map_or(Start::Output, Start::From),
                &mut expected,
                None,
                removed,
                added,
            );
            assert_eq!(cache, expected);
            let mut combined = expected;
            apply::<16>(Start::Output, &mut combined, None, std::iter::empty(), threats);
            assert_eq!(output, combined);
        }
    }

    #[test]
    fn paired_rows_match_scalar_columns() {
        const WIDTH: usize = 16 * LANES;
        // 組の前半・後半の列に -127..=127 の全組合せが現れる行数。
        let rows = (255 * 255_usize).div_ceil(WIDTH / 2);
        let mut plain = vec![0i8; rows * WIDTH];
        for (i, group) in plain.as_chunks_mut::<GROUP>().0.iter_mut().enumerate() {
            for lane in 0..LANES {
                let n = i * LANES + lane;
                group[lane] = ((n % 255) as i32 - 127) as i8;
                group[lane + LANES] = ((n / 255 % 255) as i32 - 127) as i8;
            }
        }
        assert!(can_pair_rows(&plain));
        let mut paired = plain.clone();
        pair_rows(&mut paired);
        for (i, &w) in plain.iter().enumerate() {
            assert_eq!(row_coefficient(&paired, i), w, "{i}");
        }

        let source: Vec<i16> = (0..WIDTH).map(|i| (i as i16).wrapping_mul(20_011)).collect();
        let mut encoded = source.clone();
        pair_columns(&mut encoded);
        for (i, &x) in source.iter().enumerate() {
            assert_eq!(column_value(&encoded, i), x);
        }
        let row = |rows: &'static [i8], i: usize| &rows[i * WIDTH..][..WIDTH];
        let (plain, paired): (&[i8], &[i8]) = (plain.leak(), paired.leak());
        for i in 0..rows - 3 {
            let scalar = |start: i16, column: usize| {
                let w = |r: usize| i16::from(row(plain, r)[column]);
                start.wrapping_sub(w(i)).wrapping_sub(w(i + 1)).wrapping_add(w(i + 2))
            };
            let removed = [i, i + 1].into_iter().map(|r| row(paired, r));
            let added = [i + 2].into_iter().map(|r| row(paired, r));
            for start in [Start::Zero, Start::Output, Start::From(&encoded)] {
                let mut output = encoded.clone();
                let mut second = vec![0; WIDTH];
                apply::<8>(start, &mut output, Some(&mut second), removed.clone(), added.clone());
                assert_eq!(output, second);
                unpair_columns(&mut output);
                for (column, &value) in output.iter().enumerate() {
                    let start = if matches!(start, Start::Zero) {
                        0
                    } else {
                        source[column]
                    };
                    assert_eq!(value, scalar(start, column), "row {i}, column {column}");
                }
            }
        }
    }

    #[test]
    fn minimum_weight_is_not_paired() {
        let mut rows = [0; GROUP];
        assert!(can_pair_rows(&rows));
        rows[GROUP - 1] = i8::MIN;
        assert!(!can_pair_rows(&rows));
    }
}
