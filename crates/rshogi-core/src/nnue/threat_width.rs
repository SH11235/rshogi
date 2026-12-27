//! Threat accumulator の格納幅。

#[cfg(feature = "nnue-threat")]
#[cfg(any(
    feature = "threat-width-256",
    feature = "threat-width-512",
    feature = "threat-width-768",
    feature = "threat-width-2816",
    feature = "threat-width-3072"
))]
pub(crate) type ThreatAccumulation<const L1: usize> = [i16; width(0)];
#[cfg(not(any(
    feature = "threat-width-256",
    feature = "threat-width-512",
    feature = "threat-width-768",
    feature = "threat-width-2816",
    feature = "threat-width-3072"
)))]
pub(crate) type ThreatAccumulation<const L1: usize> = [i16; L1];

pub(crate) const fn width(l1: usize) -> usize {
    if cfg!(feature = "threat-width-256") {
        256
    } else if cfg!(feature = "threat-width-768") {
        768
    } else if cfg!(feature = "threat-width-512") {
        512
    } else if cfg!(feature = "threat-width-2816") {
        2816
    } else if cfg!(feature = "threat-width-3072") {
        3072
    } else {
        l1
    }
}

pub(crate) fn zero<const L1: usize>() -> ThreatAccumulation<L1> {
    [0; _]
}

#[inline]
pub(crate) fn value<const L1: usize>(threat: &ThreatAccumulation<L1>, column: usize) -> i16 {
    let half = L1 / 2;
    let local = column % half;
    let threat_half = threat.len().min(L1) / 2;
    if local < threat_half {
        threat[local + usize::from(column >= half) * threat_half]
    } else {
        0
    }
}

/// 評価に渡す累積値の Threat の有無と、列の持ち方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThreatColumns {
    /// Threat を使わない net。駒は列ごとの値。
    Absent,
    /// 駒と Threat をどちらも列ごとの値で持つ。
    Separate,
    /// 駒と Threat をどちらも 2 列ずつ組にして持つ (`ft_pair`)。
    #[cfg(ls_paired_columns)]
    Paired,
    /// 駒の累積値に Threat を足し込み、2 列ずつ組にして持つ (`ft_merged`)。
    #[cfg(ls_merged_threat)]
    Merged,
}

impl ThreatColumns {
    /// 評価のときに駒の累積値へ足す Threat の累積値。足すものが無ければ空。
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        any(
            not(target_feature = "avx512f"),
            all(
                target_feature = "avx512bw",
                any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
            )
        )
    ))]
    #[inline]
    pub(crate) fn separate_rows<const L1: usize>(
        self,
        acc: &super::accumulator_layer_stacks::AccumulatorLayerStacks<L1>,
        perspectives: [usize; 2],
    ) -> [&[i16]; 2] {
        match self {
            Self::Absent => [&[]; 2],
            #[cfg(ls_merged_threat)]
            Self::Merged => [&[]; 2],
            _ => perspectives.map(|p| &acc.get_threat(p)[..]),
        }
    }

    /// 累積値を 2 列ずつ組にして持つか。
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        any(
            not(target_feature = "avx512f"),
            all(
                target_feature = "avx512bw",
                any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
            )
        )
    ))]
    #[inline]
    pub(crate) fn is_paired(self) -> bool {
        match self {
            Self::Absent | Self::Separate => false,
            #[cfg(ls_paired_columns)]
            Self::Paired => true,
            #[cfg(ls_merged_threat)]
            Self::Merged => true,
        }
    }

    #[inline]
    pub(crate) fn separate(has_threat: bool) -> Self {
        if has_threat {
            Self::Separate
        } else {
            Self::Absent
        }
    }
}
