use std::io::{self, Read};

use super::accumulator_layer_stacks::AccumulatorLayerStacks;
use super::dense_concat_tail::{FC1_IN, FC2_IN, Tail};
use super::layer_stacks::{LsSaturationCounts, read_layer_stack_buckets};
use super::layers::AffineTransform;
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    not(target_feature = "avx512f")
))]
use super::ls_l1_kernel::avx2_fused;
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx512f",
    target_feature = "avx512bw",
    any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
))]
use super::ls_l1_kernel::avx512;
#[cfg(feature = "nnue-threat")]
use super::threat_width::ThreatColumns;

pub(super) const DENSE_CONCAT_FT: usize = if cfg!(feature = "layerstacks-dense-concat-768x16x64") {
    768
} else if cfg!(feature = "layerstacks-dense-concat-1024x16x64") {
    1024
} else if cfg!(feature = "layerstacks-dense-concat-1536x16x64") {
    1536
} else if cfg!(feature = "layerstacks-dense-concat-2304x16x64") {
    2304
} else if cfg!(feature = "layerstacks-dense-concat-4096x16x64") {
    4096
} else if cfg!(feature = "layerstacks-dense-concat-6144x16x64") {
    6144
} else if cfg!(feature = "layerstacks-dense-concat-8192x16x64") {
    8192
} else {
    12288
};

pub(super) const fn is_supported_ft(width: usize) -> bool {
    matches!(width, 768 | 1024 | 1536 | 2304 | 4096 | 6144 | 8192 | 12288)
}

/// DenseConcat 後段の bucket。
#[derive(Clone)]
pub struct DenseConcatBucket<const L1: usize, const FC0_OUT: usize, const FC1_OUT: usize> {
    l1: AffineTransform<L1, FC0_OUT>,
    tail: Tail<FC1_OUT>,
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512bw",
        any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
    ))]
    fused_weights: Option<avx512::FusedWeights<L1>>,
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        not(target_feature = "avx512f")
    ))]
    fused_weights: Option<avx2_fused::FusedWeights<L1>>,
}

impl<const L1: usize, const FC0_OUT: usize, const FC1_OUT: usize>
    DenseConcatBucket<L1, FC0_OUT, FC1_OUT>
{
    pub(super) fn read<R: Read>(reader: &mut R) -> io::Result<Self> {
        const {
            assert!(is_supported_ft(L1));
            assert!(FC1_IN == 2 * FC0_OUT && FC2_IN == FC1_IN + 2 * FC1_OUT);
        }
        let l1 = AffineTransform::read(reader)?;
        Ok(Self {
            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw",
                any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
            ))]
            fused_weights: avx512::reorder::<L1, FC0_OUT, FC1_OUT>(&l1),
            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "avx2",
                not(target_feature = "avx512f")
            ))]
            fused_weights: avx2_fused::reorder(&l1),
            l1,
            tail: Tail::new(AffineTransform::read(reader)?, AffineTransform::read(reader)?),
        })
    }

    #[inline]
    pub(super) fn evaluate_accumulators_quantized<const QA: i16, const SHIFT: i32>(
        &self,
        acc: &AccumulatorLayerStacks<L1>,
        side: crate::types::Color,
        #[cfg(feature = "nnue-threat")] threat: ThreatColumns,
    ) -> i32 {
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx512f",
            target_feature = "avx512bw",
            any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
        ))]
        if avx512::supported::<L1, FC0_OUT, FC1_OUT>() {
            #[cfg(feature = "nnue-threat")]
            {
                let score = match threat {
                    ThreatColumns::Absent => None,
                    #[cfg(ls_merged_threat)]
                    ThreatColumns::Merged => {
                        self.propagate_merged_accumulators::<QA, SHIFT>(acc, side)
                    }
                    _ if threat.is_paired() => self
                        .propagate_accumulators_with_threat::<true, QA, SHIFT>(acc, side, threat),
                    _ => self
                        .propagate_accumulators_with_threat::<false, QA, SHIFT>(acc, side, threat),
                };
                if let Some(score) = score {
                    return score;
                }
            }
            return super::network_layer_stacks::with_combined_accumulators(
                acc,
                side,
                #[cfg(feature = "nnue-threat")]
                threat,
                |us, them| self.propagate_accumulators::<QA, SHIFT>(us, them),
            );
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            not(target_feature = "avx512f")
        ))]
        if let Some(weights) = &self.fused_weights {
            let (us, them) = (side as usize, (!side) as usize);
            #[cfg(feature = "nnue-threat")]
            let threats = threat.separate_rows(acc, [us, them]);
            #[cfg(not(feature = "nnue-threat"))]
            let threats: [&[i16]; 2] = [&[]; 2];
            #[cfg(feature = "nnue-threat")]
            let paired = threat.is_paired();
            #[cfg(not(feature = "nnue-threat"))]
            let paired = false;
            let fc0 = avx2_fused::propagate_l1::<L1, FC0_OUT, QA, SHIFT>(
                [acc.get(us), acc.get(them)],
                threats,
                paired,
                &self.l1,
                weights,
            );
            return self.propagate_from_l1(&fc0, None).0;
        }
        let transformed = super::network_layer_stacks::transform_accumulators::<L1, QA, SHIFT>(
            acc,
            side,
            #[cfg(feature = "nnue-threat")]
            threat,
        );
        self.propagate(&transformed.0)
    }

    /// fc_0 層を返す。
    pub fn l1(&self) -> &AffineTransform<L1, FC0_OUT> {
        &self.l1
    }

    /// 変換済みの FT 出力からスケーリング前の生スコアを計算する。
    #[inline]
    pub fn propagate(&self, input: &[u8; L1]) -> i32 {
        self.propagate_from_l1(&self.propagate_l1(input), None).0
    }

    #[inline]
    fn propagate_l1(&self, input: &[u8; L1]) -> [i32; FC0_OUT] {
        let mut fc0 = [0; FC0_OUT];
        self.l1.propagate_7bit(input, &mut fc0);
        fc0
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512bw",
        any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
    ))]
    #[inline]
    pub(super) fn propagate_accumulators<const QA: i16, const SHIFT: i32>(
        &self,
        us: &[i16; L1],
        them: &[i16; L1],
    ) -> i32 {
        let Some(weights) = &self.fused_weights else {
            return self.propagate(
                &super::layer_stacks::sqr_clipped_relu_new_quantized::<L1, QA, SHIFT>(us, them).0,
            );
        };
        let fc0 = avx512::propagate_l1::<L1, _, QA, SHIFT>(us, them, &self.l1, weights);
        self.propagate_from_l1(&fc0, None).0
    }

    #[cfg(all(
        ls_merged_threat,
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512bw",
        any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
    ))]
    #[inline]
    fn propagate_merged_accumulators<const QA: i16, const SHIFT: i32>(
        &self,
        acc: &AccumulatorLayerStacks<L1>,
        side: crate::types::Color,
    ) -> Option<i32> {
        let weights = self.fused_weights.as_ref()?;
        let fc0 = avx512::fused_paired::<L1, _, QA, SHIFT>(
            acc.get(side as usize),
            acc.get((!side) as usize),
            weights,
            &self.l1.biases,
        );
        Some(self.propagate_from_l1(&fc0, None).0)
    }

    #[cfg(all(
        feature = "nnue-threat",
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512bw",
        any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
    ))]
    #[inline]
    pub(super) fn propagate_accumulators_with_threat<
        const PAIRED: bool,
        const QA: i16,
        const SHIFT: i32,
    >(
        &self,
        acc: &AccumulatorLayerStacks<L1>,
        side: crate::types::Color,
        threat: ThreatColumns,
    ) -> Option<i32> {
        let (us, them) = (side as usize, (!side) as usize);
        let weights = self.fused_weights.as_ref()?;
        let [us_threat, them_threat] = threat.separate_rows(acc, [us, them]);
        let fc0 = avx512::fused_with_threat::<L1, _, PAIRED, QA, SHIFT>(
            acc.get(us),
            acc.get(them),
            us_threat,
            them_threat,
            weights,
            &self.l1.biases,
        );
        Some(self.propagate_from_l1(&fc0, None).0)
    }

    pub(super) fn propagate_counting_saturation(
        &self,
        input: &[u8; L1],
        counts: &mut LsSaturationCounts,
    ) -> i32 {
        self.propagate_from_l1(&self.propagate_l1(input), Some(counts)).0
    }

    #[inline]
    fn propagate_from_l1(
        &self,
        fc0: &[i32; FC0_OUT],
        counts: Option<&mut LsSaturationCounts>,
    ) -> (i32, i32) {
        let raw = if let Some(counts) = counts {
            let mut concat = [0; FC2_IN];
            let raw = self.tail.propagate(fc0, Some(&mut concat));
            let (c0, c1) = concat.split_at(FC1_IN);
            counts.l1_act_sat += c0.iter().filter(|&&v| v == 127).count() as u64;
            counts.l1_act_total += c0.len() as u64;
            counts.l2_act_sat += c1.iter().filter(|&&v| v == 127).count() as u64;
            counts.l2_act_total += c1.len() as u64;
            raw
        } else {
            self.tail.propagate(fc0, None)
        };
        // 学習側の整数参照実装と同じく、i32 を超える極端な重みでは wrap させる。
        let skip = fc0[FC0_OUT - 2].wrapping_sub(fc0[FC0_OUT - 1]);
        (raw.wrapping_add(skip), skip)
    }
}

/// DenseConcat 後段の bucket 集合。
#[derive(Clone)]
pub struct DenseConcatLayerStacks<const L1: usize, const FC0_OUT: usize, const FC1_OUT: usize> {
    /// ファイルに格納されている順の bucket。
    pub buckets: Box<[DenseConcatBucket<L1, FC0_OUT, FC1_OUT>]>,
}

impl<const L1: usize, const FC0_OUT: usize, const FC1_OUT: usize>
    DenseConcatLayerStacks<L1, FC0_OUT, FC1_OUT>
{
    pub(super) fn read<R: Read>(reader: &mut R, num_buckets: usize) -> io::Result<Self> {
        Ok(Self {
            buckets: read_layer_stack_buckets(reader, num_buckets, DenseConcatBucket::read)?,
        })
    }

    /// 指定 bucket のスケーリング前の生スコアを返す。
    #[inline]
    pub fn evaluate_raw(&self, bucket_index: usize, input: &[u8; L1]) -> i32 {
        self.buckets[bucket_index].propagate(input)
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn evaluate_raw_with_diagnostics(
        &self,
        bucket_index: usize,
        input: &[u8; L1],
    ) -> (i32, [i32; FC0_OUT], i32) {
        let bucket = &self.buckets[bucket_index];
        let fc0 = bucket.propagate_l1(input);
        let (raw, skip) = bucket.propagate_from_l1(&fc0, None);
        (raw, fc0, skip)
    }
}
