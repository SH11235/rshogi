//! Runtime-dimension LayerStacks inference for `edition-universal`.

use std::io::{self, Read, Seek, SeekFrom};

use super::accumulator::{
    AlignedBox, DirtyPiece, IndexList, MAX_ACTIVE_FEATURES, MAX_CHANGED_FEATURES, WeightBox,
};
use super::bona_piece::{BonaPiece, FE_END};
use super::bona_piece_effect_bucket::EffectBucketConfig;
use super::bucket_spec::BucketRouting;
use super::constants::{
    DEFAULT_NUM_BUCKETS, FV_SCALE_HALFKA, MAX_ARCH_LEN, MAX_LAYER_STACK_BUCKETS,
    NNUE_VERSION_HALFKA, NNUE_VERSION_LAYERSTACK_NUM_BUCKETS,
};
use super::dynamic_halfkx::{DynamicAffine, require_remaining_bytes};
use super::effect_bucket_features::append_active_effect_bucket;
use super::features::{
    FeatureSet as FeatureSetTrait, HalfKPFeatureSet, HalfKaHmMergedFeatureSet,
    HalfKaHmSplitFeatureSet, HalfKaMergedFeatureSet, HalfKaSplitFeatureSet,
};
use super::layer_stacks::FtQuantization;
use super::layers::padded_input;
use super::leb128::read_layer_stacks_ft_i16;
use super::ls_feature_spec::{
    HalfKaHmMergedSpec, HalfKaHmSplitSpec, HalfKaMergedSpec, HalfKaSplitSpec, HalfKpSpec,
    LsFeatureSpec,
};
use super::net_delta::{NetCoefficientId, NetTensorKind, NetTensorShape, add_i16_delta};
use super::network::{
    LayerStackBucketMode, compute_layer_stack_progresskpabs_bucket_index, get_fv_scale_override,
    get_layer_stack_bucket_mode, get_layer_stack_progress_buckets,
    get_layer_stack_progress_kpabs_weights, parse_fv_scale_from_arch,
};
use super::network_layer_stacks::compute_layer_stack_kingrank9_bucket_index;
use super::piece_list::PieceNumber;
use super::piece_weights::{self, PieceWeight, PieceWeights, with_piece_weights};
use super::spec::{
    Activation, ArchitectureSpec, FeatureSet, detect_layer_stacks_feature, parse_arch_dimensions,
    parse_effect_bucket_config, parse_feature_input_dimensions,
    validate_layer_stacks_architecture_header, validate_layer_stacks_dimensions,
};
use super::stats::{count_refresh, count_update};
use crate::position::Position;
use crate::types::{Color, Square, Value};

const STACK_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeLsFeature {
    HalfKP,
    HalfKaHmMerged,
    HalfKaSplit,
    HalfKaMerged,
    HalfKaHmSplit,
    EffectBucket(EffectBucketConfig),
}

impl RuntimeLsFeature {
    fn dimensions(self) -> usize {
        match self {
            Self::HalfKP => HalfKPFeatureSet::DIMENSIONS,
            Self::HalfKaHmMerged => HalfKaHmMergedFeatureSet::DIMENSIONS,
            Self::HalfKaSplit => HalfKaSplitFeatureSet::DIMENSIONS,
            Self::HalfKaMerged => HalfKaMergedFeatureSet::DIMENSIONS,
            Self::HalfKaHmSplit => HalfKaHmSplitFeatureSet::DIMENSIONS,
            Self::EffectBucket(config) => config.dimensions(),
        }
    }

    fn active(self, pos: &Position, perspective: Color) -> IndexList<MAX_ACTIVE_FEATURES> {
        match self {
            Self::HalfKP => HalfKPFeatureSet::collect_active_indices(pos, perspective),
            Self::HalfKaHmMerged => {
                HalfKaHmMergedFeatureSet::collect_active_indices(pos, perspective)
            }
            Self::HalfKaSplit => HalfKaSplitFeatureSet::collect_active_indices(pos, perspective),
            Self::HalfKaMerged => HalfKaMergedFeatureSet::collect_active_indices(pos, perspective),
            Self::HalfKaHmSplit => {
                HalfKaHmSplitFeatureSet::collect_active_indices(pos, perspective)
            }
            Self::EffectBucket(config) => {
                let mut active = IndexList::new();
                append_active_effect_bucket(pos, config, perspective, &mut active);
                active
            }
        }
    }

    fn changed(
        self,
        dirty: &DirtyPiece,
        perspective: Color,
        pos: &Position,
    ) -> Option<(IndexList<MAX_CHANGED_FEATURES>, IndexList<MAX_CHANGED_FEATURES>)> {
        let king_sq = pos.king_square(perspective);
        match self {
            Self::HalfKP => {
                Some(HalfKPFeatureSet::collect_changed_indices(dirty, perspective, king_sq))
            }
            Self::HalfKaHmMerged => {
                Some(HalfKaHmMergedFeatureSet::collect_changed_indices(dirty, perspective, king_sq))
            }
            Self::HalfKaSplit => {
                Some(HalfKaSplitFeatureSet::collect_changed_indices(dirty, perspective, king_sq))
            }
            Self::HalfKaMerged => {
                Some(HalfKaMergedFeatureSet::collect_changed_indices(dirty, perspective, king_sq))
            }
            Self::HalfKaHmSplit => {
                Some(HalfKaHmSplitFeatureSet::collect_changed_indices(dirty, perspective, king_sq))
            }
            Self::EffectBucket(_) => None,
        }
    }

    fn needs_refresh(self, dirty: &DirtyPiece, perspective: Color) -> bool {
        match self {
            Self::HalfKP => HalfKPFeatureSet::needs_refresh(dirty, perspective),
            Self::HalfKaHmMerged => HalfKaHmMergedFeatureSet::needs_refresh(dirty, perspective),
            Self::HalfKaSplit => HalfKaSplitFeatureSet::needs_refresh(dirty, perspective),
            Self::HalfKaMerged => HalfKaMergedFeatureSet::needs_refresh(dirty, perspective),
            Self::HalfKaHmSplit => HalfKaHmSplitFeatureSet::needs_refresh(dirty, perspective),
            Self::EffectBucket(_) => true,
        }
    }

    fn includes_king_in_piece_list(self) -> bool {
        !matches!(self, Self::HalfKP)
    }

    fn feature_index(self, bp: BonaPiece, perspective: Color, king_sq: Square) -> Option<usize> {
        match self {
            Self::HalfKP => Some(HalfKpSpec::feature_index(bp, perspective, king_sq)),
            Self::HalfKaHmMerged => {
                Some(HalfKaHmMergedSpec::feature_index(bp, perspective, king_sq))
            }
            Self::HalfKaSplit => Some(HalfKaSplitSpec::feature_index(bp, perspective, king_sq)),
            Self::HalfKaMerged => Some(HalfKaMergedSpec::feature_index(bp, perspective, king_sq)),
            Self::HalfKaHmSplit => Some(HalfKaHmSplitSpec::feature_index(bp, perspective, king_sq)),
            Self::EffectBucket(_) => None,
        }
    }
}

struct DynamicLayerStacksCache {
    accumulations: AlignedBox<i16>,
    psqt: AlignedBox<i32>,
    piece_lists: Box<[[BonaPiece; PieceNumber::NB]]>,
    valid: Box<[bool]>,
}

impl DynamicLayerStacksCache {
    fn new(l1: usize, num_buckets: usize, has_psqt: bool) -> Self {
        let entries = Square::NUM * Color::NUM;
        Self {
            accumulations: AlignedBox::new_zeroed(entries * l1),
            psqt: AlignedBox::new_zeroed(entries * num_buckets * usize::from(has_psqt)),
            piece_lists: vec![[BonaPiece::ZERO; PieceNumber::NB]; entries].into_boxed_slice(),
            valid: vec![false; entries].into_boxed_slice(),
        }
    }

    #[inline]
    fn entry_index(king_sq: Square, perspective: Color) -> usize {
        king_sq.raw() as usize * Color::NUM + perspective.index()
    }

    fn clear(&mut self) {
        self.valid.fill(false);
    }
}

#[derive(Clone)]
struct DynamicLsBucket {
    l1: DynamicAffine,
    l2: DynamicAffine,
    output: DynamicAffine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DynamicLayerStacksSignature {
    feature: RuntimeLsFeature,
    l1: usize,
    l2: usize,
    l3: usize,
    num_buckets: usize,
    has_psqt: bool,
    threat_dimensions: usize,
}

/// Runtime-dimension LayerStacks network.
#[derive(Clone)]
pub struct DynamicLayerStacksNetwork {
    spec: ArchitectureSpec,
    feature: RuntimeLsFeature,
    num_buckets: usize,
    bucket_routing: BucketRouting,
    ft_biases: AlignedBox<i16>,
    ft_weights: PieceWeights,
    psqt_biases: AlignedBox<i32>,
    psqt_weights: WeightBox<i32>,
    threat_dimensions: usize,
    threat_weights: WeightBox<i8>,
    buckets: Box<[DynamicLsBucket]>,
    fv_scale: i32,
    ft_quantization: FtQuantization,
}

impl DynamicLayerStacksNetwork {
    pub(super) fn bucket_spec(&self) -> Option<super::LayerStackBucketSpec> {
        self.bucket_routing.spec()
    }

    pub(super) fn read_with_source<R: Read + Seek>(
        reader: &mut R,
        psqt_override: Option<bool>,
        #[cfg(feature = "prepacked-nnue")] packed: Option<&super::prepacked::PackedModel>,
    ) -> io::Result<Self> {
        let file_size = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        let mut buf4 = [0; 4];
        reader.read_exact(&mut buf4)?;
        let version = u32::from_le_bytes(buf4);
        if version != NNUE_VERSION_HALFKA && version != NNUE_VERSION_LAYERSTACK_NUM_BUCKETS {
            return Err(invalid("invalid LayerStacks NNUE version"));
        }
        reader.read_exact(&mut buf4)?;
        reader.read_exact(&mut buf4)?;
        let arch_len = u32::from_le_bytes(buf4) as usize;
        if arch_len == 0 || arch_len > MAX_ARCH_LEN {
            return Err(invalid("invalid architecture string length"));
        }
        let mut arch = vec![0; arch_len];
        reader.read_exact(&mut arch)?;
        let arch =
            std::str::from_utf8(&arch).map_err(|_| invalid("architecture string is not UTF-8"))?;
        super::spec::require_split_skip_layer_stacks_head(arch, "Dynamic LayerStacks reader")?;
        let ft_quantization = FtQuantization::from_arch(arch)?;
        let num_buckets = if version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS {
            reader.read_exact(&mut buf4)?;
            u32::from_le_bytes(buf4) as usize
        } else {
            DEFAULT_NUM_BUCKETS
        };
        if !(1..=MAX_LAYER_STACK_BUCKETS).contains(&num_buckets) {
            return Err(invalid(format!(
                "invalid LayerStacks num_buckets={num_buckets}; expected 1..={MAX_LAYER_STACK_BUCKETS}"
            )));
        }

        let psqt_in_header = arch.contains("PSQT=");
        let has_psqt = psqt_override.unwrap_or(psqt_in_header);
        if psqt_in_header || has_psqt {
            super::net_bin_layout::validate_psqt_bucket_count(num_buckets)?;
        }
        let bucket_routing = BucketRouting::from_arch(arch, num_buckets)?;
        let (l1, l2, l3) = parse_arch_dimensions(arch);
        validate_layer_stacks_dimensions(l1, l2, l3).map_err(invalid)?;
        if super::spec::parse_pinned_pieces(arch)? {
            return Err(invalid(
                "PinnedPieces requires a static full-Threat build with the king-features feature",
            ));
        }
        if arch.split(',').any(|token| token.starts_with("ThreatDefended=")) {
            return Err(invalid("ThreatDefended requires a static threat-refresh build"));
        }
        let threat_dimensions =
            validate_layer_stacks_architecture_header(arch).map_err(invalid)?.unwrap_or(0);
        let header_threat_profile = super::spec::parse_threat_profile(arch).map_err(invalid)?;
        if super::spec::parse_threat_width(arch, l1).map_err(invalid)? != l1 {
            return Err(invalid("partial Threat width requires a matching static Threat edition"));
        }
        // 利きの除外規則はビルド時に決まるので、除外ありのビルドでは profile 0 のモデルを
        // 正しく評価できない。次元数が profile 0 と同じ profile もあり、次元だけでは見分けられない。
        #[cfg(feature = "nnue-threat")]
        if threat_dimensions != 0 && super::threat_exclusion::THREAT_PROFILE_ID != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "Dynamic LayerStacks reader supports only threat profile 0, but this build selects profile {}",
                    super::threat_exclusion::THREAT_PROFILE_ID
                ),
            ));
        }
        #[cfg(feature = "nnue-threat")]
        if threat_dimensions != 0 && threat_dimensions != super::threat_features::THREAT_DIMENSIONS
        {
            return Err(invalid(format!(
                "Threat dimensions mismatch: model={threat_dimensions}, runtime={}",
                super::threat_features::THREAT_DIMENSIONS
            )));
        }
        #[cfg(not(feature = "nnue-threat"))]
        if threat_dimensions != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Threat model requires nnue-threat",
            ));
        }
        let parsed_feature = detect_layer_stacks_feature(arch).map_err(invalid)?;
        let feature = match parsed_feature {
            FeatureSet::HalfKP => RuntimeLsFeature::HalfKP,
            FeatureSet::HalfKaHmMerged => RuntimeLsFeature::HalfKaHmMerged,
            FeatureSet::HalfKaSplit => RuntimeLsFeature::HalfKaSplit,
            FeatureSet::HalfKaMerged => RuntimeLsFeature::HalfKaMerged,
            FeatureSet::HalfKaHmSplit => RuntimeLsFeature::HalfKaHmSplit,
            FeatureSet::HalfKaHmMergedEffectBucket => {
                let config = parse_effect_bucket_config(arch)
                    .ok_or_else(|| invalid("malformed EffectBucket token"))?;
                RuntimeLsFeature::EffectBucket(config)
            }
            FeatureSet::LayerStacks => {
                return Err(invalid("LayerStacks header does not identify its FT feature set"));
            }
        };
        let input_dimensions = parse_ft_input_dimensions(arch, feature, threat_dimensions)?;

        reader.read_exact(&mut buf4)?;
        let weight_len = input_dimensions
            .checked_mul(l1)
            .ok_or_else(|| invalid("FT dimensions overflow"))?;
        let mut ft_biases = AlignedBox::try_new_zeroed(l1)?;
        #[cfg(feature = "prepacked-nnue")]
        let ft_weights = if let Some(packed) = packed {
            for bias in ft_biases.iter_mut() {
                let mut bytes = [0; 2];
                reader.read_exact(&mut bytes)?;
                *bias = i16::from_le_bytes(bytes);
            }
            packed.ft(weight_len)?
        } else {
            read_layer_stacks_ft_i16(
                reader,
                &mut ft_biases,
                weight_len,
                AlignedBox::try_new_zeroed,
            )?
            .into()
        };
        #[cfg(not(feature = "prepacked-nnue"))]
        let ft_weights: WeightBox<i16> = read_layer_stacks_ft_i16(
            reader,
            &mut ft_biases,
            weight_len,
            AlignedBox::try_new_zeroed,
        )?
        .into();
        let ft_weights = piece_weights::select(ft_weights, Some("FT weights"));

        let mut psqt_biases = AlignedBox::try_new_zeroed(if has_psqt { num_buckets } else { 0 })?;
        let psqt_count = if has_psqt {
            input_dimensions
                .checked_mul(num_buckets)
                .ok_or_else(|| invalid("PSQT dimensions overflow"))?
        } else {
            0
        };
        if has_psqt {
            read_i32s(reader, &mut psqt_biases)?;
        }
        let mut read_psqt_weights = || -> io::Result<WeightBox<i32>> {
            let required = psqt_count
                .checked_mul(size_of::<i32>())
                .ok_or_else(|| invalid("PSQT size overflow"))?;
            require_remaining_bytes(reader, required)?;
            let mut weights = AlignedBox::try_new_zeroed(psqt_count)?;
            read_i32s(reader, &mut weights)?;
            Ok(weights.into())
        };
        #[cfg(feature = "prepacked-nnue")]
        let psqt_weights = if let Some(packed) = packed.filter(|_| has_psqt) {
            packed.psqt(psqt_count)?
        } else {
            read_psqt_weights()?
        };
        #[cfg(not(feature = "prepacked-nnue"))]
        let psqt_weights = read_psqt_weights()?;

        if let Some(header) = header_threat_profile {
            reader.read_exact(&mut buf4)?;
            let stored = u32::from_le_bytes(buf4);
            super::spec::check_stored_threat_profile(header, stored).map_err(invalid)?;
            if stored != 0 {
                return Err(invalid(
                    "runtime threat profiles other than profile 0 are not yet supported",
                ));
            }
        }
        let threat_count = threat_dimensions
            .checked_mul(l1)
            .ok_or_else(|| invalid("Threat dimensions overflow"))?;
        // packed 経路は mapping 上の span をそのまま借用し、非 packed 経路だけが
        // reader からバイト列を読み込む。
        let mut read_threat_weights = || -> io::Result<WeightBox<i8>> {
            require_remaining_bytes(reader, threat_count)?;
            let mut weights: AlignedBox<i8> = AlignedBox::try_new_zeroed(threat_count)?;
            if !weights.is_empty() {
                // SAFETY: `i8` and `u8` have identical size/alignment, and the slice retains the
                // exact allocation length while only its byte signedness changes for `Read`.
                let bytes = unsafe {
                    std::slice::from_raw_parts_mut(weights.as_mut_ptr().cast::<u8>(), weights.len())
                };
                reader.read_exact(bytes)?;
            }
            Ok(weights.into())
        };
        #[cfg(feature = "prepacked-nnue")]
        let threat_weights = match packed.filter(|_| threat_count != 0) {
            Some(packed) => packed.threat(threat_count)?,
            None => read_threat_weights()?,
        };
        #[cfg(not(feature = "prepacked-nnue"))]
        let threat_weights = read_threat_weights()?;

        let mut buckets = Vec::new();
        buckets
            .try_reserve_exact(num_buckets)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        for _ in 0..num_buckets {
            reader.read_exact(&mut buf4)?; // per-bucket FC hash
            #[cfg(feature = "prepacked-nnue")]
            if let Some(packed) = packed {
                buckets.push(DynamicLsBucket {
                    l1: DynamicAffine::read_packed(reader, l1, l2, packed)?,
                    l2: DynamicAffine::read_packed(reader, 2 * (l2 - 1), l3, packed)?,
                    output: DynamicAffine::read_packed(reader, l3, 1, packed)?,
                });
                continue;
            }
            buckets.push(DynamicLsBucket {
                l1: DynamicAffine::read(reader, l1, l2)?,
                l2: DynamicAffine::read(reader, 2 * (l2 - 1), l3)?,
                output: DynamicAffine::read(reader, l3, 1)?,
            });
        }
        let consumed = reader.stream_position()?;
        if consumed != file_size {
            return Err(invalid(format!(
                "unexpected trailing LayerStacks data: consumed={consumed}, file_size={file_size}"
            )));
        }
        Ok(Self {
            // Keep public introspection compatible with the const-generic LayerStacks path;
            // the concrete FT remains in `feature` for runtime dispatch.
            spec: ArchitectureSpec::new(FeatureSet::LayerStacks, l1, l2, l3, Activation::CReLU),
            feature,
            num_buckets,
            bucket_routing,
            ft_biases,
            ft_weights,
            psqt_biases,
            psqt_weights,
            threat_dimensions,
            threat_weights,
            buckets: buckets.into_boxed_slice(),
            fv_scale: parse_fv_scale_from_arch(arch).unwrap_or(FV_SCALE_HALFKA),
            ft_quantization,
        })
    }

    pub(super) fn piece_ft_storage(&self) -> &'static str {
        piece_weights::storage(&self.ft_weights)
    }

    pub(crate) fn spec(&self) -> ArchitectureSpec {
        self.spec
    }
    pub(crate) fn num_buckets(&self) -> usize {
        self.num_buckets
    }

    pub(crate) fn net_tensor_shape(&self, kind: NetTensorKind) -> NetTensorShape {
        match kind {
            NetTensorKind::OutputWeight => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: self.buckets[0].output.weight_len(),
            },
            NetTensorKind::OutputBias => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: 1,
            },
            NetTensorKind::FtBias => NetTensorShape {
                bucket_count: None,
                element_count: self.ft_biases.len(),
            },
            NetTensorKind::L2Weight => NetTensorShape {
                bucket_count: Some(self.num_buckets),
                element_count: self.buckets[0].l2.weight_len(),
            },
        }
    }

    pub(crate) fn net_coefficient(&self, id: &NetCoefficientId) -> i32 {
        match id.kind {
            NetTensorKind::OutputWeight => i32::from(
                self.buckets[id.bucket.expect("validated bucket")].output.file_weight(id.index),
            ),
            NetTensorKind::OutputBias => {
                self.buckets[id.bucket.expect("validated bucket")].output.bias(0)
            }
            NetTensorKind::FtBias => i32::from(self.ft_biases[id.index]),
            NetTensorKind::L2Weight => i32::from(
                self.buckets[id.bucket.expect("validated bucket")].l2.file_weight(id.index),
            ),
        }
    }

    pub(crate) fn apply_net_delta(&mut self, id: &NetCoefficientId, delta: i32) -> bool {
        match id.kind {
            NetTensorKind::OutputWeight => self.buckets[id.bucket.expect("validated bucket")]
                .output
                .apply_file_weight_delta(id.index, delta),
            NetTensorKind::OutputBias => self.buckets[id.bucket.expect("validated bucket")]
                .output
                .apply_bias_delta(0, delta),
            NetTensorKind::FtBias => {
                let (value, clamped) = add_i16_delta(self.ft_biases[id.index], delta);
                self.ft_biases[id.index] = value;
                clamped
            }
            NetTensorKind::L2Weight => self.buckets[id.bucket.expect("validated bucket")]
                .l2
                .apply_file_weight_delta(id.index, delta),
        }
    }

    pub(crate) fn new_stack(&self) -> DynamicLayerStacksStack {
        DynamicLayerStacksStack::new(self)
    }
    fn stack_signature(&self) -> DynamicLayerStacksSignature {
        DynamicLayerStacksSignature {
            feature: self.feature,
            l1: self.spec.l1,
            l2: self.spec.l2,
            l3: self.spec.l3,
            num_buckets: self.num_buckets,
            has_psqt: !self.psqt_weights.is_empty(),
            threat_dimensions: self.threat_dimensions,
        }
    }

    pub(crate) fn refresh(&self, pos: &Position, stack: &mut DynamicLayerStacksStack) {
        with_piece_weights!(self.ft_weights, |rows| self.refresh_with_rows(pos, stack, rows));
    }

    fn refresh_with_rows<W: PieceWeight>(
        &self,
        pos: &Position,
        stack: &mut DynamicLayerStacksStack,
        rows: &[W],
    ) {
        let current = stack.current;
        for perspective in [Color::Black, Color::White] {
            self.refresh_perspective(pos, perspective, stack, rows);
        }
        stack.computed[current] = true;
    }

    fn refresh_perspective<W: PieceWeight>(
        &self,
        pos: &Position,
        perspective: Color,
        stack: &mut DynamicLayerStacksStack,
        rows: &[W],
    ) {
        count_refresh!();
        let current = stack.current;
        let p = perspective.index();
        let start = (current * 2 + p) * self.spec.l1;
        let psqt_start = (current * 2 + p) * self.num_buckets;

        if matches!(self.feature, RuntimeLsFeature::EffectBucket(_)) {
            let acc = &mut stack.accumulations[start..start + self.spec.l1];
            acc.copy_from_slice(&self.ft_biases);
            let psqt = &mut stack.psqt[psqt_start..psqt_start + self.num_buckets];
            if self.psqt_biases.is_empty() {
                psqt.fill(0);
            } else {
                psqt.copy_from_slice(&self.psqt_biases);
            }
            for index in self.feature.active(pos, perspective).iter() {
                self.apply_piece_rows(rows, acc, [], [index]);
                if !self.psqt_weights.is_empty() {
                    add_i32(
                        psqt,
                        &self.psqt_weights
                            [index * self.num_buckets..(index + 1) * self.num_buckets],
                    );
                }
            }
            self.refresh_threat(pos, perspective, stack);
            return;
        }

        let king_sq = pos.king_square(perspective);
        let raw_piece_list = if perspective == Color::Black {
            pos.piece_list().piece_list_fb()
        } else {
            pos.piece_list().piece_list_fw()
        };
        let piece_list_owned;
        let piece_list = if self.feature.includes_king_in_piece_list() {
            raw_piece_list
        } else {
            piece_list_owned = {
                let mut pieces = *raw_piece_list;
                pieces[PieceNumber::KING as usize] = BonaPiece::ZERO;
                pieces[(PieceNumber::KING + 1) as usize] = BonaPiece::ZERO;
                pieces
            };
            &piece_list_owned
        };

        let entry = DynamicLayerStacksCache::entry_index(king_sq, perspective);
        let cache_acc_start = entry * self.spec.l1;
        let cache_psqt_start = entry * self.num_buckets;
        let DynamicLayerStacksStack {
            accumulations,
            psqt,
            cache,
            ..
        } = stack;
        let acc = &mut accumulations[start..start + self.spec.l1];
        let current_psqt = &mut psqt[psqt_start..psqt_start + self.num_buckets];

        if cache.valid[entry] {
            super::stats::count_cache_hit!();
            acc.copy_from_slice(
                &cache.accumulations[cache_acc_start..cache_acc_start + self.spec.l1],
            );
            if !self.psqt_weights.is_empty() {
                current_psqt.copy_from_slice(
                    &cache.psqt[cache_psqt_start..cache_psqt_start + self.num_buckets],
                );
            }

            let mut diff_count = 0;
            for (&cached, &current) in cache.piece_lists[entry].iter().zip(piece_list) {
                if cached == current {
                    continue;
                }
                let cached_index = (cached != BonaPiece::ZERO).then(|| {
                    self.feature
                        .feature_index(cached, perspective, king_sq)
                        .expect("non-EffectBucket feature")
                });
                let current_index = (current != BonaPiece::ZERO).then(|| {
                    self.feature
                        .feature_index(current, perspective, king_sq)
                        .expect("non-EffectBucket feature")
                });
                match (cached_index, current_index) {
                    (Some(sub), Some(add)) => self.apply_piece_rows(rows, acc, [sub], [add]),
                    (Some(sub), None) => self.apply_piece_rows(rows, acc, [sub], []),
                    (None, Some(add)) => self.apply_piece_rows(rows, acc, [], [add]),
                    (None, None) => {}
                }
                if !self.psqt_weights.is_empty() {
                    if let Some(index) = cached_index {
                        sub_i32(
                            current_psqt,
                            &self.psqt_weights
                                [index * self.num_buckets..(index + 1) * self.num_buckets],
                        );
                    }
                    if let Some(index) = current_index {
                        add_i32(
                            current_psqt,
                            &self.psqt_weights
                                [index * self.num_buckets..(index + 1) * self.num_buckets],
                        );
                    }
                }
                if cached_index.is_some() {
                    diff_count += 1;
                }
                if current_index.is_some() {
                    diff_count += 1;
                }
            }
            super::stats::count_refresh_diff!(diff_count);
        } else {
            super::stats::count_cache_miss!();
            acc.copy_from_slice(&self.ft_biases);
            if self.psqt_biases.is_empty() {
                current_psqt.fill(0);
            } else {
                current_psqt.copy_from_slice(&self.psqt_biases);
            }
            for &bp in piece_list {
                if bp == BonaPiece::ZERO {
                    continue;
                }
                let index = self
                    .feature
                    .feature_index(bp, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                self.apply_piece_rows(rows, acc, [], [index]);
                if !self.psqt_weights.is_empty() {
                    add_i32(
                        current_psqt,
                        &self.psqt_weights
                            [index * self.num_buckets..(index + 1) * self.num_buckets],
                    );
                }
            }
        }

        cache.accumulations[cache_acc_start..cache_acc_start + self.spec.l1].copy_from_slice(acc);
        if !self.psqt_weights.is_empty() {
            cache.psqt[cache_psqt_start..cache_psqt_start + self.num_buckets]
                .copy_from_slice(current_psqt);
        }
        cache.piece_lists[entry].copy_from_slice(piece_list);
        cache.valid[entry] = true;
        self.refresh_threat(pos, perspective, stack);
    }

    fn refresh_threat(
        &self,
        pos: &Position,
        perspective: Color,
        stack: &mut DynamicLayerStacksStack,
    ) {
        if self.threat_dimensions == 0 {
            return;
        }
        let start = (stack.current * 2 + perspective.index()) * self.spec.l1;
        let threat = &mut stack.threat_accumulations[start..start + self.spec.l1];
        threat.fill(0);
        #[cfg(feature = "nnue-threat")]
        super::threat_features::for_each_active_threat_index(
            pos,
            perspective,
            pos.king_square(perspective),
            |idx| {
                let row = &self.threat_weights[idx * self.spec.l1..(idx + 1) * self.spec.l1];
                for (a, &w) in threat.iter_mut().zip(row) {
                    *a = a.wrapping_add(i16::from(w));
                }
            },
        );
    }

    pub(crate) fn ensure(&self, pos: &Position, stack: &mut DynamicLayerStacksStack) {
        if stack.computed[stack.current] {
            return;
        }
        with_piece_weights!(self.ft_weights, |rows| self.ensure_with_rows(pos, stack, rows));
    }

    fn ensure_with_rows<W: PieceWeight>(
        &self,
        pos: &Position,
        stack: &mut DynamicLayerStacksStack,
        rows: &[W],
    ) {
        if stack.current == 0 {
            self.refresh_with_rows(pos, stack, rows);
            return;
        }

        if stack.computed[stack.current - 1] {
            self.update_from_previous(pos, stack, rows);
            return;
        }

        if self.threat_dimensions == 0
            && !matches!(self.feature, RuntimeLsFeature::EffectBucket(_))
            && let Some(source) = stack.find_usable_accumulator(4)
            && self.forward_update(pos, stack, source, rows)
        {
            return;
        }

        self.refresh_with_rows(pos, stack, rows);
    }

    fn update_from_previous<W: PieceWeight>(
        &self,
        pos: &Position,
        stack: &mut DynamicLayerStacksStack,
        rows: &[W],
    ) {
        let current = stack.current;
        let dirty = stack.dirty[current];
        for perspective in [Color::Black, Color::White] {
            if self.feature.needs_refresh(&dirty, perspective) {
                self.refresh_perspective(pos, perspective, stack, rows);
                continue;
            }
            count_update!();
            let p = perspective.index();
            let l1 = self.spec.l1;
            let prev_start = ((current - 1) * 2 + p) * l1;
            let curr_start = (current * 2 + p) * l1;
            let (before, after) = stack.accumulations.split_at_mut(curr_start);
            let prev = &before[prev_start..prev_start + l1];
            let curr = &mut after[..l1];
            curr.copy_from_slice(prev);
            let fast_applied = self.try_apply_dirty_piece_fast(
                curr,
                &dirty,
                perspective,
                pos.king_square(perspective),
                rows,
            );
            let changes = if !fast_applied || !self.psqt_weights.is_empty() {
                self.feature.changed(&dirty, perspective, pos)
            } else {
                None
            };
            if !fast_applied {
                let (removed, added) = changes.as_ref().expect("non-EffectBucket feature");
                self.apply_feature_changes(curr, removed, added, rows);
            }

            let prev_psqt_start = ((current - 1) * 2 + p) * self.num_buckets;
            let curr_psqt_start = (current * 2 + p) * self.num_buckets;
            let (before, after) = stack.psqt.split_at_mut(curr_psqt_start);
            let prev = &before[prev_psqt_start..prev_psqt_start + self.num_buckets];
            let curr = &mut after[..self.num_buckets];
            curr.copy_from_slice(prev);
            if !self.psqt_weights.is_empty() {
                let (removed, added) = changes.as_ref().expect("non-EffectBucket feature");
                self.apply_psqt_changes(curr, removed, added);
            }
            self.refresh_threat(pos, perspective, stack);
        }
        stack.computed[current] = true;
    }

    fn forward_update<W: PieceWeight>(
        &self,
        pos: &Position,
        stack: &mut DynamicLayerStacksStack,
        source: usize,
        rows: &[W],
    ) -> bool {
        let current = stack.current;
        debug_assert!(source < current);
        for perspective in [Color::Black, Color::White] {
            let p = perspective.index();
            let l1 = self.spec.l1;
            let source_start = (source * 2 + p) * l1;
            let current_start = (current * 2 + p) * l1;
            let (before, after) = stack.accumulations.split_at_mut(current_start);
            let source_acc = &before[source_start..source_start + l1];
            let current_acc = &mut after[..l1];
            current_acc.copy_from_slice(source_acc);

            let source_psqt_start = (source * 2 + p) * self.num_buckets;
            let current_psqt_start = (current * 2 + p) * self.num_buckets;
            let (before, after) = stack.psqt.split_at_mut(current_psqt_start);
            let source_psqt = &before[source_psqt_start..source_psqt_start + self.num_buckets];
            let current_psqt = &mut after[..self.num_buckets];
            current_psqt.copy_from_slice(source_psqt);

            for index in source + 1..=current {
                let dirty = stack.dirty[index];
                count_update!();
                let fast_applied = self.try_apply_dirty_piece_fast(
                    current_acc,
                    &dirty,
                    perspective,
                    pos.king_square(perspective),
                    rows,
                );
                let changes = if !fast_applied || !self.psqt_weights.is_empty() {
                    self.feature.changed(&dirty, perspective, pos)
                } else {
                    None
                };
                if !fast_applied {
                    let Some((removed, added)) = changes.as_ref() else {
                        return false;
                    };
                    self.apply_feature_changes(current_acc, removed, added, rows);
                }
                if !self.psqt_weights.is_empty() {
                    let Some((removed, added)) = changes.as_ref() else {
                        return false;
                    };
                    self.apply_psqt_changes(current_psqt, removed, added);
                }
            }
        }
        stack.computed[current] = true;
        true
    }

    #[inline]
    fn apply_feature_changes<W: PieceWeight>(
        &self,
        accumulation: &mut [i16],
        removed: &IndexList<MAX_CHANGED_FEATURES>,
        added: &IndexList<MAX_CHANGED_FEATURES>,
        rows: &[W],
    ) {
        match (removed.len(), added.len()) {
            (1, 1) => self.apply_piece_rows(rows, accumulation, [removed.get(0)], [added.get(0)]),
            (2, 2) => self.apply_piece_rows(
                rows,
                accumulation,
                [removed.get(0), removed.get(1)],
                [added.get(0), added.get(1)],
            ),
            _ => {
                for index in removed.iter() {
                    self.apply_piece_rows(rows, accumulation, [index], []);
                }
                for index in added.iter() {
                    self.apply_piece_rows(rows, accumulation, [], [index]);
                }
            }
        }
    }

    #[inline]
    fn try_apply_dirty_piece_fast<W: PieceWeight>(
        &self,
        accumulation: &mut [i16],
        dirty: &DirtyPiece,
        perspective: Color,
        king_sq: Square,
        rows: &[W],
    ) -> bool {
        if matches!(self.feature, RuntimeLsFeature::EffectBucket(_)) {
            return false;
        }

        let changed = &dirty.changed_piece;
        let old_new = |index: usize| {
            let entry = &changed[index];
            if perspective == Color::Black {
                (entry.old_piece.fb, entry.new_piece.fb)
            } else {
                (entry.old_piece.fw, entry.new_piece.fw)
            }
        };

        if !self.feature.includes_king_in_piece_list() {
            for entry in changed.iter().take(dirty.dirty_num as usize) {
                let (old, new) = if perspective == Color::Black {
                    (entry.old_piece.fb, entry.new_piece.fb)
                } else {
                    (entry.old_piece.fw, entry.new_piece.fw)
                };
                if old.value() as usize >= FE_END || new.value() as usize >= FE_END {
                    return false;
                }
            }
        }

        match dirty.dirty_num as usize {
            1 => {
                let (old, new) = old_new(0);
                if old == BonaPiece::ZERO || new == BonaPiece::ZERO {
                    return false;
                }
                let sub = self
                    .feature
                    .feature_index(old, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                let add = self
                    .feature
                    .feature_index(new, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                self.apply_piece_rows(rows, accumulation, [sub], [add]);
                true
            }
            2 => {
                let (old0, new0) = old_new(0);
                let (old1, new1) = old_new(1);
                if [old0, new0, old1, new1].contains(&BonaPiece::ZERO) {
                    return false;
                }
                let sub0 = self
                    .feature
                    .feature_index(old0, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                let add0 = self
                    .feature
                    .feature_index(new0, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                let sub1 = self
                    .feature
                    .feature_index(old1, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                let add1 = self
                    .feature
                    .feature_index(new1, perspective, king_sq)
                    .expect("non-EffectBucket feature");
                self.apply_piece_rows(rows, accumulation, [sub0, sub1], [add0, add1]);
                true
            }
            _ => false,
        }
    }

    #[inline]
    fn apply_psqt_changes(
        &self,
        accumulation: &mut [i32],
        removed: &IndexList<MAX_CHANGED_FEATURES>,
        added: &IndexList<MAX_CHANGED_FEATURES>,
    ) {
        if self.psqt_weights.is_empty() {
            return;
        }
        for index in removed.iter() {
            sub_i32(
                accumulation,
                &self.psqt_weights[index * self.num_buckets..(index + 1) * self.num_buckets],
            );
        }
        for index in added.iter() {
            add_i32(
                accumulation,
                &self.psqt_weights[index * self.num_buckets..(index + 1) * self.num_buckets],
            );
        }
    }

    #[inline]
    fn transform_quantized<const QA: i16, const SHIFT: i32>(
        &self,
        side: Color,
        stack: &mut DynamicLayerStacksStack,
    ) {
        let l1 = self.spec.l1;
        let base = stack.current * 2 * l1;
        let us = &stack.accumulations[base + side.index() * l1..base + (side.index() + 1) * l1];
        let them =
            &stack.accumulations[base + (!side).index() * l1..base + ((!side).index() + 1) * l1];
        if self.threat_dimensions == 0 {
            sqr_transform_without_threat::<QA, SHIFT>(us, them, &mut stack.transformed[..l1]);
        } else {
            let us_threat = &stack.threat_accumulations
                [base + side.index() * l1..base + (side.index() + 1) * l1];
            let them_threat = &stack.threat_accumulations
                [base + (!side).index() * l1..base + ((!side).index() + 1) * l1];
            sqr_transform_with_threat::<QA, SHIFT>(
                us,
                us_threat,
                them,
                them_threat,
                &mut stack.transformed[..l1],
            );
        }
    }

    pub(crate) fn evaluate(&self, pos: &Position, stack: &mut DynamicLayerStacksStack) -> Value {
        let side = pos.side_to_move();
        match self.ft_quantization {
            FtQuantization::Qa127 => self.transform_quantized::<127, 7>(side, stack),
            FtQuantization::Qa255 => self.transform_quantized::<255, 9>(side, stack),
        }
        let bucket_index = if let Some(bucket) = self.bucket_routing.bucket(pos) {
            bucket
        } else {
            match get_layer_stack_bucket_mode() {
                LayerStackBucketMode::KingRank9 => compute_layer_stack_kingrank9_bucket_index(
                    pos,
                    pos.side_to_move(),
                    self.num_buckets,
                ),
                LayerStackBucketMode::ProgressKPAbsQ16 => super::progress_q16::bucket_with_weights(
                    pos,
                    self.num_buckets,
                    stack.progress_q16_weights.as_deref(),
                ),
                LayerStackBucketMode::ProgressKPAbs => {
                    let routing_buckets = get_layer_stack_progress_buckets()
                        .expect("LayerStacks progress routing is not configured");
                    assert!(
                        routing_buckets <= self.num_buckets,
                        "LayerStacks progress routing uses {routing_buckets} buckets, but the network stores only {}",
                        self.num_buckets
                    );
                    compute_layer_stack_progresskpabs_bucket_index(
                        pos,
                        pos.side_to_move(),
                        &stack.progress_kpabs_weights,
                        routing_buckets,
                    )
                }
            }
        };
        let bucket = &self.buckets[bucket_index];
        // QA=127 は 127² >> 7、QA=255 は 255² >> 9 が上限。パディングはゼロ。
        bucket.l1.propagate_7bit(&stack.transformed, &mut stack.l1_out);
        let main_dim = self.spec.l2 - 1;
        let skip = stack.l1_out[main_dim];
        stack.l2_input.fill(0);
        for i in 0..main_dim {
            let v = stack.l1_out[i];
            stack.l2_input[i] = (((i64::from(v) * i64::from(v)) >> 19).clamp(0, 127)) as u8;
            stack.l2_input[main_dim + i] = (v >> 6).clamp(0, 127) as u8;
        }
        bucket.l2.propagate_7bit(&stack.l2_input, &mut stack.l2_out);
        stack.l3_input.fill(0);
        for (dst, &v) in stack.l3_input.iter_mut().zip(stack.l2_out.iter()) {
            *dst = (v >> 6).clamp(0, 127) as u8;
        }
        let mut output = [0];
        bucket.output.propagate(&stack.l3_input, &mut output);
        let psqt_base = stack.current * 2 * self.num_buckets;
        let psqt = if self.psqt_weights.is_empty() {
            0
        } else {
            (stack.psqt[psqt_base + pos.side_to_move().index() * self.num_buckets + bucket_index]
                - stack.psqt
                    [psqt_base + (!pos.side_to_move()).index() * self.num_buckets + bucket_index])
                / 2
        };
        Value::new(
            (output[0] + skip).saturating_add(psqt)
                / get_fv_scale_override().unwrap_or(self.fv_scale),
        )
    }

    #[inline]
    fn apply_piece_rows<W: PieceWeight, const R: usize, const A: usize>(
        &self,
        rows: &[W],
        accumulation: &mut [i16],
        removed: [usize; R],
        added: [usize; A],
    ) {
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        if let Some(rows) = W::packed(rows) {
            super::ft_packed8::update(rows, None, accumulation, removed, added);
            return;
        }
        let rows = W::unpacked(rows);
        let row = |index| &rows[index * self.spec.l1..(index + 1) * self.spec.l1];
        match (removed.as_slice(), added.as_slice()) {
            ([], &[add]) => add_i16(accumulation, row(add)),
            (&[sub], []) => sub_i16(accumulation, row(sub)),
            (&[sub], &[add]) => sub_add_i16(accumulation, row(sub), row(add)),
            (&[sub0, sub1], &[add0, add1]) => {
                double_sub_add_i16(accumulation, row(sub0), row(add0), row(sub1), row(add1));
            }
            _ => unreachable!("unsupported FT row count"),
        }
    }
}

pub struct DynamicLayerStacksStack {
    progress_q16_weights: Option<std::sync::Arc<[i32]>>,
    progress_kpabs_weights: super::network::ProgressKpAbsWeights,
    signature: DynamicLayerStacksSignature,
    current: usize,
    accumulations: AlignedBox<i16>,
    threat_accumulations: AlignedBox<i16>,
    psqt: AlignedBox<i32>,
    computed: Vec<bool>,
    dirty: Vec<DirtyPiece>,
    cache: DynamicLayerStacksCache,
    transformed: AlignedBox<u8>,
    l1_out: AlignedBox<i32>,
    l2_input: AlignedBox<u8>,
    l2_out: AlignedBox<i32>,
    l3_input: AlignedBox<u8>,
}

impl DynamicLayerStacksStack {
    #[cfg(test)]
    pub(crate) fn test_accumulation(&self) -> &[i16] {
        let start = self.current * 2 * self.signature.l1;
        &self.accumulations[start..start + 2 * self.signature.l1]
    }

    #[cfg(test)]
    pub(crate) fn test_psqt(&self) -> &[i32] {
        let start = self.current * 2 * self.signature.num_buckets;
        &self.psqt[start..start + 2 * self.signature.num_buckets]
    }

    #[cfg(test)]
    pub(crate) fn test_threat(&self) -> &[i16] {
        if self.threat_accumulations.is_empty() {
            return &[];
        }
        let start = self.current * 2 * self.signature.l1;
        &self.threat_accumulations[start..start + 2 * self.signature.l1]
    }

    fn new(net: &DynamicLayerStacksNetwork) -> Self {
        Self {
            progress_q16_weights: super::progress_q16::snapshot_weights(),
            progress_kpabs_weights: get_layer_stack_progress_kpabs_weights(),
            signature: net.stack_signature(),
            current: 0,
            accumulations: AlignedBox::new_zeroed(STACK_CAPACITY * 2 * net.spec.l1),
            threat_accumulations: AlignedBox::new_zeroed(
                STACK_CAPACITY * 2 * net.spec.l1 * usize::from(net.threat_dimensions != 0),
            ),
            psqt: AlignedBox::new_zeroed(STACK_CAPACITY * 2 * net.num_buckets),
            computed: vec![false; STACK_CAPACITY],
            dirty: (0..STACK_CAPACITY).map(|_| DirtyPiece::default()).collect(),
            cache: DynamicLayerStacksCache::new(
                net.spec.l1,
                net.num_buckets,
                !net.psqt_weights.is_empty(),
            ),
            transformed: AlignedBox::new_zeroed(padded_input(net.spec.l1)),
            l1_out: AlignedBox::new_zeroed(net.spec.l2),
            l2_input: AlignedBox::new_zeroed(padded_input(2 * (net.spec.l2 - 1))),
            l2_out: AlignedBox::new_zeroed(net.spec.l3),
            l3_input: AlignedBox::new_zeroed(padded_input(net.spec.l3)),
        }
    }
    pub(crate) fn matches_network(&self, net: &DynamicLayerStacksNetwork) -> bool {
        self.signature == net.stack_signature()
    }
    pub(crate) fn reset(&mut self) {
        self.progress_q16_weights = super::progress_q16::snapshot_weights();
        self.progress_kpabs_weights = get_layer_stack_progress_kpabs_weights();
        self.current = 0;
        self.computed[0] = false;
        self.dirty[0].clear();
        // A same-shaped EvalFile reuses this stack. Its cached accumulators were
        // computed from the previous network weights and must not survive reset.
        self.cache.clear();
    }
    pub(crate) fn push(&mut self, dirty: DirtyPiece) {
        assert!(self.current + 1 < STACK_CAPACITY, "dynamic NNUE accumulator stack overflow");
        self.current += 1;
        self.computed[self.current] = false;
        self.dirty[self.current] = dirty;
    }
    pub(crate) fn pop(&mut self) {
        if self.current > 0 {
            self.current -= 1;
        }
    }

    fn find_usable_accumulator(&self, max_depth: usize) -> Option<usize> {
        if self.current == 0
            || self.dirty[self.current].king_moved[Color::Black.index()]
            || self.dirty[self.current].king_moved[Color::White.index()]
        {
            return None;
        }

        for depth in 1..=max_depth.min(self.current) {
            let index = self.current - depth;
            if self.computed[index] {
                return Some(index);
            }
            if self.dirty[index].king_moved[Color::Black.index()]
                || self.dirty[index].king_moved[Color::White.index()]
            {
                return None;
            }
        }
        None
    }
}

fn read_i32s<R: Read>(reader: &mut R, dst: &mut [i32]) -> io::Result<()> {
    let mut b = [0; 4];
    for v in dst {
        reader.read_exact(&mut b)?;
        *v = i32::from_le_bytes(b);
    }
    Ok(())
}
fn add_i16(a: &mut [i16], b: &[i16]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `end` is a multiple of 16 no larger than the shortest slice, so every 256-bit
    // load/store covers 16 in-range i16 elements; the scalar tail handles the rest.
    unsafe {
        use std::arch::x86_64::*;
        let len = a.len().min(b.len());
        let end = len / 16 * 16;
        for offset in (0..end).step_by(16) {
            let v = _mm256_loadu_si256(a.as_ptr().add(offset).cast());
            let b = _mm256_loadu_si256(b.as_ptr().add(offset).cast());
            _mm256_storeu_si256(a.as_mut_ptr().add(offset).cast(), _mm256_add_epi16(v, b));
        }
        for i in end..len {
            a[i] = a[i].wrapping_add(b[i]);
        }
        return;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: `chunks` is bounded by both slices; each v128 access covers eight in-range
    // i16 elements and the scalar tail starts immediately after the last vector.
    unsafe {
        use std::arch::wasm32::*;
        let chunks = a.len().min(b.len()) / 8;
        for i in 0..chunks {
            let offset = i * 8;
            let va = v128_load(a.as_ptr().add(offset).cast::<v128>());
            let vb = v128_load(b.as_ptr().add(offset).cast::<v128>());
            v128_store(a.as_mut_ptr().add(offset).cast::<v128>(), i16x8_add(va, vb));
        }
        for (a, &b) in a[chunks * 8..].iter_mut().zip(&b[chunks * 8..]) {
            *a = a.wrapping_add(b);
        }
        return;
    }
    #[allow(unreachable_code)]
    for (a, &b) in a.iter_mut().zip(b) {
        *a = a.wrapping_add(b);
    }
}
fn sub_i16(a: &mut [i16], b: &[i16]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `end` is a multiple of 16 no larger than the shortest slice, so every 256-bit
    // load/store covers 16 in-range i16 elements; the scalar tail handles the rest.
    unsafe {
        use std::arch::x86_64::*;
        let len = a.len().min(b.len());
        let end = len / 16 * 16;
        for offset in (0..end).step_by(16) {
            let v = _mm256_loadu_si256(a.as_ptr().add(offset).cast());
            let b = _mm256_loadu_si256(b.as_ptr().add(offset).cast());
            _mm256_storeu_si256(a.as_mut_ptr().add(offset).cast(), _mm256_sub_epi16(v, b));
        }
        for i in end..len {
            a[i] = a[i].wrapping_sub(b[i]);
        }
        return;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: `chunks` is bounded by both slices; each v128 access covers eight in-range
    // i16 elements and the scalar tail starts immediately after the last vector.
    unsafe {
        use std::arch::wasm32::*;
        let chunks = a.len().min(b.len()) / 8;
        for i in 0..chunks {
            let offset = i * 8;
            let va = v128_load(a.as_ptr().add(offset).cast::<v128>());
            let vb = v128_load(b.as_ptr().add(offset).cast::<v128>());
            v128_store(a.as_mut_ptr().add(offset).cast::<v128>(), i16x8_sub(va, vb));
        }
        for (a, &b) in a[chunks * 8..].iter_mut().zip(&b[chunks * 8..]) {
            *a = a.wrapping_sub(b);
        }
        return;
    }
    #[allow(unreachable_code)]
    for (a, &b) in a.iter_mut().zip(b) {
        *a = a.wrapping_sub(b);
    }
}
fn sub_add_i16(a: &mut [i16], sub: &[i16], add: &[i16]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `end` is a multiple of 16 no larger than the shortest slice, so every 256-bit
    // load/store covers 16 in-range i16 elements; the scalar tail handles the rest.
    unsafe {
        use std::arch::x86_64::*;
        let len = a.len().min(sub.len()).min(add.len());
        let end = len / 16 * 16;
        for offset in (0..end).step_by(16) {
            let v = _mm256_loadu_si256(a.as_ptr().add(offset).cast());
            let sub = _mm256_loadu_si256(sub.as_ptr().add(offset).cast());
            let add = _mm256_loadu_si256(add.as_ptr().add(offset).cast());
            _mm256_storeu_si256(
                a.as_mut_ptr().add(offset).cast(),
                _mm256_add_epi16(_mm256_sub_epi16(v, sub), add),
            );
        }
        for i in end..len {
            a[i] = a[i].wrapping_sub(sub[i]).wrapping_add(add[i]);
        }
        return;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: all slices have the same validated L1 length. Each v128 access covers
    // eight in-range i16 elements and the scalar tail follows the last vector.
    unsafe {
        use std::arch::wasm32::*;
        let chunks = a.len().min(sub.len()).min(add.len()) / 8;
        for i in 0..chunks {
            let offset = i * 8;
            let va = v128_load(a.as_ptr().add(offset).cast::<v128>());
            let vs = v128_load(sub.as_ptr().add(offset).cast::<v128>());
            let vd = v128_load(add.as_ptr().add(offset).cast::<v128>());
            v128_store(a.as_mut_ptr().add(offset).cast::<v128>(), i16x8_add(i16x8_sub(va, vs), vd));
        }
        for ((a, &sub), &add) in
            a[chunks * 8..].iter_mut().zip(&sub[chunks * 8..]).zip(&add[chunks * 8..])
        {
            *a = a.wrapping_sub(sub).wrapping_add(add);
        }
        return;
    }
    #[allow(unreachable_code)]
    for ((a, &sub), &add) in a.iter_mut().zip(sub).zip(add) {
        *a = a.wrapping_sub(sub).wrapping_add(add);
    }
}
fn double_sub_add_i16(a: &mut [i16], sub0: &[i16], add0: &[i16], sub1: &[i16], add1: &[i16]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    // SAFETY: `end` is a multiple of 16 no larger than the shortest slice, so every 256-bit
    // load/store covers 16 in-range i16 elements; the scalar tail handles the rest.
    unsafe {
        use std::arch::x86_64::*;
        let len = a.len().min(sub0.len()).min(add0.len()).min(sub1.len()).min(add1.len());
        let end = len / 16 * 16;
        for offset in (0..end).step_by(16) {
            let v = _mm256_loadu_si256(a.as_ptr().add(offset).cast());
            let sub0 = _mm256_loadu_si256(sub0.as_ptr().add(offset).cast());
            let add0 = _mm256_loadu_si256(add0.as_ptr().add(offset).cast());
            let sub1 = _mm256_loadu_si256(sub1.as_ptr().add(offset).cast());
            let add1 = _mm256_loadu_si256(add1.as_ptr().add(offset).cast());
            _mm256_storeu_si256(
                a.as_mut_ptr().add(offset).cast(),
                _mm256_add_epi16(
                    _mm256_sub_epi16(_mm256_add_epi16(_mm256_sub_epi16(v, sub0), add0), sub1),
                    add1,
                ),
            );
        }
        for i in end..len {
            a[i] = a[i]
                .wrapping_sub(sub0[i])
                .wrapping_add(add0[i])
                .wrapping_sub(sub1[i])
                .wrapping_add(add1[i]);
        }
        return;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: all slices have the same validated L1 length. Each v128 access covers
    // eight in-range i16 elements and the scalar tail follows the last vector.
    unsafe {
        use std::arch::wasm32::*;
        let chunks = a.len().min(sub0.len()).min(add0.len()).min(sub1.len()).min(add1.len()) / 8;
        for i in 0..chunks {
            let offset = i * 8;
            let va = v128_load(a.as_ptr().add(offset).cast::<v128>());
            let vs0 = v128_load(sub0.as_ptr().add(offset).cast::<v128>());
            let vd0 = v128_load(add0.as_ptr().add(offset).cast::<v128>());
            let vs1 = v128_load(sub1.as_ptr().add(offset).cast::<v128>());
            let vd1 = v128_load(add1.as_ptr().add(offset).cast::<v128>());
            let result = i16x8_add(i16x8_sub(i16x8_add(i16x8_sub(va, vs0), vd0), vs1), vd1);
            v128_store(a.as_mut_ptr().add(offset).cast::<v128>(), result);
        }
        for ((((a, &sub0), &add0), &sub1), &add1) in a[chunks * 8..]
            .iter_mut()
            .zip(&sub0[chunks * 8..])
            .zip(&add0[chunks * 8..])
            .zip(&sub1[chunks * 8..])
            .zip(&add1[chunks * 8..])
        {
            *a = a.wrapping_sub(sub0).wrapping_add(add0).wrapping_sub(sub1).wrapping_add(add1);
        }
        return;
    }
    #[allow(unreachable_code)]
    for ((((a, &sub0), &add0), &sub1), &add1) in
        a.iter_mut().zip(sub0).zip(add0).zip(sub1).zip(add1)
    {
        *a = a.wrapping_sub(sub0).wrapping_add(add0).wrapping_sub(sub1).wrapping_add(add1);
    }
}
fn add_i32(a: &mut [i32], b: &[i32]) {
    for (a, &b) in a.iter_mut().zip(b) {
        *a = a.wrapping_add(b);
    }
}
fn sub_i32(a: &mut [i32], b: &[i32]) {
    for (a, &b) in a.iter_mut().zip(b) {
        *a = a.wrapping_sub(b);
    }
}

fn sqr_transform_without_threat<const QA: i16, const SHIFT: i32>(
    us: &[i16],
    them: &[i16],
    output: &mut [u8],
) {
    let half = us.len() / 2;
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    let processed = {
        sqr_transform_avx2::<QA, SHIFT>(us, None, them, None, output);
        half
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let mut processed = 0;
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "x86_64", target_feature = "avx2")
    )))]
    let processed = 0;

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: both accumulator slices have the same even L1 length and `output` has L1
    // elements. The loop condition reserves 16 elements in each half before every load/store.
    unsafe {
        use std::arch::wasm32::*;
        let zero = i16x8_splat(0);
        let max = i16x8_splat(QA);
        for (acc, out_offset) in [(us, 0usize), (them, half)] {
            let mut offset = 0;
            while offset + 16 <= half {
                let a0 = v128_load(acc.as_ptr().add(offset).cast::<v128>());
                let b0 = v128_load(acc.as_ptr().add(half + offset).cast::<v128>());
                let a1 = v128_load(acc.as_ptr().add(offset + 8).cast::<v128>());
                let b1 = v128_load(acc.as_ptr().add(half + offset + 8).cast::<v128>());
                let product0 = u16x8_shr(
                    i16x8_mul(
                        i16x8_min(i16x8_max(a0, zero), max),
                        i16x8_min(i16x8_max(b0, zero), max),
                    ),
                    SHIFT as u32,
                );
                let product1 = u16x8_shr(
                    i16x8_mul(
                        i16x8_min(i16x8_max(a1, zero), max),
                        i16x8_min(i16x8_max(b1, zero), max),
                    ),
                    SHIFT as u32,
                );
                v128_store(
                    output.as_mut_ptr().add(out_offset + offset).cast::<v128>(),
                    u8x16_narrow_i16x8(product0, product1),
                );
                offset += 16;
            }
            processed = offset;
        }
    }

    for i in processed..half {
        output[i] = ((u32::from(us[i].clamp(0, QA) as u16)
            * u32::from(us[half + i].clamp(0, QA) as u16))
            >> SHIFT) as u8;
        output[half + i] = ((u32::from(them[i].clamp(0, QA) as u16)
            * u32::from(them[half + i].clamp(0, QA) as u16))
            >> SHIFT) as u8;
    }
}

fn sqr_transform_with_threat<const QA: i16, const SHIFT: i32>(
    us: &[i16],
    us_threat: &[i16],
    them: &[i16],
    them_threat: &[i16],
    output: &mut [u8],
) {
    let half = us.len() / 2;
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    let processed = {
        sqr_transform_avx2::<QA, SHIFT>(us, Some(us_threat), them, Some(them_threat), output);
        half
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let mut processed = 0;
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "x86_64", target_feature = "avx2")
    )))]
    let processed = 0;

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    // SAFETY: all four accumulator slices have the same even L1 length and `output` has L1
    // elements. The loop condition reserves 16 elements in each half before every load/store.
    unsafe {
        use std::arch::wasm32::*;
        let zero = i16x8_splat(0);
        let max = i16x8_splat(QA);
        for (acc, threat, out_offset) in [(us, us_threat, 0usize), (them, them_threat, half)] {
            let mut offset = 0;
            while offset + 16 <= half {
                let a0 = i16x8_add(
                    v128_load(acc.as_ptr().add(offset).cast::<v128>()),
                    v128_load(threat.as_ptr().add(offset).cast::<v128>()),
                );
                let b0 = i16x8_add(
                    v128_load(acc.as_ptr().add(half + offset).cast::<v128>()),
                    v128_load(threat.as_ptr().add(half + offset).cast::<v128>()),
                );
                let a1 = i16x8_add(
                    v128_load(acc.as_ptr().add(offset + 8).cast::<v128>()),
                    v128_load(threat.as_ptr().add(offset + 8).cast::<v128>()),
                );
                let b1 = i16x8_add(
                    v128_load(acc.as_ptr().add(half + offset + 8).cast::<v128>()),
                    v128_load(threat.as_ptr().add(half + offset + 8).cast::<v128>()),
                );
                let product0 = u16x8_shr(
                    i16x8_mul(
                        i16x8_min(i16x8_max(a0, zero), max),
                        i16x8_min(i16x8_max(b0, zero), max),
                    ),
                    SHIFT as u32,
                );
                let product1 = u16x8_shr(
                    i16x8_mul(
                        i16x8_min(i16x8_max(a1, zero), max),
                        i16x8_min(i16x8_max(b1, zero), max),
                    ),
                    SHIFT as u32,
                );
                v128_store(
                    output.as_mut_ptr().add(out_offset + offset).cast::<v128>(),
                    u8x16_narrow_i16x8(product0, product1),
                );
                offset += 16;
            }
            processed = offset;
        }
    }

    for i in processed..half {
        let us0 = us[i].wrapping_add(us_threat[i]);
        let us1 = us[half + i].wrapping_add(us_threat[half + i]);
        let them0 = them[i].wrapping_add(them_threat[i]);
        let them1 = them[half + i].wrapping_add(them_threat[half + i]);
        output[i] = ((u32::from(us0.clamp(0, QA) as u16) * u32::from(us1.clamp(0, QA) as u16))
            >> SHIFT) as u8;
        output[half + i] = ((u32::from(them0.clamp(0, QA) as u16)
            * u32::from(them1.clamp(0, QA) as u16))
            >> SHIFT) as u8;
    }
}
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
fn sqr_transform_avx2<const QA: i16, const SHIFT: i32>(
    us: &[i16],
    us_threat: Option<&[i16]>,
    them: &[i16],
    them_threat: Option<&[i16]>,
    output: &mut [u8],
) {
    use std::arch::x86_64::*;
    let half = us.len() / 2;
    let (us, them) = (&us[..half * 2], &them[..half * 2]);
    let us_threat = us_threat.map(|t| &t[..half * 2]);
    let them_threat = them_threat.map(|t| &t[..half * 2]);
    let output = &mut output[..half * 2];
    // SAFETY: every slice was re-sliced to exactly `2 * half` elements above. `end` is a multiple of 16 no larger than `half`, so each 256-bit load
    // and 128-bit store stays inside its half.
    unsafe {
        let zero = _mm256_setzero_si256();
        let max = _mm256_set1_epi16(QA);
        for (acc, threat, out_offset) in [(us, us_threat, 0), (them, them_threat, half)] {
            let end = half / 16 * 16;
            for i in (0..end).step_by(16) {
                let mut a = _mm256_loadu_si256(acc.as_ptr().add(i).cast());
                let mut b = _mm256_loadu_si256(acc.as_ptr().add(half + i).cast());
                if let Some(t) = threat {
                    a = _mm256_add_epi16(a, _mm256_loadu_si256(t.as_ptr().add(i).cast()));
                    b = _mm256_add_epi16(b, _mm256_loadu_si256(t.as_ptr().add(half + i).cast()));
                }
                a = _mm256_min_epi16(_mm256_max_epi16(a, zero), max);
                b = _mm256_min_epi16(_mm256_max_epi16(b, zero), max);
                let product = _mm256_srli_epi16::<SHIFT>(_mm256_mullo_epi16(a, b));
                let packed = _mm_packus_epi16(
                    _mm256_castsi256_si128(product),
                    _mm256_extracti128_si256::<1>(product),
                );
                _mm_storeu_si128(output.as_mut_ptr().add(out_offset + i).cast(), packed);
            }
            for i in end..half {
                let a = acc[i].wrapping_add(threat.map_or(0, |t| t[i])).clamp(0, QA) as u32;
                let b = acc[half + i].wrapping_add(threat.map_or(0, |t| t[half + i])).clamp(0, QA)
                    as u32;
                output[out_offset + i] = ((a * b) >> SHIFT) as u8;
            }
        }
    }
}
fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

#[cfg(feature = "layerstack-arch")]
pub(super) fn static_compatible_input_dimensions(arch: &str, feature: FeatureSet) -> bool {
    let feature = match feature {
        FeatureSet::HalfKP => RuntimeLsFeature::HalfKP,
        FeatureSet::HalfKaHmMerged => RuntimeLsFeature::HalfKaHmMerged,
        FeatureSet::HalfKaSplit => RuntimeLsFeature::HalfKaSplit,
        FeatureSet::HalfKaMerged => RuntimeLsFeature::HalfKaMerged,
        FeatureSet::HalfKaHmSplit => RuntimeLsFeature::HalfKaHmSplit,
        _ => return false,
    };
    parse_ft_input_dimensions(arch, feature, 0).is_ok()
}

fn parse_ft_input_dimensions(
    arch: &str,
    feature: RuntimeLsFeature,
    threat_dimensions: usize,
) -> io::Result<usize> {
    let reported = parse_feature_input_dimensions(arch)
        .ok_or_else(|| invalid("missing FT input dimensions"))?;
    let input_dimensions = feature.dimensions();

    // Threat weights are stored in a separate block after the FT (and optional PSQT) data. Some
    // exporters report only the FT dimension in `Features=...`, while older tatara models report
    // FT + Threat there. Normalize both header conventions to the actual FT row count.
    if reported == input_dimensions {
        return Ok(input_dimensions);
    }
    if threat_dimensions != 0 && input_dimensions.checked_add(threat_dimensions) == Some(reported) {
        return Ok(input_dimensions);
    }

    Err(invalid(format!(
        "FT input dimension mismatch: header={reported}, runtime={input_dimensions}, threat={threat_dimensions}"
    )))
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "layerstack-arch")]
    use std::fs::File;
    #[cfg(feature = "layerstack-arch")]
    use std::io::BufReader;
    use std::io::Cursor;
    use std::sync::Arc;

    use super::*;
    use crate::nnue::accumulator_stack_variant::AccumulatorStackVariant;
    use crate::nnue::evaluator::NNUEEvaluator;
    use crate::nnue::net_delta::{NetCoefficientId, NetDelta, NetTensorKind};
    use crate::nnue::network::NNUENetwork;
    #[cfg(feature = "layerstack-arch")]
    use crate::nnue::network::set_layer_stack_bucket_mode;
    #[cfg(feature = "layerstack-arch")]
    use crate::nnue::network_layer_stacks::LayerStacksNetwork;
    use crate::position::SFEN_HIRATE;
    use crate::types::Move;

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn dynamic_network_size() {
        // AVX2 以上のビルドでは駒の重みの格納形式に 8 バイトを使う。
        let expected = if cfg!(target_feature = "avx2") {
            328
        } else {
            320
        };
        assert_eq!(std::mem::size_of::<DynamicLayerStacksNetwork>(), expected);
    }

    #[test]
    fn loads_and_evaluates_a_net_with_64_spec_buckets() {
        let mut model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            73_305,
            2,
            3,
            5,
            64,
        );
        let layout =
            super::super::net_bin_layout::LayerStacksBinLayout::from_bytes(&model.bytes).unwrap();
        for (index, bucket) in layout.buckets.iter().enumerate() {
            model.bytes[bucket.output.biases.clone()]
                .copy_from_slice(&(14 * index as i32).to_le_bytes());
            model.bytes[bucket.output.weights.clone()].fill(0);
            model.bytes[bucket.l1.biases.clone()].fill(0);
            model.bytes[bucket.l1.weights.clone()].fill(0);
        }

        let arch_len = u32::from_le_bytes(model.bytes[8..12].try_into().unwrap()) as usize;
        let with_token = |token: &str| {
            let mut bytes = model.bytes.clone();
            bytes[8..12].copy_from_slice(&((arch_len + token.len()) as u32).to_le_bytes());
            bytes.splice(12 + arch_len..12 + arch_len, token.bytes());
            bytes
        };
        let load = |token| {
            DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(with_token(token)),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
        };
        let network =
            load(",fv_scale=14,ls_bucket=handmajor4+ownking:2/3/7+oppking:2/3/7").unwrap();
        assert_eq!(network.bucket_spec().unwrap().num_buckets(), 64);
        let mut pos = Position::new();
        pos.set_sfen("4K4/9/9/9/9/9/9/9/4k4 b Rb 1").unwrap();
        let mut stack = network.new_stack();
        network.refresh(&pos, &mut stack);
        assert_eq!(network.evaluate(&pos, &mut stack).raw(), 63);

        for (token, message) in [
            (",PSQT=64", "LayerStacks nets with PSQT support at most 32 buckets"),
            (",ls_bucket=ownking:2", "the network stores 64"),
            (",ls_bucket=ownking:0", "invalid ls_bucket"),
            (",ls_bucket=ownking:2,ls_bucket=oppking:2", "duplicate ls_bucket"),
        ] {
            let error = load(token).err().expect("invalid bucket spec");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn layer_stacks_raw_extensions_reject_truncation_before_reading_tensor() {
        let threat_dimensions = {
            #[cfg(feature = "nnue-threat")]
            {
                // 動的ローダーは profile 0 以外のビルドで Threat 付きモデルを拒否する。
                if crate::nnue::threat_exclusion::THREAT_PROFILE_ID == 0 {
                    super::super::threat_features::THREAT_DIMENSIONS
                } else {
                    0
                }
            }
            #[cfg(not(feature = "nnue-threat"))]
            {
                0
            }
        };
        let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            73_305,
            2,
            3,
            5,
            2,
        );
        let layout =
            super::super::net_bin_layout::LayerStacksBinLayout::from_bytes(&model.bytes).unwrap();
        let mut arch =
            "Features=HalfKaHmMerged[73305->2x2],LayerStacks,l2=3,l3=5,PSQT=2".to_owned();
        if threat_dimensions != 0 {
            arch.push_str(&format!(",Threat={threat_dimensions},ThreatProfile=0"));
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&NNUE_VERSION_LAYERSTACK_NUM_BUCKETS.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
        bytes.extend_from_slice(arch.as_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(
            &model.bytes[layout.feature_transformer.hash.start..layout.buckets[0].fc_hash.start],
        );
        bytes.resize(bytes.len() + 2 * 4, 0);
        let psqt_start = bytes.len();
        bytes.resize(bytes.len() + 73_305 * 2 * 4, 0);
        if threat_dimensions != 0 {
            bytes.extend_from_slice(&0u32.to_le_bytes());
        }
        let threat_start = bytes.len();
        bytes.resize(bytes.len() + threat_dimensions * 2, 0);
        let dense_start = bytes.len();
        bytes.extend_from_slice(&model.bytes[layout.buckets[0].fc_hash.start..]);
        let mut reader = Cursor::new(&bytes);
        let network = DynamicLayerStacksNetwork::read_with_source(
            &mut reader,
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        assert_eq!(network.psqt_weights.len(), 73_305 * 2);
        assert_eq!(network.threat_weights.len(), threat_dimensions * 2);
        assert_eq!(network.buckets.len(), 2);
        assert_eq!(reader.position(), bytes.len() as u64);

        if threat_dimensions != 0 {
            let mut mismatched = bytes.clone();
            mismatched[threat_start - 4..threat_start].copy_from_slice(&5u32.to_le_bytes());
            let error = DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(mismatched),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .err()
            .unwrap();
            assert!(error.to_string().contains("header ThreatProfile=0, stored id=5"), "{error}");
        }

        #[cfg(feature = "prepacked-nnue")]
        {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let directory = std::env::temp_dir()
                .join(format!("rshogi-nnue-extensions-{}-{nonce}", std::process::id()));
            std::fs::create_dir(&directory).unwrap();
            let source = directory.join("source.bin");
            let output = directory.join("packed.bin");
            std::fs::write(&source, &bytes).unwrap();
            super::super::prepacked::pack_layer_stacks(&source, &output).unwrap();
            let packed = super::super::prepacked::PackedModel::open(&output).unwrap();
            let loaded = DynamicLayerStacksNetwork::read_with_source(
                &mut packed.metadata().unwrap(),
                None,
                Some(&packed),
            )
            .unwrap();
            packed.finish().unwrap();
            assert!(
                piece_weights::coefficients(&network.ft_weights)
                    .eq(piece_weights::coefficients(&loaded.ft_weights))
            );
            assert_eq!(&*network.psqt_weights, &*loaded.psqt_weights);
            assert_eq!(&*network.threat_weights, &*loaded.threat_weights);
            drop(loaded);
            drop(packed);
            std::fs::remove_file(source).unwrap();
            std::fs::remove_file(output).unwrap();
            std::fs::remove_dir(directory).unwrap();
        }

        for (end, expected_position) in [
            (psqt_start, psqt_start),
            (threat_start, threat_start),
            (dense_start + 4, dense_start + 4),
        ] {
            let mut reader = Cursor::new(&bytes[..end]);
            let error = DynamicLayerStacksNetwork::read_with_source(
                &mut reader,
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .err()
            .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
            assert_eq!(reader.position(), expected_position as u64);
        }
    }

    #[test]
    fn progress_weights_snapshot_controls_routing_until_stack_reset() {
        use crate::nnue::network::{
            SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS, configure_layer_stack_routing,
            layer_stack_routing_test_guard, reset_layer_stack_progress_buckets,
            reset_layer_stack_progress_kpabs_weights, set_layer_stack_progress_kpabs_weights,
        };
        let _guard = layer_stack_routing_test_guard();
        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 4, Some(4)).unwrap();
        set_layer_stack_progress_kpabs_weights(
            vec![-0.125; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
        )
        .unwrap();
        let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            2,
            2,
            1,
            4,
        );
        let mut net = DynamicLayerStacksNetwork::read_with_source(
            &mut Cursor::new(&model.bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        for (index, bucket) in net.buckets.iter_mut().enumerate() {
            bucket.l1 = zero_affine(2, 2);
            bucket.l2 = zero_affine(2, 1);
            let mut output = vec![0; 4 + padded_input(1)];
            output[..4].copy_from_slice(&(index as i32 * 8192).to_le_bytes());
            bucket.output = DynamicAffine::read(&mut Cursor::new(output), 1, 1).unwrap();
        }
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut stack = net.new_stack();
        net.refresh(&pos, &mut stack);
        let original = net.evaluate(&pos, &mut stack);
        set_layer_stack_progress_kpabs_weights(
            vec![0.125; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
        )
        .unwrap();
        let mut fresh = net.new_stack();
        net.refresh(&pos, &mut fresh);
        let replacement = net.evaluate(&pos, &mut fresh);
        assert_ne!(original, replacement);
        assert_eq!(net.evaluate(&pos, &mut stack), original);
        stack.reset();
        net.refresh(&pos, &mut stack);
        assert_eq!(net.evaluate(&pos, &mut stack), replacement);
        reset_layer_stack_progress_kpabs_weights();
        assert_eq!(net.evaluate(&pos, &mut stack), replacement);
        stack.reset();
        net.refresh(&pos, &mut stack);
        let zero = net.evaluate(&pos, &mut stack);
        assert_ne!(zero, original);
        assert_ne!(zero, replacement);
        reset_layer_stack_progress_buckets();
    }

    #[test]
    fn qa255_net_refresh_matches_incremental_evaluation() {
        use crate::nnue::accumulator_layer_stacks::AccumulatorLayerStacks;
        use crate::nnue::net_bin_layout::LayerStacksBinLayout;
        use crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks;
        use crate::nnue::network_layer_stacks::NetworkLayerStacks;

        const N: usize = 64;
        type Fixed = NetworkLayerStacks<N, 16, 30, 32, HalfKaHmMergedSpec>;
        let mut model = build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            N,
            16,
            32,
            2,
        );
        // L1 skip の先頭係数だけを残して FT 先頭要素を評価値から直接確認する。
        let layout = LayerStacksBinLayout::from_bytes(&model.bytes).unwrap();
        for bucket in layout.buckets {
            model.bytes[bucket.l1.biases].fill(0);
            let weights = &mut model.bytes[bucket.l1.weights];
            weights.fill(0);
            weights[15 * N] = 28;
            model.bytes[bucket.output.biases].fill(0);
            model.bytes[bucket.output.weights].fill(0);
        }
        model.bytes[model.ft_biases..model.ft_biases + N].fill(40);
        let arch_end = 12 + layout.architecture.len();
        let with_arch = |suffix: &str| {
            let mut bytes = Vec::with_capacity(model.bytes.len() + suffix.len());
            bytes.extend_from_slice(&model.bytes[..8]);
            bytes.extend_from_slice(
                &((layout.architecture.len() + suffix.len()) as u32).to_le_bytes(),
            );
            bytes.extend_from_slice(&model.bytes[12..arch_end]);
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.extend_from_slice(&model.bytes[arch_end..]);
            Cursor::new(bytes)
        };
        let mut bytes = with_arch(",qa=255,ls_bucket=ownking:5,fv_scale=28");
        let dynamic = DynamicLayerStacksNetwork::read_with_source(
            &mut bytes,
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        bytes.set_position(0);
        let fixed = Fixed::read(&mut bytes).unwrap();
        for suffix in [",qa=128", ",qa=abc"] {
            let mut bytes = with_arch(suffix);
            let dynamic_error = DynamicLayerStacksNetwork::read_with_source(
                &mut bytes,
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .err()
            .unwrap();
            bytes.set_position(0);
            let fixed_error = Fixed::read(&mut bytes).err().unwrap();
            for error in [dynamic_error, fixed_error] {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("LayerStacks qa"));
            }
        }

        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut incremental = dynamic.new_stack();
        dynamic.refresh(&pos, &mut incremental);
        let mut fixed_incremental = AccumulatorLayerStacks::new();
        fixed.refresh_accumulator(&pos, &mut fixed_incremental);
        for (ply, move_text) in
            [None, Some("7g7f"), Some("3c3d"), Some("5i6h")].into_iter().enumerate()
        {
            if let Some(move_text) = move_text {
                let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                incremental.push(dirty);
                dynamic.ensure(&pos, &mut incremental);
                let mut updated = AccumulatorLayerStacks::new();
                fixed.update_accumulator(&pos, &dirty, &mut updated, &fixed_incremental);
                fixed_incremental = updated;
            }
            let mut refreshed = dynamic.new_stack();
            dynamic.refresh(&pos, &mut refreshed);
            assert_current_accumulators_equal(&incremental, &refreshed, N);
            let acc = fixed_incremental.get(pos.side_to_move() as usize);
            let (a, b) = (i32::from(acc[0]), i32::from(acc[N / 2]));
            assert!((1..128).contains(&a) && (1..128).contains(&b));
            let expected = Value::new((a * b) >> 9);
            assert_ne!(expected, Value::new((a * b) >> 7));
            assert_eq!(fixed.evaluate(&pos, &fixed_incremental), expected, "ply {ply}");
            assert_eq!(dynamic.evaluate(&pos, &mut incremental), expected, "ply {ply}");
            assert_eq!(dynamic.evaluate(&pos, &mut refreshed), expected, "ply {ply}");
        }
    }

    #[test]
    fn runtime_l2_32_and_64_match_static_and_refresh() {
        fn compare<const FT_OUT: usize, const WIDTH: usize>() {
            use crate::nnue::accumulator_layer_stacks::AccumulatorLayerStacks;
            use crate::nnue::net_delta::test_utils::{
                SyntheticFtConfig, SyntheticFtEncoding, SyntheticFtValues,
                build_synthetic_layer_stacks_with_ft_values,
            };
            use crate::nnue::network_layer_stacks::NetworkLayerStacks;
            let model = build_synthetic_layer_stacks_with_ft_values(
                "HalfKaHmMerged",
                HalfKaHmMergedFeatureSet::DIMENSIONS,
                FT_OUT,
                16,
                WIDTH,
                8,
                SyntheticFtConfig {
                    encoding: SyntheticFtEncoding::Leb128Combined,
                    values: SyntheticFtValues::SignedBoundaries,
                },
            );
            let dynamic = DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(&model.bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap();
            let fixed =
                NetworkLayerStacks::<FT_OUT, 16, 30, 32, HalfKaHmMergedSpec, WIDTH>::read_with_source(
                    &mut Cursor::new(&model.bytes),
                    None,
                    #[cfg(feature = "prepacked-nnue")]
                    None,
                )
                .unwrap();
            assert_eq!(dynamic.piece_ft_storage(), "i16");
            assert_eq!(fixed.feature_transformer.piece_ft_storage(), "i16");
            assert_eq!(dynamic.spec.l3, WIDTH);
            assert_eq!(dynamic.num_buckets, 8);
            let mut pos = Position::new();
            pos.set_sfen(SFEN_HIRATE).unwrap();
            let mut stack = dynamic.new_stack();
            dynamic.refresh(&pos, &mut stack);
            let mut acc = AccumulatorLayerStacks::<FT_OUT>::new();
            for move_text in ["7g7f", "3c3d", "8h2b+", "3a2b", "B*7g", "B*3c", "5i6h"] {
                let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
                assert!(pos.is_legal(mv));
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                stack.push(dirty);
                dynamic.ensure(&pos, &mut stack);
                fixed.refresh_accumulator(&pos, &mut acc);
                assert_eq!(stack.test_accumulation(), acc.accumulation.as_flattened());
                let expected = fixed.evaluate(&pos, &acc);
                assert_eq!(
                    dynamic.evaluate(&pos, &mut stack),
                    expected,
                    "width={WIDTH}, move={move_text}"
                );
                let mut fresh = dynamic.new_stack();
                dynamic.refresh(&pos, &mut fresh);
                assert_eq!(dynamic.evaluate(&pos, &mut fresh), expected);
            }
        }
        let _guard = crate::nnue::network::layer_stack_routing_test_guard();
        crate::nnue::reset_layer_stack_progress_kpabs_weights();
        crate::nnue::configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 8, Some(8))
            .unwrap();
        compare::<64, 32>();
        compare::<1024, 64>();
        crate::nnue::reset_layer_stack_progress_buckets();
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn static_dispatch_matches_dynamic() {
        use crate::nnue::accumulator_layer_stacks::AccumulatorLayerStacks;
        use crate::nnue::network_layer_stacks::NetworkLayerStacks;
        let _guard = crate::nnue::network::layer_stack_routing_test_guard();
        let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            1536,
            16,
            32,
            9,
        );
        let static_net = LayerStacksNetwork::read_auto_dims_with_source(
            &mut Cursor::new(&model.bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        let static_net = Arc::new(NNUENetwork::LayerStacks(Arc::new(static_net)));
        let dynamic = Arc::new(
            DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(&model.bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap(),
        );
        assert_eq!(
            static_net.architecture_name(),
            NNUENetwork::DynamicLayerStacks(Arc::clone(&dynamic)).architecture_name()
        );
        let fixed = NetworkLayerStacks::<1536, 16, 30, 32, HalfKaHmMergedSpec>::read_with_source(
            &mut Cursor::new(&model.bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        for mode in [
            LayerStackBucketMode::ProgressKPAbs,
            LayerStackBucketMode::ProgressKPAbsQ16,
            LayerStackBucketMode::KingRank9,
        ] {
            crate::nnue::reset_layer_stack_progress_kpabs_weights();
            if matches!(mode, LayerStackBucketMode::ProgressKPAbs) {
                crate::nnue::set_layer_stack_progress_kpabs_weights(
                    vec![0.125; crate::nnue::SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
                )
                .unwrap();
            }
            if matches!(mode, LayerStackBucketMode::ProgressKPAbsQ16) {
                crate::nnue::set_layer_stack_progress_kpabs_q16_weights(
                    (0..crate::nnue::SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS)
                        .map(|i| ((i * 7919 % 20001) as i32) - 10000)
                        .collect(),
                )
                .unwrap();
            }
            crate::nnue::configure_layer_stack_routing(
                mode,
                9,
                if matches!(mode, LayerStackBucketMode::KingRank9) {
                    None
                } else {
                    Some(8)
                },
            )
            .unwrap();
            let mut pos = Position::new();
            pos.set_sfen(SFEN_HIRATE).unwrap();
            let mut stack = dynamic.new_stack();
            dynamic.refresh(&pos, &mut stack);
            let mut acc = AccumulatorLayerStacks::<1536>::new();
            let mut static_incremental =
                crate::nnue::search_evaluator::SearchEvaluator::from_network(&static_net);
            let mut seen_buckets = std::collections::HashSet::new();
            for move_text in ["7g7f", "3c3d", "8h2b+", "3a2b", "B*7g", "B*3c", "5i6h"] {
                if matches!(mode, LayerStackBucketMode::ProgressKPAbsQ16) {
                    let weights = super::super::progress_q16::snapshot_weights();
                    seen_buckets.insert(super::super::progress_q16::bucket_with_weights(
                        &pos,
                        9,
                        weights.as_deref(),
                    ));
                }
                fixed.refresh_accumulator(&pos, &mut acc);
                let expected = fixed.evaluate(&pos, &acc);
                assert_eq!(static_incremental.evaluate(&pos), expected);
                assert_eq!(dynamic.evaluate(&pos, &mut stack), expected);
                let mut fresh = dynamic.new_stack();
                dynamic.refresh(&pos, &mut fresh);
                assert_eq!(dynamic.evaluate(&pos, &mut fresh), expected);
                let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                static_incremental.push(dirty);
                stack.push(dirty);
                dynamic.ensure(&pos, &mut stack);
            }
            if matches!(mode, LayerStackBucketMode::ProgressKPAbsQ16) {
                assert!(seen_buckets.len() > 1, "Q16 routing did not change bucket");
            }
            for (sfen, moves) in [
                (
                    "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
                    ["3c3d", "2g2f"],
                ),
                (
                    "lnsgkgsnl/1r5b1/pppppp1pp/6p2/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL b - 3",
                    ["2g2f", "8c8d"],
                ),
            ] {
                pos.set_sfen(sfen).unwrap();
                let mut dynamic_stack = dynamic.new_stack();
                dynamic.refresh(&pos, &mut dynamic_stack);
                let mut static_stack =
                    crate::nnue::search_evaluator::SearchEvaluator::from_network(&static_net);
                for mv in moves {
                    fixed.refresh_accumulator(&pos, &mut acc);
                    let expected = fixed.evaluate(&pos, &acc);
                    assert_eq!(dynamic.evaluate(&pos, &mut dynamic_stack), expected);
                    assert_eq!(static_stack.evaluate(&pos), expected);
                    let mv = pos.to_move(Move::from_usi(mv).unwrap()).unwrap();
                    assert!(pos.is_legal(mv));
                    let dirty = pos.do_move(mv, pos.gives_check(mv));
                    dynamic_stack.push(dirty);
                    dynamic.ensure(&pos, &mut dynamic_stack);
                    static_stack.push(dirty);
                }
                fixed.refresh_accumulator(&pos, &mut acc);
                let expected = fixed.evaluate(&pos, &acc);
                assert_eq!(dynamic.evaluate(&pos, &mut dynamic_stack), expected);
                assert_eq!(static_stack.evaluate(&pos), expected);
            }
        }
        crate::nnue::reset_layer_stack_progress_kpabs_weights();
        crate::nnue::reset_layer_stack_progress_kpabs_q16_weights();
        crate::nnue::reset_layer_stack_progress_buckets();
    }

    #[cfg(all(
        feature = "layerstack-arch",
        any(feature = "layerstacks-1536x15x32", feature = "layerstacks-1024x15x64"),
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn static_dispatch_selection() {
        fn check(ft: usize, l2: usize) {
            let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
                "HalfKaHmMerged",
                HalfKaHmMergedFeatureSet::DIMENSIONS,
                ft,
                16,
                l2,
                9,
            );
            let selected = NNUENetwork::read(&mut Cursor::new(&model.bytes)).unwrap();
            if cfg!(feature = "nnue-progress-diff") || cfg!(feature = "nnue-effect-bucket") {
                assert!(matches!(selected, NNUENetwork::DynamicLayerStacks(_)));
            } else {
                assert!(matches!(selected, NNUENetwork::LayerStacks(_)));
            }
        }
        #[cfg(feature = "layerstacks-1536x15x32")]
        check(1536, 32);
        #[cfg(feature = "layerstacks-1024x15x64")]
        check(1024, 64);
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn static_dispatch_material_prepare() {
        let _guard = crate::eval::material::test_support::lock_material();
        let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            1536,
            16,
            32,
            9,
        );
        let fixed = LayerStacksNetwork::read_auto_dims_with_source(
            &mut Cursor::new(&model.bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();
        let selected = NNUENetwork::LayerStacks(Arc::new(fixed));
        crate::eval::material::set_material_level(crate::eval::material::MaterialLevel::Lv1);
        let mut evaluator = crate::nnue::search_evaluator::SearchEvaluator::Uninitialized;
        evaluator.prepare(Some(Arc::new(selected)));
        assert!(matches!(
            evaluator,
            crate::nnue::search_evaluator::SearchEvaluator::Material { .. }
        ));
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn static_dispatch_header_and_delta_equivalence() {
        use crate::nnue::net_delta::{NetCoefficientId, NetDelta, NetTensorKind};
        let _guard = crate::nnue::network::layer_stack_routing_test_guard();
        for (feature, dimensions, buckets, legacy) in [
            ("HalfKA_hm", HalfKaHmMergedFeatureSet::DIMENSIONS, 9, true),
            ("HalfKaHmMerged", HalfKaHmMergedFeatureSet::DIMENSIONS, 8, false),
            #[cfg(feature = "ft-halfkp")]
            ("HalfKP", HalfKPFeatureSet::DIMENSIONS, 9, false),
        ] {
            let mut bytes = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
                feature, dimensions, 1536, 16, 32, buckets,
            )
            .bytes;
            let len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
            let end = 12 + len;
            let extra = ",fv_scale=28";
            bytes.splice(end..end, extra.bytes());
            bytes[8..12].copy_from_slice(&((len + extra.len()) as u32).to_le_bytes());
            if legacy {
                bytes[..4].copy_from_slice(&0x7AF32F20u32.to_le_bytes());
                bytes.drain(end + extra.len()..end + extra.len() + 4);
            }
            let fixed = LayerStacksNetwork::read_auto_dims_with_source(
                &mut Cursor::new(&bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap();
            let dynamic = DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(&bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap();
            let mut fixed = NNUENetwork::LayerStacks(Arc::new(fixed));
            let mut dynamic = NNUENetwork::DynamicLayerStacks(Arc::new(dynamic));
            let deltas: Vec<_> = (0..buckets)
                .map(|bucket| NetDelta {
                    id: NetCoefficientId {
                        kind: NetTensorKind::OutputBias,
                        bucket: Some(bucket),
                        index: 0,
                    },
                    delta: 320,
                })
                .collect();
            fixed.apply_net_deltas(&deltas).unwrap();
            dynamic.apply_net_deltas(&deltas).unwrap();
            crate::nnue::configure_layer_stack_routing(
                LayerStackBucketMode::ProgressKPAbs,
                buckets,
                Some(buckets),
            )
            .unwrap();
            let mut pos = Position::new();
            pos.set_sfen(SFEN_HIRATE).unwrap();
            let mut a =
                crate::nnue::search_evaluator::SearchEvaluator::from_network(&Arc::new(fixed));
            let mut b =
                crate::nnue::search_evaluator::SearchEvaluator::from_network(&Arc::new(dynamic));
            assert_eq!(a.evaluate(&pos), b.evaluate(&pos));
        }
        crate::nnue::reset_layer_stack_progress_buckets();
    }

    #[cfg(all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged"
    ))]
    #[test]
    fn static_dispatch_falls_back_to_dynamic() {
        fn replace_arch(bytes: &mut Vec<u8>, extra: &str) {
            let len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
            let mut arch = String::from_utf8(bytes[12..12 + len].to_vec()).unwrap();
            arch.push_str(extra);
            bytes.splice(12..12 + len, arch.bytes());
            bytes[8..12].copy_from_slice(&(arch.len() as u32).to_le_bytes());
        }
        let model = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            1536,
            16,
            32,
            9,
        );
        let mut routing = model.bytes.clone();
        replace_arch(&mut routing, ",ls_bucket=ownking:1/2/3/4/5/6/7/8");
        assert!(matches!(
            NNUENetwork::read(&mut Cursor::new(routing)).unwrap(),
            NNUENetwork::DynamicLayerStacks(_)
        ));
        let layout =
            super::super::net_bin_layout::LayerStacksBinLayout::from_bytes(&model.bytes).unwrap();
        let mut psqt = model.bytes;
        let offset = layout.buckets[0].fc_hash.start;
        psqt.splice(
            offset..offset,
            std::iter::repeat_n(0u8, (1 + HalfKaHmMergedFeatureSet::DIMENSIONS) * 9 * 4),
        );
        replace_arch(&mut psqt, ",PSQT=9");
        assert!(matches!(
            NNUENetwork::read(&mut Cursor::new(psqt)).unwrap(),
            NNUENetwork::DynamicLayerStacks(_)
        ));
        let other = crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HalfKaHmMergedFeatureSet::DIMENSIONS,
            128,
            8,
            16,
            9,
        );
        assert!(matches!(
            NNUENetwork::read(&mut Cursor::new(other.bytes)).unwrap(),
            NNUENetwork::DynamicLayerStacks(_)
        ));
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_feature = "avx2"))]
    #[test]
    fn packed8_dynamic_loads_share_one_segment() {
        use super::super::shared_weights::{test_segment_name, try_share};
        use crate::nnue::net_delta::test_utils::{
            SyntheticFtConfig, SyntheticFtEncoding, SyntheticFtValues,
            build_synthetic_layer_stacks_with_ft_values,
        };

        let width = 16;
        let dimensions = HalfKaHmMergedFeatureSet::DIMENSIONS;
        let mut probe = AlignedBox::<i8>::new_zeroed(dimensions * width);
        try_share(&mut probe, "int8 shared weights test probe");
        let sharing_available = test_segment_name(&probe).is_some();
        drop(probe);

        let model = build_synthetic_layer_stacks_with_ft_values(
            "HalfKaHmMerged",
            dimensions,
            width,
            8,
            16,
            2,
            SyntheticFtConfig {
                encoding: SyntheticFtEncoding::Leb128Combined,
                values: SyntheticFtValues::SingleByteEven,
            },
        );
        let load = || {
            DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(&model.bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap()
        };

        let first = load();
        assert_eq!(first.piece_ft_storage(), "int8");
        if !sharing_available {
            eprintln!("shared weights backend unavailable");
            return;
        }
        let second = load();
        let (PieceWeights::I8(first), PieceWeights::I8(second)) =
            (&first.ft_weights, &second.ft_weights)
        else {
            panic!("both loads must use int8 FT weights");
        };
        let first_segment = test_segment_name(first).expect("first int8 mapping must be shared");
        let second_segment = test_segment_name(second).expect("second int8 mapping must be shared");
        assert_eq!(first_segment, second_segment);
    }

    #[cfg_attr(
        not(all(target_arch = "x86_64", target_feature = "avx2")),
        ignore = "requires an AVX2 or AVX-512F/BW build"
    )]
    #[test]
    fn packed8_dynamic_search_updates_match_i16_with_and_without_vector_tail() {
        use crate::nnue::net_delta::test_utils::{
            SyntheticFtConfig, SyntheticFtEncoding, SyntheticFtValues,
            build_synthetic_layer_stacks_with_ft_values,
        };

        for width in [64, 66] {
            let model = build_synthetic_layer_stacks_with_ft_values(
                "HalfKaHmMerged",
                HalfKaHmMergedFeatureSet::DIMENSIONS,
                width,
                16,
                32,
                3,
                SyntheticFtConfig {
                    encoding: SyntheticFtEncoding::Leb128Combined,
                    values: SyntheticFtValues::SingleByteEven,
                },
            );
            let mut packed = DynamicLayerStacksNetwork::read_with_source(
                &mut Cursor::new(&model.bytes),
                None,
                #[cfg(feature = "prepacked-nnue")]
                None,
            )
            .unwrap();
            packed.bucket_routing = BucketRouting::from_spec(Some("handmajor3".parse().unwrap()));
            let mut reference = packed.clone();
            if packed.piece_ft_storage() == "i16" {
                #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
                if let PieceWeights::I16(weights) = packed.ft_weights {
                    packed.ft_weights = piece_weights::select(weights, None);
                }
            }
            assert_eq!(packed.piece_ft_storage(), "int8");
            let layout =
                super::super::net_bin_layout::LayerStacksBinLayout::from_bytes(&model.bytes)
                    .unwrap();
            let mut ft_bytes = &model.bytes[layout.feature_transformer.hash.end..];
            reference.ft_weights = read_layer_stacks_ft_i16(
                &mut ft_bytes,
                &mut reference.ft_biases,
                HalfKaHmMergedFeatureSet::DIMENSIONS * width,
                AlignedBox::try_new_zeroed,
            )
            .unwrap()
            .into();
            assert_eq!(reference.piece_ft_storage(), "i16");

            let mut pos = Position::new();
            pos.set_sfen(SFEN_HIRATE).unwrap();
            let mut actual = packed.new_stack();
            let mut expected = reference.new_stack();
            packed.ensure(&pos, &mut actual);
            reference.ensure(&pos, &mut expected);
            let moves = [
                "7g7f", "3c3d", "8h2b+", "3a2b", "B*7g", "B*3c", "5i6h", "5a6b", "6h5i",
            ];
            for (index, move_text) in moves.into_iter().enumerate() {
                let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
                assert!(pos.is_legal(mv));
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                actual.push(dirty);
                expected.push(dirty);
                let ply = index + 1;
                if !matches!(ply, 3 | 4 | 7..=9) {
                    continue;
                }
                if ply == 3 {
                    assert!(!actual.computed[index]);
                    assert_eq!(actual.find_usable_accumulator(4), Some(0));
                }
                if ply == 7 {
                    assert!(!actual.computed[index]);
                    assert_eq!(actual.find_usable_accumulator(4), None);
                    let white = DynamicLayerStacksCache::entry_index(
                        pos.king_square(Color::White),
                        Color::White,
                    );
                    assert!(actual.cache.valid[white]);
                }
                packed.ensure(&pos, &mut actual);
                reference.ensure(&pos, &mut expected);
                let mut fresh = reference.new_stack();
                reference.refresh(&pos, &mut fresh);
                let score = packed.evaluate(&pos, &mut actual);
                for reference_stack in [&mut expected, &mut fresh] {
                    assert_current_accumulators_equal(&actual, reference_stack, width);
                    assert_eq!(reference.evaluate(&pos, reference_stack), score);
                }
            }
        }
    }

    #[test]
    fn layer_stacks_ft_detection_accepts_underscore_headers() {
        let cases = [
            ("HalfKP", 125_388, FeatureSet::HalfKP),
            ("HalfKA", 138_510, FeatureSet::HalfKaSplit),
            ("HalfKA_merged", 131_949, FeatureSet::HalfKaMerged),
            ("HalfKA_hm_split", 76_950, FeatureSet::HalfKaHmSplit),
            ("HalfKA_hm", 73_305, FeatureSet::HalfKaHmMerged),
        ];
        for (keyword, input_dim, expected) in cases {
            let arch = format!(
                "Features={keyword}(Friend)[{input_dim}->1536x2],Network=(ClippedReLU[32](SqrClippedReLU[30]))"
            );
            assert_eq!(detect_layer_stacks_feature(&arch).unwrap(), expected, "keyword={keyword}");
        }
    }

    #[test]
    fn layer_stacks_ft_detection_rejects_unknown_keyword_substrings() {
        let arch = "Features=UnknownHalfKaHmMerged(Friend)[73305->1536x2],Network=(ClippedReLU[32](SqrClippedReLU[30]))";
        assert!(detect_layer_stacks_feature(arch).is_err());
    }

    fn zero_affine(input_dim: usize, output_dim: usize) -> DynamicAffine {
        let bytes = vec![0; output_dim * 4 + output_dim * padded_input(input_dim)];
        DynamicAffine::read(&mut Cursor::new(bytes), input_dim, output_dim).unwrap()
    }

    fn coefficient(kind: NetTensorKind, bucket: Option<usize>, index: usize) -> NetCoefficientId {
        NetCoefficientId {
            kind,
            bucket,
            index,
        }
    }

    fn evaluated_values(
        bytes: &[u8],
        deltas: Option<&[NetDelta]>,
        num_buckets: usize,
    ) -> Vec<Value> {
        let mut network = NNUENetwork::from_bytes(bytes).expect("synthetic LayerStacks");
        if let Some(deltas) = deltas {
            network.apply_net_deltas(deltas).expect("valid deltas");
        }
        crate::nnue::configure_layer_stack_routing(
            LayerStackBucketMode::ProgressKPAbs,
            num_buckets,
            Some(num_buckets),
        )
        .expect("routing");

        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).expect("hirate");
        let mut evaluator = NNUEEvaluator::new_with_position(Arc::new(network), &pos);
        let mut values = vec![evaluator.evaluate(&pos)];
        for move_text in ["7g7f", "3c3d", "2g2f"] {
            let mv = Move::from_usi(move_text).expect("move");
            let gives_check = pos.gives_check(mv);
            let dirty = pos.do_move(mv, gives_check);
            evaluator.push(dirty);
            values.push(evaluator.evaluate(&pos));
        }
        values
    }

    #[test]
    fn dynamic_layer_stacks_net_delta_matches_file_edits_and_validates_shape() {
        let routing_guard = crate::nnue::network::layer_stack_routing_test_guard();
        use crate::nnue::net_delta::test_utils::build_synthetic_layer_stacks;

        crate::nnue::reset_layer_stack_progress_kpabs_weights();

        for num_buckets in [4, 9] {
            let synthetic = build_synthetic_layer_stacks(
                "HalfKP",
                HalfKPFeatureSet::DIMENSIONS,
                32,
                4,
                2,
                num_buckets,
            );
            crate::nnue::configure_layer_stack_routing(
                LayerStackBucketMode::ProgressKPAbs,
                num_buckets,
                Some(num_buckets),
            )
            .expect("routing");
            let mut pos = Position::new();
            pos.set_sfen(SFEN_HIRATE).expect("hirate");
            let selected_bucket = compute_layer_stack_progresskpabs_bucket_index(
                &pos,
                pos.side_to_move(),
                &get_layer_stack_progress_kpabs_weights(),
                num_buckets,
            );
            assert_eq!(selected_bucket, num_buckets / 2);

            let baseline = evaluated_values(&synthetic.bytes, None, num_buckets);
            let empty = evaluated_values(&synthetic.bytes, Some(&[]), num_buckets);
            let zero = evaluated_values(
                &synthetic.bytes,
                Some(&[NetDelta {
                    id: coefficient(NetTensorKind::FtBias, None, 0),
                    delta: 0,
                }]),
                num_buckets,
            );
            assert_eq!(baseline, empty);
            assert_eq!(baseline, zero);

            let cases = [
                (
                    coefficient(NetTensorKind::OutputWeight, Some(selected_bucket), 0),
                    synthetic.buckets[selected_bucket].output_weights,
                    64,
                ),
                (
                    coefficient(NetTensorKind::OutputBias, Some(selected_bucket), 0),
                    synthetic.buckets[selected_bucket].output_bias,
                    256,
                ),
                (coefficient(NetTensorKind::FtBias, None, 0), synthetic.ft_biases, 48),
                (
                    coefficient(NetTensorKind::L2Weight, Some(selected_bucket), 3),
                    synthetic.buckets[selected_bucket].l2_weights + 3,
                    64,
                ),
            ];
            for (id, byte_offset, delta) in cases {
                let network = NNUENetwork::from_bytes(&synthetic.bytes).expect("network");
                let base = network.net_coefficient(&id).expect("coefficient");
                let edited_value = base + delta;
                let mut edited = synthetic.bytes.clone();
                match id.kind {
                    NetTensorKind::OutputBias => edited[byte_offset..byte_offset + 4]
                        .copy_from_slice(&edited_value.to_le_bytes()),
                    NetTensorKind::FtBias => {
                        edited[byte_offset] =
                            u8::try_from(edited_value).expect("single-byte LEB128");
                    }
                    NetTensorKind::OutputWeight | NetTensorKind::L2Weight => {
                        edited[byte_offset] = edited_value as i8 as u8;
                    }
                }
                let from_file = evaluated_values(&edited, None, num_buckets);
                let from_delta = evaluated_values(
                    &synthetic.bytes,
                    Some(&[NetDelta {
                        id: id.clone(),
                        delta,
                    }]),
                    num_buckets,
                );
                assert_ne!(
                    from_delta,
                    baseline,
                    "{}: baseline={baseline:?}, from_delta={from_delta:?}",
                    id.usi_name()
                );
                assert_eq!(from_file, from_delta, "{}", id.usi_name());

                let mut network = NNUENetwork::from_bytes(&synthetic.bytes).expect("network");
                network
                    .apply_net_deltas(&[NetDelta {
                        id: id.clone(),
                        delta,
                    }])
                    .expect("apply");
                assert_eq!(network.net_coefficient(&id).expect("coefficient"), edited_value);
            }

            let mut network = NNUENetwork::from_bytes(&synthetic.bytes).expect("network");
            let bad_bucket = NetDelta {
                id: coefficient(NetTensorKind::OutputWeight, Some(num_buckets), 0),
                delta: 1,
            };
            assert!(network.apply_net_deltas(&[bad_bucket]).is_err());
            let out_w_len = network
                .net_tensor_shape(NetTensorKind::OutputWeight)
                .expect("shape")
                .element_count;
            let bad_index = NetDelta {
                id: coefficient(NetTensorKind::OutputWeight, Some(0), out_w_len),
                delta: 1,
            };
            assert!(network.apply_net_deltas(&[bad_index]).is_err());

            let saturating_id = coefficient(NetTensorKind::OutputWeight, Some(0), 0);
            let report = network
                .apply_net_deltas(&[NetDelta {
                    id: saturating_id.clone(),
                    delta: 1_000,
                }])
                .expect("saturating delta");
            assert_eq!(report.clamped, 1);
            assert_eq!(network.net_coefficient(&saturating_id).expect("coefficient"), 127);
        }
        crate::nnue::reset_layer_stack_progress_buckets();
        crate::nnue::reset_layer_stack_progress_kpabs_weights();

        drop(routing_guard);
    }

    #[cfg(feature = "nnue-threat")]
    #[test]
    fn profile_zero_threat_model_requires_profile_zero_build() {
        use crate::nnue::threat_exclusion::THREAT_PROFILE_ID;
        let arch = format!(
            "Features=HalfKaHmMerged[{}->32x2],LayerStacks,l2=4,l3=2,Threat={}",
            RuntimeLsFeature::HalfKaHmMerged.dimensions(),
            crate::nnue::threat_features::THREAT_DIMENSIONS
        );
        let mut bytes = Vec::new();
        for value in [NNUE_VERSION_LAYERSTACK_NUM_BUCKETS, 0, arch.len() as u32] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(arch.as_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());

        let error = DynamicLayerStacksNetwork::read_with_source(
            &mut Cursor::new(bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .err()
        .expect("重みの無いモデルは読めない");
        // profile 0 のビルドはヘッダーを受理し、続く重みの不足で止まる。
        let expected = if THREAT_PROFILE_ID == 0 {
            io::ErrorKind::UnexpectedEof
        } else {
            io::ErrorKind::Unsupported
        };
        assert_eq!(error.kind(), expected, "{error}");
    }

    #[test]
    fn threat_headers_accept_separate_and_combined_reported_dimensions() {
        let feature = RuntimeLsFeature::HalfKaHmMerged;
        let separate = format!(
            "Features=HalfKaHmMerged(Friend)[{}->1024x2],Threat=216720,Network=...",
            feature.dimensions()
        );
        let combined = format!(
            "Features=HalfKaHmMerged(Friend)[{}->1024x2],Threat=216720,Network=...",
            feature.dimensions() + 216_720
        );

        assert_eq!(
            parse_ft_input_dimensions(&separate, feature, 216_720).unwrap(),
            feature.dimensions()
        );
        assert_eq!(
            parse_ft_input_dimensions(&combined, feature, 216_720).unwrap(),
            feature.dimensions()
        );
    }

    fn test_network(
        feature: RuntimeLsFeature,
        l1: usize,
        l2: usize,
        l3: usize,
        num_buckets: usize,
        has_psqt: bool,
        threat_dimensions: usize,
    ) -> DynamicLayerStacksNetwork {
        DynamicLayerStacksNetwork {
            spec: ArchitectureSpec::new(FeatureSet::LayerStacks, l1, l2, l3, Activation::CReLU),
            feature,
            num_buckets,
            bucket_routing: BucketRouting::NONE,
            ft_biases: AlignedBox::new_zeroed(l1),
            ft_weights: AlignedBox::new_zeroed(0).into(),
            psqt_biases: AlignedBox::new_zeroed(usize::from(has_psqt)),
            psqt_weights: AlignedBox::new_zeroed(usize::from(has_psqt)).into(),
            threat_dimensions,
            threat_weights: AlignedBox::new_zeroed(0).into(),
            buckets: Box::default(),
            fv_scale: FV_SCALE_HALFKA,
            ft_quantization: FtQuantization::Qa127,
        }
    }

    fn weighted_test_network() -> DynamicLayerStacksNetwork {
        let mut net =
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 4, 3, DEFAULT_NUM_BUCKETS, false, 0);
        for (i, bias) in net.ft_biases.iter_mut().enumerate() {
            *bias = i as i16 - 4;
        }
        net.ft_weights = AlignedBox::new_zeroed(net.feature.dimensions() * net.spec.l1).into();
        for (i, weight) in net.ft_weights.make_mut().iter_mut().enumerate() {
            *weight = (i % 251) as i16 - 125;
        }
        net
    }

    fn assert_current_accumulators_equal(
        left: &DynamicLayerStacksStack,
        right: &DynamicLayerStacksStack,
        l1: usize,
    ) {
        let left_start = left.current * 2 * l1;
        let right_start = right.current * 2 * l1;
        assert_eq!(
            &left.accumulations[left_start..left_start + 2 * l1],
            &right.accumulations[right_start..right_start + 2 * l1]
        );
    }

    #[test]
    fn no_threat_stack_does_not_allocate_threat_accumulators() {
        let net = weighted_test_network();
        let stack = net.new_stack();
        assert!(stack.threat_accumulations.is_empty());
    }

    #[test]
    fn finny_cache_refresh_matches_uncached_refresh() {
        let net = weighted_test_network();
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut cached = net.new_stack();
        net.refresh(&pos, &mut cached);

        let mv = Move::from_usi("7g7f").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        cached.reset();
        net.refresh(&pos, &mut cached);

        let mut uncached = net.new_stack();
        net.refresh(&pos, &mut uncached);
        assert_current_accumulators_equal(&cached, &uncached, net.spec.l1);
    }

    #[test]
    fn reset_invalidates_finny_cache_before_same_shape_network_switch() {
        let first = weighted_test_network();
        let mut second = weighted_test_network();
        for bias in second.ft_biases.iter_mut() {
            *bias = bias.wrapping_add(37);
        }
        for weight in second.ft_weights.make_mut().iter_mut() {
            *weight = weight.wrapping_mul(3).wrapping_add(11);
        }

        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut reused = first.new_stack();
        first.refresh(&pos, &mut reused);

        let mv = Move::from_usi("7g7f").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        reused.reset();
        assert!(reused.cache.valid.iter().all(|&valid| !valid));
        second.refresh(&pos, &mut reused);

        let mut fresh = second.new_stack();
        second.refresh(&pos, &mut fresh);
        assert_current_accumulators_equal(&reused, &fresh, second.spec.l1);
    }

    #[test]
    fn ancestor_update_matches_full_refresh() {
        let net = weighted_test_network();
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut incremental = net.new_stack();
        net.refresh(&pos, &mut incremental);

        for move_text in ["7g7f", "3c3d"] {
            let mv = Move::from_usi(move_text).unwrap();
            let gives_check = pos.gives_check(mv);
            let dirty = pos.do_move(mv, gives_check);
            incremental.push(dirty);
        }
        assert!(!incremental.computed[1]);
        net.ensure(&pos, &mut incremental);

        let mut refreshed = net.new_stack();
        net.refresh(&pos, &mut refreshed);
        assert_current_accumulators_equal(&incremental, &refreshed, net.spec.l1);
    }

    #[test]
    fn king_move_cache_update_matches_full_refresh() {
        let net = weighted_test_network();
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1").unwrap();
        let mut incremental = net.new_stack();
        net.refresh(&pos, &mut incremental);

        for move_text in ["5i6h", "5a6b", "6h5i"] {
            let mv = Move::from_usi(move_text).unwrap();
            let gives_check = pos.gives_check(mv);
            let dirty = pos.do_move(mv, gives_check);
            incremental.push(dirty);
            net.ensure(&pos, &mut incremental);

            let mut refreshed = net.new_stack();
            net.refresh(&pos, &mut refreshed);
            assert_current_accumulators_equal(&incremental, &refreshed, net.spec.l1);
        }
    }

    fn check_transform_against_scalar<const QA: i16, const SHIFT: i32>() {
        let values = [
            i16::MIN,
            i16::MAX,
            -129,
            -1,
            0,
            1,
            126,
            127,
            128,
            254,
            255,
            256,
        ];
        let pick = |len: usize, mul: usize, add: usize| -> Vec<i16> {
            (0..len).map(|i| values[(i * mul + add) % values.len()]).collect()
        };
        for half in [1, 7, 15, 16, 17, 31, 32, 33, 768] {
            let (us, them) = (pick(half * 2, 1, 0), pick(half * 2, 3, 1));
            let (us_threat, them_threat) = (pick(half * 2, 7, 2), pick(half * 2, 9, 3));
            for use_threat in [false, true] {
                let mut out = vec![0; half * 2];
                if use_threat {
                    sqr_transform_with_threat::<QA, SHIFT>(
                        &us,
                        &us_threat,
                        &them,
                        &them_threat,
                        &mut out,
                    );
                } else {
                    sqr_transform_without_threat::<QA, SHIFT>(&us, &them, &mut out);
                }
                for (side, (acc, threat)) in
                    [(&us, &us_threat), (&them, &them_threat)].into_iter().enumerate()
                {
                    let value = |j: usize| {
                        let t = if use_threat { threat[j] } else { 0 };
                        acc[j].wrapping_add(t).clamp(0, QA) as u32
                    };
                    for i in 0..half {
                        assert_eq!(
                            out[side * half + i],
                            ((value(i) * value(half + i)) >> SHIFT) as u8
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn qa255_runtime_transform_matches_scalar_at_boundaries() {
        check_transform_against_scalar::<255, 9>();
    }

    #[test]
    fn simd_kernels_match_scalar_reference_at_boundaries() {
        let values = [i16::MIN, i16::MAX, -129, -1, 0, 1, 126, 127, 128, 255];
        let pick = |len: usize, mul: usize, add: usize| -> Vec<i16> {
            (0..len).map(|i| values[(i * mul + add) % values.len()]).collect()
        };
        for len in [0, 1, 15, 16, 17, 31, 32, 33, 65, 1536] {
            let input = pick(len, 1, 0);
            let (b, c, d, e) = (pick(len, 3, 1), pick(len, 7, 2), pick(len, 9, 3), pick(len, 1, 5));
            let mut a = input.clone();
            add_i16(&mut a, &b);
            assert_eq!(a, (0..len).map(|i| input[i].wrapping_add(b[i])).collect::<Vec<_>>());
            let mut a = input.clone();
            sub_i16(&mut a, &b);
            assert_eq!(a, (0..len).map(|i| input[i].wrapping_sub(b[i])).collect::<Vec<_>>());
            let mut a = input.clone();
            sub_add_i16(&mut a, &b, &c);
            assert_eq!(
                a,
                (0..len)
                    .map(|i| input[i].wrapping_sub(b[i]).wrapping_add(c[i]))
                    .collect::<Vec<_>>()
            );
            let mut a = input.clone();
            double_sub_add_i16(&mut a, &b, &c, &d, &e);
            assert_eq!(
                a,
                (0..len)
                    .map(|i| input[i]
                        .wrapping_sub(b[i])
                        .wrapping_add(c[i])
                        .wrapping_sub(d[i])
                        .wrapping_add(e[i]))
                    .collect::<Vec<_>>()
            );
        }
        check_transform_against_scalar::<127, 7>();
        // wasm の経路は padded_input まで積和するので、パディング領域は 0 にする。
        for (dim, outputs) in [
            (1usize, 1usize),
            (15, 3),
            (16, 1),
            (17, 3),
            (30, 32),
            (33, 3),
            (1536, 16),
        ] {
            let padded = dim.div_ceil(32) * 32;
            let inputs: Vec<u8> = (0..padded)
                .map(|i| {
                    if i < dim {
                        [0, 127, 128, 255][i % 4]
                    } else {
                        0
                    }
                })
                .collect();
            let biases: Vec<i32> = (0..outputs as i32).map(|o| o * 1_000_003 - 7).collect();
            let weight = |o: usize, i: usize| -> i8 {
                if i < dim {
                    [0i8, 127, -128, -1, 64][(o * 5 + i * 7 + 1) % 5]
                } else {
                    0
                }
            };
            let mut bytes = Vec::new();
            for bias in &biases {
                bytes.extend(bias.to_le_bytes());
            }
            for o in 0..outputs {
                bytes.extend((0..padded).map(|i| weight(o, i) as u8));
            }
            let affine =
                DynamicAffine::read(&mut std::io::Cursor::new(&bytes), dim, outputs).unwrap();
            let mut out = vec![0; outputs];
            affine.propagate(&inputs, &mut out);
            for o in 0..outputs {
                let expected = (0..dim).fold(biases[o], |sum, i| {
                    sum.wrapping_add(i32::from(inputs[i]) * i32::from(weight(o, i)))
                });
                assert_eq!(out[o], expected, "dim={dim} outputs={outputs} row={o}");
            }
        }
    }

    #[test]
    fn fused_updates_match_separate_add_and_subtract() {
        let mut expected = [11i16, -22, 33, -44, 55, -66, 77, -88];
        let mut actual = expected;
        let sub0 = [1i16, 2, 3, 4, 5, 6, 7, 8];
        let add0 = [8i16, 7, 6, 5, 4, 3, 2, 1];
        let sub1 = [-2i16, 4, -6, 8, -10, 12, -14, 16];
        let add1 = [16i16, -14, 12, -10, 8, -6, 4, -2];
        sub_i16(&mut expected, &sub0);
        add_i16(&mut expected, &add0);
        sub_i16(&mut expected, &sub1);
        add_i16(&mut expected, &add1);
        double_sub_add_i16(&mut actual, &sub0, &add0, &sub1, &add1);
        assert_eq!(actual, expected);
    }

    #[test]
    fn stack_is_rebuilt_for_every_runtime_layer_stacks_identity_change() {
        let base = NNUENetwork::DynamicLayerStacks(std::sync::Arc::new(test_network(
            RuntimeLsFeature::HalfKaHmMerged,
            8,
            4,
            3,
            9,
            false,
            0,
        )));
        let stack = AccumulatorStackVariant::from_network(&base);
        assert!(stack.matches_network(&base));

        let switches = [
            test_network(RuntimeLsFeature::HalfKaHmMerged, 10, 4, 3, 9, false, 0),
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 5, 3, 9, false, 0),
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 4, 5, 9, false, 0),
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 4, 3, 4, false, 0),
            test_network(RuntimeLsFeature::HalfKP, 8, 4, 3, 9, false, 0),
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 4, 3, 9, true, 0),
            test_network(RuntimeLsFeature::HalfKaHmMerged, 8, 4, 3, 9, false, 1),
        ];
        for switched_net in switches {
            let switched = NNUENetwork::DynamicLayerStacks(std::sync::Arc::new(switched_net));
            assert!(!stack.matches_network(&switched));
            assert!(AccumulatorStackVariant::from_network(&switched).matches_network(&switched));
        }
    }

    #[test]
    fn public_evaluator_keeps_board_effects_for_runtime_effect_bucket() {
        let routing_guard = crate::nnue::network::layer_stack_routing_test_guard();
        let feature = RuntimeLsFeature::EffectBucket(EffectBucketConfig::KINGFIXED_2X2);
        let l1 = 2;
        let l2 = 2;
        let l3 = 1;
        let num_buckets = DEFAULT_NUM_BUCKETS;
        crate::nnue::configure_layer_stack_routing(
            LayerStackBucketMode::ProgressKPAbs,
            num_buckets,
            Some(num_buckets),
        )
        .unwrap();
        let mut net = test_network(feature, l1, l2, l3, num_buckets, false, 0);
        net.ft_weights = AlignedBox::new_zeroed(feature.dimensions() * l1).into();
        net.buckets = (0..num_buckets)
            .map(|_| DynamicLsBucket {
                l1: zero_affine(l1, l2),
                l2: zero_affine(2 * (l2 - 1), l3),
                output: zero_affine(l3, 1),
            })
            .collect();

        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut evaluator = NNUEEvaluator::new_with_position(
            Arc::new(NNUENetwork::DynamicLayerStacks(std::sync::Arc::new(net))),
            &pos,
        );
        assert_eq!(evaluator.evaluate(&pos), Value::ZERO);

        let mv = Move::from_usi("7g7f").unwrap();
        let dirty = pos.do_move(mv, pos.gives_check(mv));
        evaluator.push(dirty);
        assert_eq!(evaluator.evaluate(&pos), Value::ZERO);

        // routing はプロセスグローバルのため、他テストへ持ち越さないよう未設定へ戻す。
        crate::nnue::reset_layer_stack_progress_buckets();

        drop(routing_guard);
    }

    #[cfg(feature = "layerstack-arch")]
    #[test]
    #[ignore]
    fn real_model_matches_const_generic() {
        let path = std::env::var("NNUE_DYNAMIC_LS_COMPARE_FILE")
            .expect("set NNUE_DYNAMIC_LS_COMPARE_FILE to a LayerStacks NNUE file");
        let mut dynamic_reader = BufReader::new(File::open(&path).unwrap());
        let dynamic = DynamicLayerStacksNetwork::read_with_source(
            &mut dynamic_reader,
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .unwrap();

        let mut static_reader = BufReader::new(File::open(&path).unwrap());
        let static_net = LayerStacksNetwork::read_with_options(
            &mut static_reader,
            dynamic.spec.l1,
            dynamic.spec.l2,
            dynamic.spec.l3,
            None,
        )
        .unwrap();

        set_layer_stack_bucket_mode(LayerStackBucketMode::KingRank9);
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        let mut dynamic_stack = dynamic.new_stack();
        dynamic.refresh(&pos, &mut dynamic_stack);
        let dynamic_value = dynamic.evaluate(&pos, &mut dynamic_stack);

        let mut static_stack = static_net.new_acc_stack();
        static_net.update_accumulator(&pos, &mut static_stack, &mut None);
        let static_value = static_net.evaluate(&pos, &static_stack);
        assert_eq!(dynamic_value, static_value);

        for move_text in ["7g7f", "3c3d", "2g2f", "8c8d", "6i7h", "4a3b"] {
            let mv = Move::from_usi(move_text).unwrap();
            let gives_check = pos.gives_check(mv);
            let dirty = pos.do_move(mv, gives_check);
            dynamic_stack.push(dirty);
            dynamic.ensure(&pos, &mut dynamic_stack);
            let incremental = dynamic.evaluate(&pos, &mut dynamic_stack);

            let mut refreshed_stack = dynamic.new_stack();
            dynamic.refresh(&pos, &mut refreshed_stack);
            let refreshed = dynamic.evaluate(&pos, &mut refreshed_stack);
            assert_eq!(incremental, refreshed, "dynamic update mismatch after {move_text}");
        }
    }
}
