//! 運用者が `wrangler.toml` の雛形にする `wrangler.toml.example` の宣言が `ConfigKeys` と
//! 一致することの検証。`wrangler dev` がそのまま動くよう、deploy 先では secret にする
//! [`ConfigKeys::LOCAL_DEV_ONLY_VARS_KEYS`] も `[vars]` に置く。

use rshogi_csa_server_workers::config::ConfigKeys;

use super::wrangler_environment_toml_consistency::{assert_declarations, load};

#[test]
fn wrangler_template_matches_config_keys() {
    let file_name = "wrangler.toml.example";
    let r2_bindings = ConfigKeys::ALL_R2_BINDINGS
        .iter()
        .chain(ConfigKeys::OPTIONAL_R2_BINDINGS)
        .copied()
        .collect();
    let vars_keys = ConfigKeys::SHARED_PUBLIC_VARS_KEYS
        .iter()
        .chain(ConfigKeys::LOCAL_DEV_ONLY_VARS_KEYS)
        .copied()
        .collect();
    assert_declarations(file_name, &load(file_name), r2_bindings, vars_keys);
}
