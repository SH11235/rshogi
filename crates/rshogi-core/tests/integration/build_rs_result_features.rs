//! build.rs の結果を変える feature の判定 (`result_features`) の単体テスト。

include!("../../build/result_features.rs");

#[test]
fn real_manifest_lists_every_feature_and_default_build_is_neutral() {
    let manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let names = manifest_features(&manifest);
    for name in [
        "default",
        "use-lazy-evaluate",
        "search-pass-rules",
        "nnue-progress-diff",
        "edition-universal",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}");
    }
    assert!(!names.iter().any(|n| n.starts_with('"') || n.contains(' ')));
    // 既定の universal edition が引き込む feature は結果を変えない側に入る。
    let universal = [
        "default",
        "edition-universal",
        "mode-universal",
        "nnue-runtime-dimensions",
        "halfkx-arch",
        "nnue-psqt",
        "nnue-threat",
    ];
    let has = move |name: &str| universal.contains(&name);
    assert!(result_features(&manifest, &has).is_empty());
    let specific = |name: &str| {
        [
            "edition-layerstacks-halfka_hm_merged-1536x15x32-none",
            "mode-specific",
            "layerstack-arch",
            "ft-halfka_hm_merged",
            "layerstacks-1536x15x32",
            "nnue-progress-diff",
            "use-lazy-evaluate",
        ]
        .contains(&name)
    };
    assert_eq!(
        result_features(&manifest, &specific),
        ["nnue-progress-diff", "use-lazy-evaluate"]
    );
}
