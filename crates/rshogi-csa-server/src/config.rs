//! Floodgate 運用機能の gate 定義。
//!
//! Floodgate 系の運用機能（定期スケジューラ、レート差ベースペアリング、履歴
//! 永続化、`players.yaml` 互換レート保存、駒落ち対局、重複ログイン方針）を
//! 起動設定で明示的に opt-in させるための共通 validation を提供する。
//! 各 frontend は要求中の機能を [`FloodgateFeatureIntent`] に組み立て、
//! [`validate_floodgate_feature_gate`] に通してから機能を有効化する。

/// 起動時に Floodgate 系機能のうち何を有効化したいかを表す意図。
///
/// 現時点では各 frontend から `Default::default()` を渡すだけだが、Floodgate
/// 機能実装時に該当フラグを true にして gate へ接続する。実配線されていない
/// 機能はここに placeholder として足さず、接続するタイミングで追加する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FloodgateFeatureIntent {
    pub enable_scheduler: bool,
    pub use_non_direct_pairing: bool,
    pub enable_duplicate_login_policy: bool,
    /// Ruby shogi-server 互換 `players.yaml` 形式でレートを永続化する経路を
    /// 有効化する意図。`PlayersYamlRateStorage` を起動時に読み込み、終局時に
    /// 書き戻す経路を本フラグで gate する。
    pub enable_persistent_player_rates: bool,
    /// Floodgate 履歴（開始時刻・ペア・結果）を再起動跨ぎで参照可能に永続化
    /// する経路を有効化する意図。`JsonlFloodgateHistoryStorage` を起動時に
    /// 構築し、終局時に append する経路を本フラグで gate する。
    pub enable_floodgate_history: bool,
    /// 切断時の再接続プロトコル（grace 期間中の対局状態保持と再接続要求受理）
    /// を有効化する意図。本フラグが `true` のとき、各 frontend は
    /// `reconnect_grace_duration > 0` を運用設定として受け付け、`Game_Summary`
    /// 末尾拡張行で配布した `reconnect_token` の照合・状態再送・grace 満了時の
    /// 切断敗北確定を有効化する。`allow_floodgate_features` の opt-in なしで本
    /// 機能を要求した場合は起動を fail-fast する。
    pub enable_reconnect_protocol: bool,
}

/// 真偽文字列を `bool` に解決する汎用パーサ。
///
/// 環境変数など文字列経由で `bool` を受け取る経路（Workers frontend など）で
/// 利用する。`true` / `1` / `yes` / `on` を `true`、`false` / `0` / `no` /
/// `off` を `false` として受理する。case-insensitive かつ前後空白を `trim`
/// してから判定するため、`"true\n"` や `" 1 "` も許容する。`None` または空白
/// のみの入力は **`false` 既定**で扱う（個別フラグの保守的既定値）。
///
/// エラーメッセージは特定の環境変数名や CLI フラグ名に依存しない汎用形で
/// 返す。呼び出し側で `ALLOW_FLOODGATE_FEATURES` / `--allow-floodgate-features`
/// 等のフラグ名 prefix を `map_err` で付加する想定。
pub fn parse_truthy_bool_env(raw: Option<&str>) -> Result<bool, String> {
    let normalized = raw.unwrap_or("false").trim();
    if normalized.eq_ignore_ascii_case("true")
        || normalized.eq_ignore_ascii_case("yes")
        || normalized.eq_ignore_ascii_case("on")
        || normalized == "1"
    {
        return Ok(true);
    }
    if normalized.eq_ignore_ascii_case("false")
        || normalized.eq_ignore_ascii_case("no")
        || normalized.eq_ignore_ascii_case("off")
        || normalized == "0"
    {
        return Ok(false);
    }
    Err(format!("expected true|false|1|0|yes|no|on|off, got {normalized:?}"))
}

/// 真偽文字列から Floodgate 機能 gate を解決する。
///
/// TCP frontend は clap が直接 `bool` にパースするため本関数を経由しない。
/// 環境変数など文字列経由で読む経路（Workers frontend など）で利用する。
/// 入力は前後空白を `trim` してから判定するため、`"true\n"` や `" 1 "` も
/// 許容する。
///
/// 実装は [`parse_truthy_bool_env`] を呼び出し、エラー時は
/// `"allow_floodgate_features: "` prefix を付与した文字列を返す。既存呼び出し
/// 側（`?` 伝播 / Err 分岐）の semantics を完全に保持する。
pub fn parse_allow_floodgate_features(raw: Option<&str>) -> Result<bool, String> {
    parse_truthy_bool_env(raw).map_err(|e| format!("allow_floodgate_features: {e}"))
}

/// Floodgate 機能が要求されているかを検証する。
///
/// フロントエンドに依らず、`allow_floodgate_features` が `false` のまま
/// Floodgate 系機能を要求した場合にエラーを返す。エラーメッセージは特定の
/// 環境変数名や CLI フラグ名に依存しない汎用形で返す（呼び出し側で
/// `ALLOW_FLOODGATE_FEATURES` / `--allow-floodgate-features` 等に読み替える）。
pub fn validate_floodgate_feature_gate(
    allow_floodgate_features: bool,
    intent: FloodgateFeatureIntent,
) -> Result<(), String> {
    let mut requested = Vec::new();
    if intent.enable_scheduler {
        requested.push("scheduler");
    }
    if intent.use_non_direct_pairing {
        requested.push("non_direct_pairing");
    }
    if intent.enable_duplicate_login_policy {
        requested.push("duplicate_login_policy");
    }
    if intent.enable_persistent_player_rates {
        requested.push("persistent_player_rates");
    }
    if intent.enable_floodgate_history {
        requested.push("floodgate_history");
    }
    if intent.enable_reconnect_protocol {
        requested.push("reconnect_protocol");
    }
    if requested.is_empty() || allow_floodgate_features {
        return Ok(());
    }
    Err(format!(
        "floodgate features require allow_floodgate_features=true: {}",
        requested.join(", ")
    ))
}
