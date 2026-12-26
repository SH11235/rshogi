//! `X-Client` ヘッダ値を運用ログ向けに正規化する純粋ロジック。
//!
//! https://github.com/SH11235/rshogi/issues/564 設計 v4 §3 に対応。viewer 配信 API のレスポンスログに
//! `client_kind=<kind>` として埋め込むため、任意文字列が logfmt を破壊しない
//! よう kebab-case ASCII (`[a-z0-9-]`) のみを許可するホワイトリスト方式で
//! 正規化する。
//!
//! # フォーマット契約
//! `<client>/<version>` 形式の `<client>` 部分のみを抽出する。`/` を含まない
//! 場合は全体を `<client>` とみなす。
//!
//! # 戻り値
//! - `Some(raw)` で kebab-case ASCII かつ 1..=64 文字 → 抽出した kind
//! - `Some(raw)` で正規化規則に違反 → `"invalid"`
//! - `None` (ヘッダ欠落) → `"unknown"`
//!
//! 戻り値はそのまま logfmt の値として埋め込める ASCII 文字列であることを保証
//! する。`viewer_api.rs` の `extract_client_kind` から呼ばれる。
//!
//! Workers ランタイム (`worker::Request`) は wasm32 専用だが、本モジュールは
//! 純粋関数のためホスト target でもテスト可能。`worker::Request` 依存部分は
//! `viewer_api::extract_client_kind` 側に留める。

/// `client_kind` の最大長。logfmt にそのまま流すため過大な値を弾く。
pub const MAX_CLIENT_KIND_LEN: usize = 64;

/// `Some("ramu-shogi-web/0.1.0")` 等の `X-Client` ヘッダ値を `client_kind`
/// 文字列に正規化する。
///
/// - `None` → `"unknown"` (ヘッダ未送信)
/// - `<kind>` 部分 (`/` までの prefix) が空 / 65 文字以上 / kebab-case ASCII
///   外を含む → `"invalid"`
/// - それ以外 → `<kind>` 部分をそのまま返す
pub fn normalize_client_kind(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return "unknown".to_owned();
    };
    // `<kind>/<version>` の `<kind>` 側のみを抽出。`/` が無い場合は全体が `<kind>`。
    let kind = raw.split('/').next().unwrap_or("");
    if kind.is_empty() || kind.len() > MAX_CLIENT_KIND_LEN {
        return "invalid".to_owned();
    }
    // kebab-case ASCII のみ許可。logfmt 破壊文字 (`=` `空白` `\n` `\r` 等) を排除。
    if !kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return "invalid".to_owned();
    }
    kind.to_owned()
}
