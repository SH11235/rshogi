//! LayerStacks の駒 FT 重み。ファイル上の i16 と同じ係数を保持する。

use super::accumulator::{IndexList, WeightBox};
use super::finny::apply_weight_changes_to_two;
use super::piece_list::PieceNumber;

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
pub(super) type PieceWeights = WeightBox<i16>;

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
#[derive(Clone)]
pub(super) enum PieceWeights {
    I16(WeightBox<i16>),
    I8(WeightBox<i8>),
    /// 2 列ずつ組にした i16 (`ft_pair`)。
    #[cfg(ls_paired_columns)]
    PairedI16(WeightBox<i16>),
    /// 2 列ずつ組にした i8 (`ft_pair`)。
    #[cfg(ls_paired_columns)]
    PairedI8(WeightBox<i8>),
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
impl From<super::accumulator::AlignedBox<i16>> for PieceWeights {
    fn from(weights: super::accumulator::AlignedBox<i16>) -> Self {
        Self::I16(weights.into())
    }
}

#[cfg(all(
    test,
    not(feature = "nnue-effect-bucket"),
    target_arch = "x86_64",
    target_feature = "avx2"
))]
impl PieceWeights {
    pub(super) fn make_mut(&mut self) -> &mut [i16] {
        match self {
            Self::I16(weights) => weights.make_mut(),
            _ => panic!("test requires unpacked FT weights"),
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
pub(super) const LANES: usize =
    if cfg!(all(target_feature = "avx512f", target_feature = "avx512bw")) {
        32
    } else {
        16
    };

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
fn can_pack(weights: &[i16]) -> bool {
    weights.iter().all(|&w| (-127..=127).contains(&w))
}

#[inline]
pub(super) fn select(weights: WeightBox<i16>) -> PieceWeights {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if can_pack(&weights)
        && let Ok(mut packed) = super::accumulator::AlignedBox::try_new_zeroed(weights.len())
    {
        for (dst, &src) in packed.iter_mut().zip(weights.iter()) {
            *dst = src as i8;
        }
        return PieceWeights::I8(packed.into());
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    let weights = PieceWeights::I16(weights);
    weights
}

/// 重みをプロセス間共有メモリへ移行する。
pub(super) fn share(weights: &mut PieceWeights, label: &str) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    match weights {
        PieceWeights::I16(weights) => weights.share(label),
        PieceWeights::I8(weights) => weights.share(&format!("{label} (int8)")),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI16(weights) => weights.share(&format!("{label} (paired)")),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI8(weights) => weights.share(&format!("{label} (paired int8)")),
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    weights.share(label);
}

/// 行を 2 列ずつ組にした形へ変換する。共有メモリへ移す前に呼ぶ。
#[cfg(ls_paired_columns)]
pub(super) fn pair(weights: &mut PieceWeights) {
    use super::ft_pair;
    let empty = PieceWeights::I8(super::accumulator::AlignedBox::new_zeroed(0).into());
    *weights = match std::mem::replace(weights, empty) {
        PieceWeights::I16(mut weights) => {
            ft_pair::pair_columns(weights.make_mut());
            PieceWeights::PairedI16(weights)
        }
        PieceWeights::I8(mut weights) => {
            debug_assert!(ft_pair::can_pair_rows(&weights));
            ft_pair::pair_rows(weights.make_mut());
            PieceWeights::PairedI8(weights)
        }
        paired => paired,
    };
}

pub(super) fn storage(weights: &PieceWeights) -> &'static str {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    match weights {
        PieceWeights::I8(_) => return "int8",
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI8(_) => return "int8",
        _ => {}
    }
    let _ = weights;
    "i16"
}

pub(super) fn coefficient(weights: &PieceWeights, index: usize) -> i16 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    match weights {
        PieceWeights::I16(weights) => weights[index],
        PieceWeights::I8(weights) => i16::from(weights[index]),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI16(weights) => super::ft_pair::column_value(weights, index),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI8(weights) => {
            i16::from(super::ft_pair::row_coefficient(weights, index))
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    {
        weights[index]
    }
}

pub(super) fn coefficients(weights: &PieceWeights) -> impl ExactSizeIterator<Item = i16> + '_ {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    let len = match weights {
        PieceWeights::I16(weights) => weights.len(),
        PieceWeights::I8(weights) => weights.len(),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI16(weights) => weights.len(),
        #[cfg(ls_paired_columns)]
        PieceWeights::PairedI8(weights) => weights.len(),
    };
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    let len = weights.len();
    (0..len).map(|index| coefficient(weights, index))
}

macro_rules! with_piece_weights {
    ($weights:expr, |$rows:ident| $body:expr) => {{
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        match &$weights {
            $crate::nnue::piece_weights::PieceWeights::I16(weights) => {
                let $rows: &[i16] = weights;
                $body
            }
            $crate::nnue::piece_weights::PieceWeights::I8(weights) => {
                let $rows: &[i8] = weights;
                $body
            }
            #[cfg(ls_paired_columns)]
            $crate::nnue::piece_weights::PieceWeights::PairedI16(weights) => {
                let $rows: &[i16] = weights;
                $body
            }
            #[cfg(ls_paired_columns)]
            $crate::nnue::piece_weights::PieceWeights::PairedI8(weights) => {
                let $rows = $crate::nnue::piece_weights::PairedI8::rows(weights);
                $body
            }
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let $rows: &[i16] = &$weights;
            $body
        }
    }};
}
pub(super) use with_piece_weights;

/// 2 列ずつ組にした i8 の行のバイト (`ft_pair`)。
#[cfg(ls_paired_columns)]
#[repr(transparent)]
pub(super) struct PairedI8(i8);

#[cfg(ls_paired_columns)]
impl PairedI8 {
    #[inline(always)]
    pub(super) fn rows(weights: &[i8]) -> &[Self] {
        // SAFETY: repr(transparent) なので、長さ・配置・有効な値が i8 のスライスと同じ。
        unsafe { std::slice::from_raw_parts(weights.as_ptr().cast(), weights.len()) }
    }
}

pub(super) trait PieceWeight: Sized {
    /// `packed` の行が 2 列ずつ組になっているか。
    #[cfg(ls_paired_columns)]
    const PAIRED: bool = false;

    fn unpacked(weights: &[Self]) -> &[i16];

    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    fn packed(weights: &[Self]) -> Option<&[i8]>;
}

impl PieceWeight for i16 {
    #[inline(always)]
    fn unpacked(weights: &[Self]) -> &[i16] {
        weights
    }

    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    #[inline(always)]
    fn packed(_: &[Self]) -> Option<&[i8]> {
        None
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
impl PieceWeight for i8 {
    #[inline(always)]
    fn unpacked(_: &[Self]) -> &[i16] {
        unreachable!("packed FT uses the int8 kernel");
    }

    #[inline(always)]
    fn packed(weights: &[Self]) -> Option<&[i8]> {
        Some(weights)
    }
}

#[cfg(ls_paired_columns)]
impl PieceWeight for PairedI8 {
    const PAIRED: bool = true;

    #[inline(always)]
    fn unpacked(_: &[Self]) -> &[i16] {
        unreachable!("packed FT uses the int8 kernel");
    }

    #[inline(always)]
    fn packed(weights: &[Self]) -> Option<&[i8]> {
        // SAFETY: repr(transparent) なので、長さ・配置・有効な値が i8 のスライスと同じ。
        Some(unsafe { std::slice::from_raw_parts(weights.as_ptr().cast(), weights.len()) })
    }
}

#[inline]
pub(super) fn refresh_with_diff<const L1: usize, W: PieceWeight>(
    cache: &mut [i16; L1],
    biases: Option<&[i16; L1]>,
    accumulation: &mut [i16; L1],
    weights: &[W],
    removed: &IndexList<{ PieceNumber::NB }>,
    added: &IndexList<{ PieceNumber::NB }>,
) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if let Some(weights) = W::packed(weights) {
        super::ft_packed8::refresh::<W, _>(cache, biases, accumulation, weights, removed, added);
        return;
    }
    apply_weight_changes_to_two::<L1>(
        cache,
        biases.map(|row| row.as_slice()),
        accumulation,
        W::unpacked(weights),
        removed,
        added,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed8_selection_preserves_coefficients() {
        use super::super::accumulator::AlignedBox;

        for (value, eligible) in [(-127, true), (128, false), (-128, false)] {
            let mut weights = AlignedBox::new_zeroed(3);
            weights.copy_from_slice(&[-1, 127, value]);
            let expected = weights.to_vec();
            let weights = select(weights.into());
            let packed = eligible && cfg!(all(target_arch = "x86_64", target_feature = "avx2"));
            assert_eq!(storage(&weights), if packed { "int8" } else { "i16" });
            assert_eq!(coefficient(&weights, 2), value);
            assert!(coefficients(&weights).eq(expected));
        }
    }
}
