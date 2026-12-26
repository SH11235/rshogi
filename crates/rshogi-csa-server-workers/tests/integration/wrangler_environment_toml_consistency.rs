//! CI が deploy に使う `wrangler.production.toml` / `wrangler.staging.toml` の宣言が
//! `ConfigKeys` と一致することの検証。
//!
//! `[vars]` は [`ConfigKeys::SHARED_PUBLIC_VARS_KEYS`] と完全一致を求めるので、secret で渡す
//! [`ConfigKeys::LOCAL_DEV_ONLY_VARS_KEYS`] と、deploy 時に注入する
//! [`ConfigKeys::RUNTIME_INJECTED_VARS_KEYS`] を書いた場合も失敗する。

use std::collections::BTreeSet;

use rshogi_csa_server_workers::config::ConfigKeys;

pub(super) fn load(file_name: &str) -> toml::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file_name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    toml::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

/// 配列テーブルの各エントリから `field` の値を集める。
fn entry_names<'a>(entries: Option<&'a toml::Value>, field: &str) -> BTreeSet<&'a str> {
    entries
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get(field)?.as_str())
        .collect()
}

pub(super) fn assert_declarations(
    file_name: &str,
    doc: &toml::Value,
    r2_bindings: BTreeSet<&str>,
    vars_keys: BTreeSet<&str>,
) {
    let keys = |names: &[&'static str]| names.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(entry_names(doc.get("r2_buckets"), "binding"), r2_bindings, "{file_name}: R2");
    assert_eq!(
        entry_names(doc.get("d1_databases"), "binding"),
        keys(ConfigKeys::ALL_D1_BINDINGS),
        "{file_name}: D1"
    );
    let durable_objects = doc.get("durable_objects").and_then(|v| v.get("bindings"));
    assert_eq!(
        entry_names(durable_objects, "name"),
        keys(ConfigKeys::ALL_DO_BINDINGS),
        "{file_name}: Durable Objects"
    );
    let vars: BTreeSet<_> =
        doc["vars"].as_table().expect("[vars]").keys().map(String::as_str).collect();
    assert_eq!(vars, vars_keys, "{file_name}: [vars]");
    // 別の cron が残ると account あたりの cron trigger 上限を超えるので、完全一致を求める。
    let crons: Vec<_> = doc["triggers"]["crons"]
        .as_array()
        .expect("[triggers] crons")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(crons, [rshogi_csa_server_workers::SCHEDULED_CRON], "{file_name}: crons");
}

#[test]
fn deployed_wrangler_tomls_match_config_keys() {
    for file_name in ["wrangler.production.toml", "wrangler.staging.toml"] {
        let doc = load(file_name);
        let declared = entry_names(doc.get("r2_buckets"), "binding");
        let r2_bindings = ConfigKeys::ALL_R2_BINDINGS
            .iter()
            .copied()
            .chain(
                ConfigKeys::OPTIONAL_R2_BINDINGS
                    .iter()
                    .copied()
                    .filter(|name| declared.contains(name)),
            )
            .collect();
        let vars_keys = ConfigKeys::SHARED_PUBLIC_VARS_KEYS.iter().copied().collect();
        assert_declarations(file_name, &doc, r2_bindings, vars_keys);
    }
}
