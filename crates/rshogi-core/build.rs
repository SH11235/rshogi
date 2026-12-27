//! Cargo feature 組合せ整合性チェック。
//!
//! 純粋ロジックは `build/checks.rs` の `validate_feature_combination` に切り出してある。
//! preset edition の命名規則は `docs/build.md` を参照。

use std::env;

include!("build/checks.rs");
include!("build/result_features.rs");
include!("build/embedded_spsa.rs");

#[path = "src/search/spsa_params.rs"]
mod spsa_params;

fn has_feature(name: &str) -> bool {
    // Cargo は有効化された feature を `CARGO_FEATURE_<UPPER_SNAKE>` 環境変数で
    // build script に渡す (ハイフンは `_` に置換、大文字化)。
    let env_name = format!("CARGO_FEATURE_{}", name.to_ascii_uppercase().replace('-', "_"));
    env::var_os(env_name).is_some()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/checks.rs");
    println!("cargo:rustc-check-cfg=cfg(ls_avx512bw_fused_1536)");
    if use_avx512bw_fused_1536(&has_feature) {
        println!("cargo:rustc-cfg=ls_avx512bw_fused_1536");
    }
    println!("cargo:rustc-check-cfg=cfg(ls_paired_columns)");
    println!("cargo:rustc-check-cfg=cfg(ls_merged_threat)");
    let target = |key: &str| env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_ARCH") == "x86_64"
        && target("CARGO_CFG_TARGET_FEATURE").split(',').any(|feature| feature == "avx2")
        && use_paired_columns(&has_feature)
    {
        println!("cargo:rustc-cfg=ls_paired_columns");
        if use_merged_threat(&has_feature) {
            println!("cargo:rustc-cfg=ls_merged_threat");
        }
    }

    if let Err(msg) = validate_feature_combination(&has_feature) {
        panic!("rshogi-core build.rs: {msg}");
    }
    println!("cargo:rustc-check-cfg=cfg(ls_dense_concat)");
    println!("cargo:rustc-check-cfg=cfg(ls_dense_concat_large)");
    println!("cargo:rustc-check-cfg=cfg(ls_dense_concat_dedicated)");
    if let Some(&(width, _, _)) =
        DENSE_CONCAT_SLOTS.iter().find(|(_, feature, _)| has_feature(feature))
    {
        println!("cargo:rustc-cfg=ls_dense_concat");
        if !matches!(width, 1024 | 1536 | 2304) {
            println!("cargo:rustc-cfg=ls_dense_concat_dedicated");
        }
        if width > 2304 {
            println!("cargo:rustc-cfg=ls_dense_concat_large");
        }
    }

    if has_feature("fixed-search-params") {
        println!("cargo:rerun-if-changed=build/embedded_spsa.rs");
        println!("cargo:rerun-if-changed=src/search/spsa_params.rs");
        let Some((_, entries)) = read_embedded_spsa_params() else {
            panic!(
                "rshogi-core build.rs: feature `fixed-search-params` は探索係数を build 時の値に固定するので、\
                 値の指定が必要です。環境変数 {EMBED_SPSA_VAR} に .params の絶対パスを渡すか、\
                 この feature を外してください。"
            );
        };
        write_spsa_entries("fixed_search_params.rs", &entries);
    }

    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=build/result_features.rs");
    let manifest = std::fs::read_to_string(
        std::path::Path::new(&env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
            .join("Cargo.toml"),
    )
    .expect("rshogi-core の Cargo.toml を読めません");
    println!(
        "cargo:rustc-env=RSHOGI_CORE_RESULT_FEATURES={}",
        result_features(&manifest, &has_feature).join(",")
    );
}
