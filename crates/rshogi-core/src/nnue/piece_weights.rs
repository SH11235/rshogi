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
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
impl From<super::accumulator::AlignedBox<i16>> for PieceWeights {
    fn from(weights: super::accumulator::AlignedBox<i16>) -> Self {
        Self::I16(weights.into())
    }
}

#[cfg(all(test, target_arch = "x86_64", target_feature = "avx2"))]
impl PieceWeights {
    pub(super) fn make_mut(&mut self) -> &mut [i16] {
        match self {
            Self::I16(weights) => weights.make_mut(),
            Self::I8(_) => panic!("test requires unpacked FT weights"),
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

#[cfg(any(test, all(target_arch = "x86_64", target_feature = "avx2")))]
fn can_pack(weights: &[i16]) -> bool {
    weights.iter().all(|&w| (-127..=127).contains(&w))
}

#[inline]
pub(super) fn select(mut weights: WeightBox<i16>, share_label: Option<&str>) -> PieceWeights {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if can_pack(&weights)
        && let Ok(mut packed) = super::accumulator::AlignedBox::try_new_zeroed(weights.len())
    {
        for (dst, &src) in packed.iter_mut().zip(weights.iter()) {
            *dst = src as i8;
        }
        let mut packed: WeightBox<i8> = packed.into();
        if let Some(label) = share_label {
            packed.share(&format!("{label} (int8)"));
        }
        // Linux では共有できるまで i16 を保持し、共有に失敗したら i8 を先に解放する。
        #[cfg(target_os = "linux")]
        let keep_packed = share_label.is_none() || packed.is_shared();
        #[cfg(not(target_os = "linux"))]
        let keep_packed = true;
        if keep_packed {
            return PieceWeights::I8(packed);
        }
    }
    if let Some(label) = share_label {
        weights.share(label);
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    let weights = PieceWeights::I16(weights);
    weights
}

pub(super) fn storage(weights: &PieceWeights) -> &'static str {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if matches!(weights, PieceWeights::I8(_)) {
        return "int8";
    }
    let _ = weights;
    "i16"
}

pub(super) fn coefficient(weights: &PieceWeights, index: usize) -> i16 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    match weights {
        PieceWeights::I16(weights) => weights[index],
        PieceWeights::I8(weights) => i16::from(weights[index]),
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
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let $rows: &[i16] = &$weights;
            $body
        }
    }};
}
pub(super) use with_piece_weights;

pub(super) trait PieceWeight: Sized {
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
        super::ft_packed8::refresh(cache, biases, accumulation, weights, removed, added);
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
    fn packed8_eligibility_requires_in_range_weights() {
        assert!(can_pack(&[-127, -1, 0, 1, 127]));
        for weight in [-128, 128, i16::MIN, i16::MAX] {
            assert!(!can_pack(&[0, 126, weight]), "weight {weight}");
        }
    }

    #[test]
    fn packed8_selection_preserves_coefficients() {
        use super::super::accumulator::AlignedBox;

        for (value, eligible) in [(-127, true), (128, false), (-128, false)] {
            let mut weights = AlignedBox::new_zeroed(3);
            weights.copy_from_slice(&[-1, 127, value]);
            let expected = weights.to_vec();
            let weights = select(weights.into(), None);
            let packed = eligible && cfg!(all(target_arch = "x86_64", target_feature = "avx2"));
            assert_eq!(storage(&weights), if packed { "int8" } else { "i16" });
            assert_eq!(coefficient(&weights, 2), value);
            assert!(coefficients(&weights).eq(expected));
        }
    }
}
