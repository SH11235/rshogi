//! tools の native 評価経路が係数ロードまで対応する routing mode の境界。
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rshogi_core::nnue::{
    LayerStackBucketMode, LayerStackBucketSpec, LayerStackRoutingError,
    compute_layer_stack_kingrank9_bucket_index, compute_progresskpabs_q16_sum,
    compute_progresskpabs_sum, configure_layer_stack_routing, get_layer_stack_bucket_mode,
    get_layer_stack_progress_kpabs_q16_weights, get_layer_stack_progress_kpabs_weights,
    load_progress_coeff_kpabs_from_bytes, load_progress_coeff_kpabs_q16_from_bytes,
    parse_layer_stack_bucket_mode, progress_q16_sum_to_bucket, progress_sum_to_bucket,
    reset_layer_stack_progress_kpabs_q16_weights, set_layer_stack_progress_kpabs_q16_weights,
    set_layer_stack_progress_kpabs_weights, validate_layer_stack_routing_with_coefficients,
};
use rshogi_core::position::Position;

/// 内蔵 NNUE の FV_SCALE 指定を検査する。
pub fn validate_fv_scale(value: i32) -> Result<()> {
    if value < 0 {
        bail!("--fv-scale must be 0 (auto) or a positive value");
    }
    Ok(())
}

/// 自動判定のときは既定の設定とログを維持する。
pub fn apply_fv_scale(value: i32) {
    if value > 0 {
        rshogi_core::nnue::set_fv_scale_override(value);
        eprintln!("NativeBackend: FV_SCALE override {value}");
    }
}

/// 重みを読まず、ヘッダから判定できる routing の矛盾だけを検査する。
pub fn validate_routing_header(
    validation: &mut crate::job_cli::Validation,
    args: &[&str; 4],
    path: &Path,
    mode: Option<&str>,
    buckets: Option<usize>,
    coefficients_present: bool,
) {
    match routing_from_header(path, mode, buckets, coefficients_present) {
        Ok(plan) => {
            if let Some(message) = plan.and_then(NativeRouting::bucket_warning) {
                validation.warn("routing_buckets_mismatch", &["ls_progress_buckets"], message);
            }
        }
        Err(error) => validation.strict_error(
            crate::job_cli::ErrorCode::InvalidValue,
            args,
            format!("{error:#}"),
        ),
    }
}

fn routing_from_header(
    path: &Path,
    mode: Option<&str>,
    buckets: Option<usize>,
    coefficients_present: bool,
) -> Result<Option<NativeRouting>> {
    use rshogi_core::nnue::{
        DEFAULT_NUM_BUCKETS, MAX_ARCH_LEN, MAX_LAYER_STACK_BUCKETS, NNUE_VERSION_HALFKA,
        NNUE_VERSION_LAYERSTACK_NUM_BUCKETS,
    };
    use std::io::Read;

    if !path.is_file() {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path)?;
    let mut word = [0; 4];
    // 未識別の形式は通常のモデル読み込みに委ねる。
    if file.read_exact(&mut word).is_err() {
        return Ok(None);
    }
    let version = u32::from_le_bytes(word);
    if !matches!(version, NNUE_VERSION_HALFKA | NNUE_VERSION_LAYERSTACK_NUM_BUCKETS) {
        return Ok(None);
    }
    file.read_exact(&mut word)?;
    file.read_exact(&mut word)?;
    let len = u32::from_le_bytes(word) as usize;
    anyhow::ensure!((1..=MAX_ARCH_LEN).contains(&len), "Invalid arch string length: {len}");
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)?;
    let arch = String::from_utf8_lossy(&bytes);
    let stored = if version == NNUE_VERSION_LAYERSTACK_NUM_BUCKETS {
        file.read_exact(&mut word)?;
        let count = u32::from_le_bytes(word) as usize;
        anyhow::ensure!(
            (1..=MAX_LAYER_STACK_BUCKETS).contains(&count),
            "Invalid stored bucket count: {count}"
        );
        Some(count)
    } else {
        // 旧形式は HalfKA と version を共有し、LayerStacks の場合だけ格納数が 9 と決まる。
        if !arch.split(',').any(|s| s.starts_with("ls_bucket="))
            && mode.is_none()
            && buckets.is_none()
            && !coefficients_present
        {
            return Ok(None);
        }
        use rshogi_core::nnue::{SpecFeatureSet, spec::parse_feature_set_from_arch};
        match parse_feature_set_from_arch(&arch) {
            Ok(SpecFeatureSet::LayerStacks | SpecFeatureSet::HalfKaHmMergedEffectBucket) => {
                Some(DEFAULT_NUM_BUCKETS)
            }
            Ok(_) => None,
            Err(_) => return Ok(None),
        }
    };
    NativeRouting::prepare(
        stored,
        stored
            .map(|count| LayerStackBucketSpec::from_arch(&arch, count))
            .transpose()?
            .flatten(),
        mode.map(parse_native_layer_stack_bucket_mode).transpose()?,
        buckets,
        coefficients_present,
    )
}

/// tools の native 経路で実装済みの mode だけ受理する。
/// core の parser に mode が増えても係数未設定のまま評価へ進めない。
pub fn parse_native_layer_stack_bucket_mode(value: &str) -> Result<LayerStackBucketMode> {
    match parse_layer_stack_bucket_mode(value) {
        Some(
            mode @ (LayerStackBucketMode::KingRank9
            | LayerStackBucketMode::ProgressKPAbs
            | LayerStackBucketMode::ProgressKPAbsQ16),
        ) => Ok(mode),
        _ => bail!(
            "unsupported native LayerStacks bucket mode '{value}'; expected progresskpabs, progresskpabsq16 or kingrank9"
        ),
    }
}

/// progress.bin から読んだ routing 係数。
///
/// Q16 は f64 の元値を `round(w * 65536)` するので、f32 へ丸めた後の値からは
/// 作れない。f64 の progress.bin から読んだときだけ Q16 係数を持つ。
pub struct ProgressCoefficients {
    kpabs: Box<[f32]>,
    q16: Option<Box<[i32]>>,
}

impl ProgressCoefficients {
    /// f64 LE の progress.bin の bytes から f32 と Q16 の両係数を作る。
    pub fn from_f64_bytes(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            kpabs: load_progress_coeff_kpabs_from_bytes(bytes).map_err(anyhow::Error::msg)?,
            q16: Some(load_progress_coeff_kpabs_q16_from_bytes(bytes).map_err(anyhow::Error::msg)?),
        })
    }

    /// f64 LE の progress.bin を読む。
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("failed to read progress coefficients {}", path.display()))?;
        Self::from_f64_bytes(&bytes)
            .with_context(|| format!("invalid progress coefficients {}", path.display()))
    }

    /// f32 係数だけを持つ。`progresskpabsq16` には使えない。
    pub fn from_kpabs(kpabs: Box<[f32]>) -> Self {
        Self { kpabs, q16: None }
    }
}

/// native routing の検証済み設定。モデルや FV_SCALE のロードは含まない。
#[derive(Clone, Copy, Debug)]
pub struct NativeRouting {
    routing: Routing,
    stored: usize,
    buckets: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
enum Routing {
    Spec(LayerStackBucketSpec),
    Explicit(LayerStackBucketMode),
}

impl NativeRouting {
    /// ヘッダに spec がある場合、routing オプションの指定を拒否する。
    /// 非 LayerStacks は routing オプションがなければ `None` を返す。
    pub fn prepare(
        stored: Option<usize>,
        spec: Option<LayerStackBucketSpec>,
        mode: Option<LayerStackBucketMode>,
        buckets: Option<usize>,
        coefficients_present: bool,
    ) -> Result<Option<Self>> {
        if let Some(mode) = mode {
            parse_native_layer_stack_bucket_mode(mode.as_str())?;
        }
        let Some(stored) = stored else {
            if mode.is_some() || buckets.is_some() || coefficients_present {
                bail!("LayerStacks routing options were provided for a non-LayerStacks network");
            }
            return Ok(None);
        };
        if let Some(spec) = spec {
            if mode.is_some() || buckets.is_some() || coefficients_present {
                bail!(
                    "NNUE ls_bucket routing conflicts with explicit routing options; leave these options unset"
                );
            }
            return Ok(Some(Self {
                routing: Routing::Spec(spec),
                stored,
                buckets: None,
            }));
        }
        let mode =
            mode.ok_or_else(|| anyhow::anyhow!("LayerStacks requires an explicit bucket mode"))?;
        let plan = Self {
            routing: Routing::Explicit(mode),
            stored,
            buckets,
        };
        plan.validate(mode, coefficients_present)?;
        Ok(Some(plan))
    }

    fn validate(&self, mode: LayerStackBucketMode, coefficients_present: bool) -> Result<()> {
        validate_layer_stack_routing_with_coefficients(
            mode,
            self.stored,
            self.buckets,
            coefficients_present,
        )
        .map_err(|error| match error {
            LayerStackRoutingError::Configuration(message) => anyhow::anyhow!(message),
            LayerStackRoutingError::MissingCoefficients => {
                anyhow::anyhow!("{} routing requires progress coefficients", mode.as_str())
            }
            LayerStackRoutingError::UnusedCoefficients => {
                anyhow::anyhow!("kingrank9 routing does not use progress coefficients")
            }
        })
    }

    /// 検証と係数ロードが成功してから global の係数・routing を更新する。
    /// loader は global を変更せず、呼出元で既読の bytes や係数も利用できる。
    pub fn apply(
        self,
        loader: impl FnOnce() -> Result<Option<ProgressCoefficients>>,
    ) -> Result<()> {
        // 探索評価器はネットの spec を優先するため、グローバル設定は不要。
        let Routing::Explicit(mode) = self.routing else {
            return Ok(());
        };
        let coefficients = loader()?;
        self.validate(mode, coefficients.is_some())?;
        if mode == LayerStackBucketMode::ProgressKPAbsQ16
            && coefficients.as_ref().is_some_and(|c| c.q16.is_none())
        {
            bail!("progresskpabsq16 routing requires f64 progress coefficients");
        }
        if let Some(ProgressCoefficients { kpabs, q16 }) = coefficients {
            set_layer_stack_progress_kpabs_weights(kpabs).map_err(anyhow::Error::msg)?;
            match q16 {
                Some(q16) => {
                    set_layer_stack_progress_kpabs_q16_weights(q16).map_err(anyhow::Error::msg)?;
                }
                None => reset_layer_stack_progress_kpabs_q16_weights(),
            }
        }
        configure_layer_stack_routing(mode, self.stored, self.buckets).map_err(anyhow::Error::msg)
    }

    fn bucket_warning(self) -> Option<String> {
        let buckets = self.buckets.filter(|&count| count != self.stored)?;
        Some(format!(
            "Warning: NNUE LayerStack routing mode={} stored_buckets={} routing_buckets={buckets}",
            self.mode_name(),
            self.stored
        ))
    }

    /// 明示した振り分け数が格納数と違う場合に警告する。
    pub fn warn_bucket_mismatch(self) {
        if let Some(message) = self.bucket_warning() {
            eprintln!("{message}");
        }
    }

    /// ログやレポートに表示する実効 mode。
    pub fn mode_name(self) -> &'static str {
        match self.routing {
            Routing::Spec(_) => "spec",
            Routing::Explicit(mode) => mode.as_str(),
        }
    }

    /// ネットのヘッダに記録された spec。
    pub fn spec(self) -> Option<LayerStackBucketSpec> {
        match self.routing {
            Routing::Spec(spec) => Some(spec),
            Routing::Explicit(_) => None,
        }
    }

    /// ネットに格納された bucket 数。
    pub fn stored_buckets(self) -> usize {
        self.stored
    }

    /// 実際にルーティングに使う bucket 数。
    pub fn routing_buckets(self) -> usize {
        self.spec()
            .map_or_else(|| self.buckets.unwrap_or(self.stored), |spec| spec.num_buckets())
    }

    /// 進行度 option で指定した routing bucket 数。
    pub fn progress_buckets(self) -> Option<usize> {
        self.buckets
    }
}

/// 探索 stack を使わずに bucket を数えるツール向けの、係数を取得済みの bucket 計算。
///
/// 係数は生成時に一度だけ取得し、評価ループ中は global を読まない。
pub enum LayerStackBucketer {
    /// ネットに記録された spec に従う。
    Spec(LayerStackBucketSpec),
    /// 進行度方式の routing bucket 数 1。係数を参照せず常に bucket 0。
    Single,
    KingRank9 {
        stored: usize,
    },
    ProgressKpAbs {
        weights: Arc<[f32]>,
        buckets: usize,
    },
    ProgressKpAbsQ16 {
        weights: Arc<[i32]>,
        buckets: usize,
    },
}

impl LayerStackBucketer {
    /// 適用済みの routing と係数から作る。`routing_buckets` は progress 系の routing bucket 数。
    pub fn from_configured(stored: usize, routing_buckets: usize) -> Result<Self> {
        Ok(match get_layer_stack_bucket_mode() {
            LayerStackBucketMode::KingRank9 => Self::KingRank9 { stored },
            // routing 数 1 では係数ファイルを省略できるので、未設定の係数を要求しない。
            LayerStackBucketMode::ProgressKPAbs | LayerStackBucketMode::ProgressKPAbsQ16
                if routing_buckets == 1 =>
            {
                Self::Single
            }
            LayerStackBucketMode::ProgressKPAbs => Self::ProgressKpAbs {
                weights: Arc::from(&*get_layer_stack_progress_kpabs_weights()),
                buckets: routing_buckets,
            },
            LayerStackBucketMode::ProgressKPAbsQ16 => Self::ProgressKpAbsQ16 {
                weights: get_layer_stack_progress_kpabs_q16_weights()
                    .context("progresskpabsq16 coefficients are not configured")?,
                buckets: routing_buckets,
            },
            mode => bail!("unsupported LayerStacks bucket mode {}", mode.as_str()),
        })
    }

    /// 局面の bucket index。
    pub fn bucket(&self, pos: &Position) -> usize {
        match self {
            Self::Spec(spec) => spec.bucket(pos),
            Self::Single => 0,
            Self::KingRank9 { stored } => {
                compute_layer_stack_kingrank9_bucket_index(pos, pos.side_to_move(), *stored)
            }
            Self::ProgressKpAbs { weights, buckets } => {
                progress_sum_to_bucket(compute_progresskpabs_sum(pos, weights), *buckets)
            }
            Self::ProgressKpAbsQ16 { weights, buckets } => {
                progress_q16_sum_to_bucket(compute_progresskpabs_q16_sum(pos, weights), *buckets)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_configuration_matrix() {
        use LayerStackBucketMode::{KingRank9, ProgressKPAbs, ProgressKPAbsQ16};
        for mode in [ProgressKPAbs, ProgressKPAbsQ16] {
            for stored in [1, 8, 9] {
                for buckets in [None, Some(0), Some(1), Some(8), Some(10)] {
                    for coefficients in [false, true] {
                        let valid = buckets.is_some_and(|n| n > 0 && n <= stored)
                            && (buckets == Some(1) || coefficients);
                        assert_eq!(
                            validate_layer_stack_routing_with_coefficients(
                                mode,
                                stored,
                                buckets,
                                coefficients
                            )
                            .is_ok(),
                            valid,
                            "mode={mode:?}, stored={stored}, buckets={buckets:?}, coefficients={coefficients}"
                        );
                        assert_eq!(
                            NativeRouting::prepare(
                                Some(stored),
                                None,
                                Some(mode),
                                buckets,
                                coefficients
                            )
                            .is_ok(),
                            valid
                        );
                    }
                }
            }
        }
        for stored in [1, 8, 9] {
            for buckets in [None, Some(1), Some(9)] {
                for coefficients in [false, true] {
                    assert_eq!(
                        NativeRouting::prepare(
                            Some(stored),
                            None,
                            Some(KingRank9),
                            buckets,
                            coefficients
                        )
                        .is_ok(),
                        stored == 9 && buckets.is_none() && !coefficients
                    );
                }
            }
        }
        assert!(NativeRouting::prepare(None, None, None, None, false).unwrap().is_none());
        assert!(NativeRouting::prepare(None, None, Some(ProgressKPAbs), None, false).is_err());
        assert!(NativeRouting::prepare(None, None, None, Some(1), false).is_err());
        assert!(NativeRouting::prepare(None, None, None, None, true).is_err());
        assert!(NativeRouting::prepare(Some(1), None, None, Some(1), false).is_err());
    }

    #[test]
    fn failed_native_setup_preserves_global_routing_and_weights() {
        const CHILD: &str = "RSHOGI_ROUTING_FAILURE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "nnue_routing::tests::failed_native_setup_preserves_global_routing_and_weights",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        use rshogi_core::nnue::{
            SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS, get_layer_stack_bucket_mode,
            get_layer_stack_progress_buckets, get_layer_stack_progress_kpabs_weights,
        };
        let baseline = vec![0.25; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice();
        set_layer_stack_progress_kpabs_weights(baseline.clone()).unwrap();
        configure_layer_stack_routing(LayerStackBucketMode::ProgressKPAbs, 8, Some(8)).unwrap();
        let unchanged = || {
            assert_eq!(get_layer_stack_bucket_mode(), LayerStackBucketMode::ProgressKPAbs);
            assert_eq!(get_layer_stack_progress_buckets(), Some(8));
            assert_eq!(&*get_layer_stack_progress_kpabs_weights(), &*baseline);
        };
        assert!(
            NativeRouting::prepare(
                Some(9),
                None,
                Some(LayerStackBucketMode::KingRank9),
                None,
                true
            )
            .is_err()
        );
        unchanged();
        let spec = "ownking:2+oppking:2".parse().unwrap();
        let spec_plan =
            NativeRouting::prepare(Some(4), Some(spec), None, None, false).unwrap().unwrap();
        assert_eq!(spec_plan.spec(), Some(spec));
        assert_eq!(spec_plan.routing_buckets(), 4);
        spec_plan.apply(|| panic!("spec routing does not need coefficients")).unwrap();
        unchanged();
        let plan = NativeRouting::prepare(
            Some(1),
            None,
            Some(LayerStackBucketMode::ProgressKPAbs),
            Some(1),
            true,
        )
        .unwrap()
        .unwrap();
        assert!(plan.apply(|| bail!("coefficient read failed")).is_err());
        unchanged();
        assert!(
            plan.apply(|| Ok(Some(ProgressCoefficients::from_kpabs(vec![1.0].into_boxed_slice()))))
                .is_err()
        );
        unchanged();
        let plan = NativeRouting::prepare(
            Some(8),
            None,
            Some(LayerStackBucketMode::ProgressKPAbs),
            Some(8),
            true,
        )
        .unwrap()
        .unwrap();
        assert!(plan.apply(|| Ok(None)).is_err());
        unchanged();
        let plan = NativeRouting::prepare(
            Some(8),
            None,
            Some(LayerStackBucketMode::ProgressKPAbsQ16),
            Some(8),
            true,
        )
        .unwrap()
        .unwrap();
        let f32_only = || {
            Ok(Some(ProgressCoefficients::from_kpabs(
                vec![1.0; SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS].into_boxed_slice(),
            )))
        };
        let error = plan.apply(f32_only).unwrap_err().to_string();
        assert!(error.contains("requires f64 progress coefficients"), "{error}");
        unchanged();
    }

    /// 同じ f64 係数から、f32 と Q16 の bucket が core の全走査と一致することを確かめる。
    #[test]
    fn applied_coefficients_route_like_core_full_scan() {
        const CHILD: &str = "RSHOGI_ROUTING_APPLY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "nnue_routing::tests::applied_coefficients_route_like_core_full_scan",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        use rshogi_core::movegen::{MoveList, generate_legal};
        use rshogi_core::nnue::{
            SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS, compute_layer_stack_progresskpabs_bucket_index,
        };
        use rshogi_core::position::SFEN_HIRATE;

        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let raw: Vec<f64> = (0..SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS)
            .map(|_| (next() % 20_001) as f64 / 100_000.0 - 0.1)
            .collect();
        let bytes: Vec<u8> = raw.iter().flat_map(|w| w.to_le_bytes()).collect();
        let q16 = load_progress_coeff_kpabs_q16_from_bytes(&bytes).unwrap();
        let kpabs = load_progress_coeff_kpabs_from_bytes(&bytes).unwrap();

        let mut positions = Vec::new();
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        for _ in 0..200 {
            let mut moves = MoveList::new();
            generate_legal(&pos, &mut moves);
            let moves: Vec<_> = moves.iter().copied().collect();
            if moves.is_empty() {
                break;
            }
            let mv = moves[(next() % moves.len() as u64) as usize];
            pos.do_move(mv, pos.gives_check(mv));
            positions.push(pos.clone());
        }

        for mode in [
            LayerStackBucketMode::ProgressKPAbs,
            LayerStackBucketMode::ProgressKPAbsQ16,
        ] {
            NativeRouting::prepare(Some(8), None, Some(mode), Some(8), true)
                .unwrap()
                .unwrap()
                .apply(|| ProgressCoefficients::from_f64_bytes(&bytes).map(Some))
                .unwrap();
            let bucketer = LayerStackBucketer::from_configured(8, 8).unwrap();
            for pos in &positions {
                let expected = match mode {
                    LayerStackBucketMode::ProgressKPAbsQ16 => {
                        progress_q16_sum_to_bucket(compute_progresskpabs_q16_sum(pos, &q16), 8)
                    }
                    _ => compute_layer_stack_progresskpabs_bucket_index(
                        pos,
                        pos.side_to_move(),
                        &kpabs,
                        8,
                    ),
                };
                assert_eq!(bucketer.bucket(pos), expected, "{mode:?} {}", pos.to_sfen());
            }
        }
    }

    #[test]
    fn native_routing_accepts_supported_modes_and_rejects_typos() {
        assert_eq!(
            parse_native_layer_stack_bucket_mode(" KINGRANK9 ").unwrap(),
            LayerStackBucketMode::KingRank9
        );
        assert_eq!(
            parse_native_layer_stack_bucket_mode("PROGRESSKPABS").unwrap(),
            LayerStackBucketMode::ProgressKPAbs
        );
        for value in ["progresskpabsq16", " PROGRESSKPABSQ16 "] {
            assert_eq!(
                parse_native_layer_stack_bucket_mode(value).unwrap(),
                LayerStackBucketMode::ProgressKPAbsQ16
            );
        }
        assert!(parse_native_layer_stack_bucket_mode("progress8kpabs").is_err());
    }
}
