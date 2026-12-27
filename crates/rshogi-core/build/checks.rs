// build.rs から `include!` される純粋ロジック。
// 環境変数や Cargo 連携には依存させず、`has_feature` lookup を引数で受け取る。

const LAYERSTACK_FEATURES: &[&str] = &[
    "layerstacks-dense-concat-768x16x64",
    "layerstacks-1536x15x32",
    "layerstacks-1536x31x32",
    "layerstacks-768x15x32",
    "layerstacks-768x7x32",
    "layerstacks-512x15x32",
    "layerstacks-1024x15x32",
    "layerstacks-3072x15x32",
    "layerstacks-1024x15x64",
    "layerstacks-2304x15x64",
    "layerstacks-3072x15x64",
    "layerstacks-1536x15x64",
    "layerstacks-4096x15x64",
    "layerstacks-6144x15x64",
    "layerstacks-8192x15x64",
    "layerstacks-12288x15x64",
];

const FT_FEATURES: &[&str] = &[
    "ft-halfkp",
    "ft-halfka_split",
    "ft-halfka_merged",
    "ft-halfka_hm_split",
    "ft-halfka_hm_merged",
];

const DENSE_CONCAT_SLOTS: &[(usize, &str, &str)] = &[
    (768, "layerstacks-dense-concat-768x16x64", "layerstacks-dense-concat-768x16x64"),
    (1024, "layerstacks-dense-concat-1024x16x64", "layerstacks-1024x15x64"),
    (1536, "layerstacks-dense-concat-1536x16x64", "layerstacks-1536x15x64"),
    (2304, "layerstacks-dense-concat-2304x16x64", "layerstacks-2304x15x64"),
    (4096, "layerstacks-dense-concat-4096x16x64", "layerstacks-4096x15x64"),
    (6144, "layerstacks-dense-concat-6144x16x64", "layerstacks-6144x15x64"),
    (8192, "layerstacks-dense-concat-8192x16x64", "layerstacks-8192x15x64"),
    (12288, "layerstacks-dense-concat-12288x16x64", "layerstacks-12288x15x64"),
];

/// DenseConcat と同じ寸法の枠を使う SplitSkip の edition。枠を共有するので枠の数では
/// 併用を検出できず、名前で拒否する。
const SPLIT_SKIP_EDITIONS_SHARING_DENSE_CONCAT_SLOTS: &[&str] = &[
    "edition-layerstacks-halfka_hm_merged-1024x15x64-none",
    "edition-layerstacks-halfka_hm_merged-1024x15x64-threat",
    "edition-layerstacks-halfka_hm_merged-1024x15x64-threat512",
    "edition-layerstacks-halfka_hm_merged-1024x15x64-threat768",
    "edition-layerstacks-halfka_hm_merged-1536x15x64-none",
    "edition-layerstacks-halfka_hm_merged-1536x15x64-threat",
    "edition-layerstacks-halfka_hm_merged-1536x15x64-threat256",
    "edition-layerstacks-halfka_hm_merged-1536x15x64-threat512",
    "edition-layerstacks-halfka_hm_merged-1536x15x64-threat768",
    "edition-layerstacks-halfka_hm_merged-2304x15x64-none",
    "edition-layerstacks-halfka_hm_merged-2304x15x64-threat",
    "edition-layerstacks-halfka_hm_merged-2304x15x64-threat512",
    "edition-layerstacks-halfka_hm_merged-2304x15x64-threat768",
];

fn use_avx512bw_fused_1536(has_feature: &dyn Fn(&str) -> bool) -> bool {
    let excluded = [
        "mode-family",
        "mode-universal",
        "nnue-runtime-dimensions",
        "nnue-threat",
        "nnue-psqt",
        "nnue-effect-bucket",
    ];
    has_feature("layerstack-arch")
        && has_feature("ft-halfka_hm_merged")
        && has_feature("layerstacks-1536x15x32")
        && FT_FEATURES.iter().filter(|f| has_feature(f)).count() == 1
        && LAYERSTACK_FEATURES.iter().filter(|f| has_feature(f)).count() == 1
        && excluded.iter().all(|f| !has_feature(f))
}

/// 駒と Threat の FT を 2 列ずつ組にして加減算できる構成か (`nnue::ft_pair`)。
///
/// 除外するのは、列ごとの形の重みを直接読む構成 (mapping した重み、評価時に Threat を作る経路、
/// 実行時に幅を決める経路) と、駒の行を差分更新しない effect bucket。
fn use_paired_columns(has_feature: &dyn Fn(&str) -> bool) -> bool {
    let excluded = [
        "nnue-runtime-dimensions",
        "prepacked-nnue",
        "threat-refresh",
        "nnue-effect-bucket",
    ];
    has_feature("nnue-threat") && excluded.iter().all(|f| !has_feature(f))
}

/// Cargo feature 組合せの整合性を検証する。
///
/// 不正組合せが見つかれば `Err(message)` を返す。
/// preset edition の命名規則は `docs/build.md` を参照。
fn validate_feature_combination(
    has_feature: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let layerstack_arch = has_feature("layerstack-arch");
    let runtime_dimensions = has_feature("nnue-runtime-dimensions");

    let mode_universal = has_feature("mode-universal");
    let mode_family = has_feature("mode-family");
    let mode_specific = has_feature("mode-specific");
    let mode_count =
        (mode_universal as u8) + (mode_family as u8) + (mode_specific as u8);

    let layerstacks_count = LAYERSTACK_FEATURES
        .iter()
        .filter(|f| has_feature(f))
        .count();

    let ft_count = FT_FEATURES.iter().filter(|f| has_feature(f)).count();

    let mut dense_concat_slots =
        DENSE_CONCAT_SLOTS.iter().filter(|(_, feature, _)| has_feature(feature));
    let dense_concat = dense_concat_slots.next();
    if let Some(&(width, _, slot)) = dense_concat {
        if dense_concat_slots.next().is_some() {
            return Err("DenseConcat features are mutually exclusive".to_owned());
        }
        if let Some(edition) =
            SPLIT_SKIP_EDITIONS_SHARING_DENSE_CONCAT_SLOTS.iter().find(|f| has_feature(f))
        {
            return Err(format!("DenseConcat cannot be combined with the SplitSkip edition {edition}"));
        }
        if !(layerstack_arch
            && has_feature(slot)
            && layerstacks_count == 1
            && (has_feature("ft-halfka_hm_merged")
                || (matches!(width, 1024 | 1536) && has_feature("ft-halfka_merged")))
            && ft_count == 1
            && !runtime_dimensions
            && !mode_family
            && !mode_universal
            && !has_feature("nnue-effect-bucket")
            && !has_feature("prepacked-nnue"))
        {
            return Err(format!(
                "DenseConcat requires a single supported static merged HalfKA LayerStacks slot ({slot}) without EffectBucket or prepacked-nnue"
            ));
        }
    } else if let Some(&(_, feature, slot)) = DENSE_CONCAT_SLOTS
        .iter()
        .find(|(width, _, slot)| *width > 2304 && has_feature(slot))
    {
        return Err(format!("{slot} requires {feature}; SplitSkip is unavailable at this FT width"));
    }

    let threat_width_256 = has_feature("threat-width-256");
    let threat_width_512 = has_feature("threat-width-512");
    let threat_width_768 = has_feature("threat-width-768");
    let threat_width_2816 = has_feature("threat-width-2816");
    let threat_width_3072 = has_feature("threat-width-3072");
    if [
        threat_width_256,
        threat_width_512,
        threat_width_768,
        threat_width_2816,
        threat_width_3072,
    ]
        .into_iter()
        .filter(|&enabled| enabled)
        .count()
        > 1
    {
        return Err(
            "threat-width-256, threat-width-512, threat-width-768, threat-width-2816 and threat-width-3072 are mutually exclusive"
                .to_owned(),
        );
    }
    let static_layerstack = mode_specific && layerstack_arch && !runtime_dimensions;
    if threat_width_256
        && !(static_layerstack
            && (has_feature("layerstacks-1536x15x64")
                || has_feature("layerstacks-dense-concat-768x16x64")))
    {
        return Err(
            "threat-width-256 requires a static 768x16x64 DenseConcat or 1536x15x64 slot".to_owned(),
        );
    }
    let partial_width_l2_64 = has_feature("layerstacks-1024x15x64")
        || has_feature("layerstacks-1536x15x64")
        || has_feature("layerstacks-2304x15x64");
    if threat_width_512
        && !(static_layerstack && (partial_width_l2_64 || has_feature("layerstacks-1536x15x32")))
    {
        return Err("threat-width-512 requires a static 1024x15x64, 1536x15x32, 1536x15x64 or 2304x15x64 edition".to_owned());
    }
    if threat_width_768 && !(static_layerstack && partial_width_l2_64) {
        return Err("threat-width-768 requires a static 1024x15x64, 1536x15x64 or 2304x15x64 edition".to_owned());
    }

    for (enabled, width, required_ft) in [
        (threat_width_2816, 2816, 8192),
        (threat_width_3072, 3072, 6144),
    ] {
        if enabled && !(static_layerstack && dense_concat.is_some_and(|&(ft, _, _)| ft == required_ft)) {
            return Err(format!("threat-width-{width} requires a static {required_ft}x16x64 DenseConcat edition"));
        }
    }

    if has_feature("nnue-effect-bucket") {
        if !mode_specific {
            return Err(
                "nnue-effect-bucket は mode-specific の effect bucket 専用 edition でのみ有効です。\
                 universal / family / atomic feature 直指定では使えません。"
                    .to_string(),
            );
        }
        if has_feature("nnue-threat") || has_feature("nnue-psqt") {
            return Err(
                "nnue-effect-bucket は LayerStacks の base index を effect bucket 用に差し替えるため、\
                 nnue-threat / nnue-psqt と同時指定できません。"
                    .to_string(),
            );
        }
        if ft_count != 1 || !has_feature("ft-halfka_hm_merged") {
            return Err(format!(
                "nnue-effect-bucket では ft-* は ft-halfka_hm_merged だけを指定してください \
                 (現在 {ft_count} 個有効)。"
            ));
        }

        let effect_bucket_configs: &[&str] = &[
            "effect-bucket-2x2-kingfixed",
            "effect-bucket-2x2-kingbucketed",
            "effect-bucket-3x3-kingfixed",
            "effect-bucket-3x3-kingbucketed",
        ];
        let effect_bucket_config_count = effect_bucket_configs.iter().filter(|f| has_feature(f)).count();
        if effect_bucket_config_count != 1 {
            return Err(format!(
                "nnue-effect-bucket では effect-bucket-* を 1 個だけ指定してください (現在 {effect_bucket_config_count} 個有効)。"
            ));
        }
        if !has_feature("layerstack-arch") {
            return Err(
                "nnue-effect-bucket は layerstack-arch と一緒に指定してください。"
                    .to_string(),
            );
        }
    }

    // 静的 LayerStacks 実装は FT × L1 の slot ごとに生成されるため、slot が 0 個だと
    // rustc の網羅性エラーになる。atomic 直指定でも同じなので mode によらず先に弾く。
    if layerstack_arch && layerstacks_count == 0 && !runtime_dimensions {
        return Err(
            "layerstack-arch を有効化するには layerstacks-* を 1 個以上必要です。".to_string(),
        );
    }

    if layerstack_arch && ft_count == 0 && !runtime_dimensions {
        return Err("layerstack-arch を有効化するには ft-* を 1 個以上必要です。".to_string());
    }

    // mode sentinel 未指定の build は旧 atomic feature 直指定の従来運用と見なし、
    // 以降の mode 依存 check を緩和する (組合せ妥当性は user 責任)。
    if mode_count == 0 {
        return Ok(());
    }

    if mode_universal && (mode_family || mode_specific) {
        return Err(
            "edition-universal は他 edition (family / specific) と同時指定できません。\
             preset edition を 1 つだけ有効化してください。"
                .to_string(),
        );
    }
    if mode_count != 1 {
        return Err(format!(
            "mode-* features must be exactly 1; got {mode_count} \
             (universal={mode_universal}, family={mode_family}, specific={mode_specific})."
        ));
    }

    if mode_specific {
        if layerstacks_count > 1 {
            return Err(format!(
                "mode-specific では layerstacks-* を 1 個だけ指定してください (現在 {layerstacks_count} 個有効)。"
            ));
        }
        let activations: &[&str] = &[
            "halfkx-activation-crelu",
            "halfkx-activation-screlu",
            "halfkx-activation-pairwise",
        ];
        let activation_count =
            activations.iter().filter(|f| has_feature(f)).count();
        if activation_count > 1 {
            return Err(format!(
                "mode-specific では halfkx-activation-* を 1 個までしか指定できません (現在 {activation_count} 個有効)。"
            ));
        }
        if ft_count > 1 {
            return Err(format!(
                "mode-specific では ft-* を 1 個までしか指定できません (現在 {ft_count} 個有効)。"
            ));
        }
    }

    // SplitSkip の L0=768/512 では進行度の差分更新が NPS を下げるため、対象の slot を限定する。
    if has_feature("nnue-progress-diff") {
        let valid = mode_specific
            && (has_feature("layerstacks-1536x15x32")
                || has_feature("layerstacks-1536x31x32")
                || has_feature("layerstacks-3072x15x32")
                || has_feature("layerstacks-2304x15x64")
                || has_feature("layerstacks-3072x15x64")
                || has_feature("layerstacks-1536x15x64")
                || dense_concat.is_some());
        if !valid {
            return Err(
                "nnue-progress-diff は mode-specific + layerstacks-1536x15x32 / layerstacks-1536x31x32 \
                 / layerstacks-3072x15x32 / layerstacks-2304x15x64 / layerstacks-3072x15x64 / layerstacks-1536x15x64 / DenseConcat でのみ有効です。他構成では NPS が退行します。"
                    .to_string(),
            );
        }
    }

    Ok(())
}
