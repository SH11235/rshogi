//! viewer 配信 API 用の R2 補助インデックス (`games-index/...`)。
//!
//! 終局時に [`crate::game_room::GameRoom::export_kifu_to_r2`] が CSA 本文を
//! `KIFU_BUCKET` に書き込んだ直後、本モジュールのキー生成 + JSON 直列化を
//! 経由して `games-index/<inv_ended_at_ms>-<game_id>.json` を 1 件追加する。
//!
//! # キー設計
//!
//! - prefix: `games-index/`
//! - 並び順軸: `ended_at_ms` (Floodgate 履歴と同じ軸。長時間対局が古いキーになる
//!   start_time 軸の問題を回避)
//! - lex 順 = 数値降順を成立させるため、`inv_ms = INV_BASE - ended_at_ms` を
//!   `{:014}` でゼロパディングして key 先頭に置く。`INV_BASE = 99_999_999_999_999`
//!   (= `10^14 - 1`) で `ended_at_ms ∈ [0, INV_BASE]` を仮定し、書式上は常に 14 桁。
//! - `<game_id>` は [`crate::floodgate_history::validate_key_component`] で
//!   ASCII 英数 + `-` `_` のみを許可する。それ以外は `StorageError::Malformed`。
//!
//! # 不変条件
//!
//! - 1 対局 = 1 オブジェクト、本文は単一 JSON entry。
//! - 並行書き込み中の pagination 整合: 新着 entry は既存 cursor より前に挿入
//!   される (cursor 位置で見落とされる) が、これは仕様として明示的に許容する。
//! - 同一 ms に同一 `game_id` の終局は DO の単一 finalize で 1 度しか起きない
//!   (room_id ごとに DO 一意) ため、key は `room_id × ended_at_ms × game_id`
//!   の積で一意。
//!
//! # ホスト側ユニットテスト
//!
//! `inv_ms` のゼロパディングと key formatter を host target で検証する。R2 アダプタ固有の経路 (list /
//! pagination) は `wrangler dev` で別途確認する。

use rshogi_csa_server::config::{
    FloodgateFeatureIntent, parse_allow_floodgate_features, validate_floodgate_feature_gate,
};
use rshogi_csa_server::error::StorageError;
use serde::Serialize;

#[cfg(target_arch = "wasm32")]
use crate::config::ConfigKeys;
use crate::floodgate_history::validate_key_component;

/// `inv_ms = INV_BASE - ended_at_ms` の基準値。`10^14 - 1` を u64 で表現。
///
/// `ended_at_ms` が西暦 5138 年 (= INV_BASE 直前) を超える場合は overflow で減算が
/// 失敗するが、本コードベース運用上ここに到達することは想定しない。仮に到達した
/// 場合は `validate_inv_ms` 経由で `Err` を返し、index put は best-effort で skip
/// する経路に乗せる。
pub const INV_BASE: u64 = 99_999_999_999_999;

/// `games-index/` prefix。一覧 API はこの prefix に対して R2 list を発行する。
pub const KEY_PREFIX: &str = "games-index/";

/// 1 対局 1 オブジェクトの index key を構築する。
///
/// `ended_at_ms` が `INV_BASE` を超える場合は `StorageError::Malformed` を返す
/// (write 経路で best-effort 失敗として観測ログに残す)。
pub fn games_index_key(ended_at_ms: u64, game_id: &str) -> Result<String, StorageError> {
    let validated = validate_key_component(game_id)?;
    if ended_at_ms > INV_BASE {
        return Err(StorageError::Malformed(format!(
            "ended_at_ms {ended_at_ms} exceeds INV_BASE {INV_BASE}"
        )));
    }
    let inv = INV_BASE - ended_at_ms;
    Ok(format!("{KEY_PREFIX}{inv:014}-{validated}.json"))
}

/// `key` が `game_id` の games-index key (`games-index/<inv 14 桁>-<game_id>.json`) か。
///
/// key の先頭は終了時刻由来なので、`game_id` から前方一致では引けない。終了時刻が
/// 分からない対局の index を探すときに、list した key をこの関数でふるい分ける。
/// `<game_id>` 部分は完全一致で比べる (別の対局の ID が同じ文字列で終わっていても拾わない)。
pub fn is_games_index_key_of(key: &str, game_id: &str) -> bool {
    const INV_DIGITS: usize = 14;
    let Some(rest) = key.strip_prefix(KEY_PREFIX) else {
        return false;
    };
    let bytes = rest.as_bytes();
    bytes.len() > INV_DIGITS
        && bytes[..INV_DIGITS].iter().all(u8::is_ascii_digit)
        && bytes[INV_DIGITS] == b'-'
        && rest[INV_DIGITS + 1..].strip_suffix(".json") == Some(game_id)
}

/// games-index に書き込む 1 entry の wire format。
///
/// API contract A (https://github.com/SH11235/rshogi/issues/542 issuecomment-4338125621) に準拠し、`result_kind` /
/// `end_reason` を **2 フィールドに分離** する。client 側 (ramu-shogi viewer)
/// は両者を合わせて UI 表示用の構造化結果に変換する。
///
/// `source` は `"kifu"` / `"floodgate"` / `"wdoor"` / `"upload"` の 4 値。
/// `"floodgate"` は「Floodgate gating が opt-in された worker
/// (`ALLOW_FLOODGATE_FEATURES` 立ち + `FLOODGATE_HISTORY_BUCKET` binding 解決可)
/// で起きた終局」を意味し、`floodgate-history/` への put 成否は反映しない。
/// `"wdoor"` / `"upload"` は管理 API で取り込んだ外部棋譜
/// ([`SOURCE_WDOOR`] / [`SOURCE_UPLOAD`]) で、player ID を持たず、内部
/// レーティング集計の対象外になる。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct GamesIndexEntry<'a> {
    pub game_id: &'a str,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub black_handle: &'a str,
    pub white_handle: &'a str,
    /// LOGIN credential から導出した公開用 opaque ID。旧 meta では省略される。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black_player_id: Option<&'a str>,
    /// LOGIN credential から導出した公開用 opaque ID。旧 meta では省略される。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_player_id: Option<&'a str>,
    pub result_kind: &'static str,
    pub end_reason: &'static str,
    pub moves_count: u32,
    /// 外部棋譜で持ち時間を判定できないときだけ省略する。自前サーバーの対局は常に `Some`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<ClockSpec<'a>>,
    pub source: &'static str,
    /// `wdoor` はゲーム名 (例 `floodgate-300-10F`)、`upload` は取り込み時に指定した大会名など。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<&'a str>,
    /// `wdoor` から参照取り込みした棋譜の元 URL。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_url: Option<&'a str>,
}

/// wdoor の Floodgate から取り込んだ対局の `source` 値。
pub const SOURCE_WDOOR: &str = "wdoor";

/// 管理者がアップロードした棋譜の `source` 値。
pub const SOURCE_UPLOAD: &str = "upload";

/// 外部棋譜 (`wdoor` / `upload`) を除外する SQL 条件。レーティング集計と
/// プレイヤー詳細の対局一覧で共有する。
pub const NOT_EXTERNAL_SOURCE_SQL: &str = "source NOT IN ('wdoor','upload')";

/// 外部から取り込んだ棋譜の `source` かどうか。
pub fn is_external_source(source: &str) -> bool {
    source == SOURCE_WDOOR || source == SOURCE_UPLOAD
}

/// `clock` field の wire 形状。`kind` は `wrangler.toml::CLOCK_KIND` と同一の
/// snake_case 値域 (`countdown` / `countdown_msec` / `fischer` / `stopwatch`)。
///
/// 各時計方式で意味のある field は限定されるため、未使用 field は `None` で省略する
/// (serde の `skip_serializing_if`)。
/// `black_total_*` / `white_total_*` は先後別の上書きで、省略時は対応する `total_*` を使う。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ClockSpec<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black_total_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_total_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black_total_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_total_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black_total_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_total_min: Option<u32>,
    pub kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byoyomi_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byoyomi_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub increment_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byoyomi_min: Option<u32>,
}

impl<'a> ClockSpec<'a> {
    /// `rshogi_csa_server::ClockSpec` から wire 表現を構築する。各時計方式の
    /// 専用フィールドのみを埋め、それ以外は `None` で省略する。
    pub fn from_server(spec: &'a rshogi_csa_server::ClockSpec) -> Self {
        match spec {
            rshogi_csa_server::ClockSpec::Countdown {
                total_time_sec,
                byoyomi_sec,
                black_total_time_sec,
                white_total_time_sec,
            } => Self {
                black_total_sec: *black_total_time_sec,
                white_total_sec: *white_total_time_sec,
                black_total_ms: None,
                white_total_ms: None,
                black_total_min: None,
                white_total_min: None,
                kind: "countdown",
                total_sec: Some(*total_time_sec),
                byoyomi_sec: Some(*byoyomi_sec),
                byoyomi_ms: None,
                increment_sec: None,
                total_ms: None,
                total_min: None,
                byoyomi_min: None,
            },
            rshogi_csa_server::ClockSpec::CountdownMsec {
                total_time_ms,
                byoyomi_ms,
                black_total_time_ms,
                white_total_time_ms,
            } => Self {
                black_total_sec: None,
                white_total_sec: None,
                black_total_ms: *black_total_time_ms,
                white_total_ms: *white_total_time_ms,
                black_total_min: None,
                white_total_min: None,
                kind: "countdown_msec",
                total_sec: None,
                byoyomi_sec: None,
                byoyomi_ms: Some(*byoyomi_ms),
                increment_sec: None,
                total_ms: Some(*total_time_ms),
                total_min: None,
                byoyomi_min: None,
            },
            rshogi_csa_server::ClockSpec::Fischer {
                total_time_sec,
                increment_sec,
                black_total_time_sec,
                white_total_time_sec,
            } => Self {
                black_total_sec: *black_total_time_sec,
                white_total_sec: *white_total_time_sec,
                black_total_ms: None,
                white_total_ms: None,
                black_total_min: None,
                white_total_min: None,
                kind: "fischer",
                total_sec: Some(*total_time_sec),
                byoyomi_sec: None,
                byoyomi_ms: None,
                increment_sec: Some(*increment_sec),
                total_ms: None,
                total_min: None,
                byoyomi_min: None,
            },
            rshogi_csa_server::ClockSpec::StopWatch {
                total_time_min,
                byoyomi_min,
                black_total_time_min,
                white_total_time_min,
            } => Self {
                black_total_sec: None,
                white_total_sec: None,
                black_total_ms: None,
                white_total_ms: None,
                black_total_min: *black_total_time_min,
                white_total_min: *white_total_time_min,
                kind: "stopwatch",
                total_sec: None,
                byoyomi_sec: None,
                byoyomi_ms: None,
                increment_sec: None,
                total_ms: None,
                total_min: Some(*total_time_min),
                byoyomi_min: Some(*byoyomi_min),
            },
        }
    }
}

/// `GameResult` から `(result_kind, end_reason)` を導出する。
///
/// API contract A の値域:
/// - `result_kind ∈ {"WIN_BLACK", "WIN_WHITE", "DRAW", "ABORT"}`
/// - `end_reason ∈ {"RESIGN", "TIME_UP", "ILLEGAL", "JISHOGI", "OUTE_SENNICHITE",
///   "SENNICHITE", "MAX_MOVES", "ABNORMAL"}`
///
/// `Abnormal { winner: None }` だけは結果が不確定なので `result_kind = "ABORT"`
/// で表現する。それ以外は勝者または引き分けが確定しているため `WIN_*` / `DRAW`
/// に分類する。
pub fn classify_result(
    result: &rshogi_csa_server::game::result::GameResult,
) -> (&'static str, &'static str) {
    use rshogi_csa_server::game::result::GameResult;
    use rshogi_csa_server::types::Color;

    fn winner_kind(c: Color) -> &'static str {
        match c {
            Color::Black => "WIN_BLACK",
            Color::White => "WIN_WHITE",
        }
    }

    match result {
        GameResult::Toryo { winner } => (winner_kind(*winner), "RESIGN"),
        GameResult::TimeUp { loser } => (winner_kind(loser.opposite()), "TIME_UP"),
        GameResult::IllegalMove { loser, .. } => (winner_kind(loser.opposite()), "ILLEGAL"),
        GameResult::Kachi { winner } => (winner_kind(*winner), "JISHOGI"),
        GameResult::OuteSennichite { loser } => (winner_kind(loser.opposite()), "OUTE_SENNICHITE"),
        GameResult::Sennichite => ("DRAW", "SENNICHITE"),
        GameResult::MaxMoves => ("DRAW", "MAX_MOVES"),
        GameResult::Abnormal { winner } => match winner {
            Some(c) => (winner_kind(*c), "ABNORMAL"),
            None => ("ABORT", "ABNORMAL"),
        },
    }
}

/// `source` フィールド (`"kifu"` / `"floodgate"`) を env から導出する。
///
/// 「Floodgate gating が opt-in されており (`ALLOW_FLOODGATE_FEATURES`)、
/// `FLOODGATE_HISTORY_BUCKET` binding も解決可能」な構成を `"floodgate"` と
/// 表現する。それ以外はすべて `"kifu"`。`floodgate-history/` への put 成否は
/// 判定材料にしない (= live entry put 時点では終局していない / floodgate-history
/// は終局時にしか書かない、という非対称性を吸収する)。
///
/// games-index の終局時 entry 経路と live-games-index の対局開始時 entry 経路
/// の双方から呼び出して `source` の値を完全に揃えるための共通 helper。
///
/// `Env` 依存は `worker::Env` の var / bucket 取得だけに閉じており、純粋判定
/// ロジック自体は [`classify_index_source_from_inputs`] に切り出してある。
///
/// `worker` クレートは `cfg(target_arch = "wasm32")` でのみ依存に含まれるため、
/// 本関数も wasm32 ビルドに限定する。
#[cfg(target_arch = "wasm32")]
pub fn resolve_index_source(env: &worker::Env) -> &'static str {
    let allow_raw = env.var(ConfigKeys::ALLOW_FLOODGATE_FEATURES).ok().map(|v| v.to_string());
    let bucket_resolves = env.bucket(ConfigKeys::FLOODGATE_HISTORY_BUCKET_BINDING).is_ok();
    classify_index_source_from_inputs(allow_raw.as_deref(), bucket_resolves)
}

/// [`resolve_index_source`] の純粋関数版。
///
/// `allow_raw`: `ALLOW_FLOODGATE_FEATURES` env の生文字列 (未設定なら `None`)。
/// `bucket_resolves`: `FLOODGATE_HISTORY_BUCKET` binding が解決できたか。
///
/// `parse_allow_floodgate_features` と `validate_floodgate_feature_gate`
/// を経由して "Floodgate 履歴 opt-in が成立する構成" を判定し、binding まで
/// 揃っている場合に限り `"floodgate"` を返す。それ以外 (opt-in 未成立、
/// gate 不整合、binding 未解決) はすべて `"kifu"` に倒す。
pub fn classify_index_source_from_inputs(
    allow_raw: Option<&str>,
    bucket_resolves: bool,
) -> &'static str {
    // env 値の読み取り失敗 (parse error / gate 不整合) は kifu 側に倒す。
    // viewer 配信 API 用 index は best-effort なので、設定不正で `floodgate`
    // を誤って付けるよりは保守的に "kifu" を返すほうが矛盾が少ない。
    let allow = match parse_allow_floodgate_features(allow_raw) {
        Ok(v) => v,
        Err(_) => return "kifu",
    };
    if !allow {
        return "kifu";
    }
    let intent = FloodgateFeatureIntent {
        enable_floodgate_history: true,
        ..FloodgateFeatureIntent::default()
    };
    if validate_floodgate_feature_gate(allow, intent).is_err() {
        return "kifu";
    }
    if !bucket_resolves {
        return "kifu";
    }
    "floodgate"
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_csa_server::game::result::{GameResult, IllegalReason};
    use rshogi_csa_server::types::Color;

    #[test]
    fn games_index_key_inv_ms_zero_pads_for_recent_timestamp() {
        // epoch ms (13 桁) でも inv は 14 桁ゼロパディングで揃う。
        let ended = 1_777_392_877_244_u64;
        let key = games_index_key(ended, "lobby-cross-fischer-1777391025209").unwrap();
        // INV_BASE - 1_777_392_877_244 = 98_222_607_122_755 (14 桁)
        assert_eq!(key, "games-index/98222607122755-lobby-cross-fischer-1777391025209.json");
    }

    #[test]
    fn classify_result_names_the_winning_side() {
        let (black, white) = (Color::Black, Color::White);
        for (result, expected) in [
            (GameResult::Toryo { winner: black }, ("WIN_BLACK", "RESIGN")),
            (GameResult::Toryo { winner: white }, ("WIN_WHITE", "RESIGN")),
            (GameResult::TimeUp { loser: black }, ("WIN_WHITE", "TIME_UP")),
            (
                GameResult::IllegalMove {
                    loser: white,
                    reason: IllegalReason::Generic,
                },
                ("WIN_BLACK", "ILLEGAL"),
            ),
            (GameResult::Kachi { winner: white }, ("WIN_WHITE", "JISHOGI")),
            (GameResult::OuteSennichite { loser: black }, ("WIN_WHITE", "OUTE_SENNICHITE")),
            (
                GameResult::Abnormal {
                    winner: Some(black),
                },
                ("WIN_BLACK", "ABNORMAL"),
            ),
            (GameResult::Abnormal { winner: None }, ("ABORT", "ABNORMAL")),
        ] {
            assert_eq!(classify_result(&result), expected, "{result:?}");
        }
    }

    #[test]
    fn external_source_predicate_matches_only_imported_sources() {
        assert!(is_external_source("wdoor"));
        assert!(is_external_source("upload"));
        assert!(!is_external_source("kifu"));
        assert!(!is_external_source("floodgate"));
        for source in [SOURCE_WDOOR, SOURCE_UPLOAD] {
            assert!(NOT_EXTERNAL_SOURCE_SQL.contains(&format!("'{source}'")));
        }
    }

    #[test]
    fn games_index_key_ownership_matches_only_the_exact_game_id() {
        let game_id = "wdoor-20261009000001-93ef4d36a6";
        for ended_at_ms in [0, 1, 1_777_392_877_244, INV_BASE] {
            let key = games_index_key(ended_at_ms, game_id).unwrap();
            assert!(is_games_index_key_of(&key, game_id), "key={key}");
        }
        let key = games_index_key(1_777_392_877_244, game_id).unwrap();
        for other in [
            "20261009000001-93ef4d36a6",
            "93ef4d36a6",
            "x-wdoor-20261009000001-93ef4d36a6",
            "wdoor-20261009000001-93ef4d36a",
            "",
        ] {
            assert!(!is_games_index_key_of(&key, other), "other={other:?}");
        }
        // 別の対局の ID が同じ文字列で終わっていても拾わない。
        let longer = games_index_key(1, "prefix-wdoor-20261009000001-93ef4d36a6").unwrap();
        assert!(!is_games_index_key_of(&longer, game_id));
        for malformed in [
            "games-index/",
            "games-index/123-g.json",
            "games-index/1234567890123x-g.json",
            "games-index/12345678901234_g.json",
            "games-index/12345678901234-g",
            "live-games-index/12345678901234-g.json",
            "kifu-by-id/g.meta.json",
        ] {
            assert!(!is_games_index_key_of(malformed, "g"), "key={malformed}");
        }
        assert!(is_games_index_key_of("games-index/12345678901234-g.json", "g"));
    }

    #[test]
    fn color_totals_are_recorded_in_index() {
        for (kind, unit, extra) in [
            ("countdown", "sec", "byoyomi_sec"),
            ("fischer", "sec", "increment_sec"),
            ("countdown_msec", "ms", "byoyomi_ms"),
            ("stopwatch", "min", "byoyomi_min"),
        ] {
            let input = serde_json::json!({"kind": kind, format!("total_time_{unit}"): 10, format!("black_total_time_{unit}"): 3, format!("white_total_time_{unit}"): 8, extra: 2});
            let clock: rshogi_csa_server::ClockSpec = serde_json::from_value(input).unwrap();
            let wire = serde_json::to_value(ClockSpec::from_server(&clock)).unwrap();
            assert_eq!(wire[format!("black_total_{unit}")], 3);
            assert_eq!(wire[format!("white_total_{unit}")], 8);
        }
    }
}
