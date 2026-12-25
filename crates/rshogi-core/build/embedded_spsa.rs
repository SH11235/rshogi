// `RSHOGI_EMBED_SPSA_PARAMS` の読み取り。rshogi-core と rshogi-usi の build script から include! する。

const EMBED_SPSA_VAR: &str = "RSHOGI_EMBED_SPSA_PARAMS";

/// `RSHOGI_EMBED_SPSA_PARAMS` (`.params` の絶対パス) の内容 (改行は `\n` に揃える) と、名前と値。
/// 指定が無ければ `None`。
fn read_embedded_spsa_params() -> Option<(String, Vec<(String, i32)>)> {
    println!("cargo:rerun-if-env-changed={EMBED_SPSA_VAR}");
    let path = std::env::var_os(EMBED_SPSA_VAR).filter(|v| !v.is_empty())?;
    let path = std::path::PathBuf::from(path);
    // build script の作業ディレクトリは crate の dir なので、相対パスは呼び出し側の意図とずれる
    assert!(path.is_absolute(), "{EMBED_SPSA_VAR} は絶対パスで指定してください: {}", path.display());
    println!("cargo:rerun-if-changed={}", path.display());
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{EMBED_SPSA_VAR} を読めません ({}): {e}", path.display()))
        .replace("\r\n", "\n");
    let entries = spsa_params::parse_spsa_params(&content);
    assert!(!entries.is_empty(), "{EMBED_SPSA_VAR} のファイルに SPSA の値の行がありません");
    Some((content, entries))
}

/// 名前と値を Rust の配列として書く。値をテキストのまま実行ファイルに残さないため、build 時に数値にする。
fn write_spsa_entries(file_name: &str, entries: &[(String, i32)]) {
    let mut code = String::from("&[\n");
    for (name, value) in entries {
        code.push_str(&format!("    ({name:?}, {value}),\n"));
    }
    code.push_str("]\n");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join(file_name);
    std::fs::write(&out, code).unwrap_or_else(|e| panic!("{} を書けません: {e}", out.display()));
}
