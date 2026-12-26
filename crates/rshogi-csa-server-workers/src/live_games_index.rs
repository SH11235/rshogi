//! viewer 配信 API 用の R2 補助インデックス (`live-games-index/...`)。
//!
//! 進行中対局の発見手段として、`GameRoom` DO の対局開始時に
//! `live-games-index/<inv_started_ms>-<game_id>.json` を 1 件 put し、
//! 終局時に同 key を delete する。`/api/v1/games/live` ハンドラはこの prefix を
//! R2 list することで現在 active な対局一覧を返す。
//!
//! `games_index` (`games-index/`、終局時 entry) と対称設計。違いは並び順軸が
//! `started_at_ms` 降順 (= 開始が新しい順) であることと、終局後に消える点のみ。
//! `INV_BASE` と `validate_key_component` は `games_index` / `floodgate_history`
//! から再利用する (重複定義しない)。
//!
//! # 整合性モデル (best-effort, eventual)
//!
//! - 対局開始 → R2 put までの数百 ms ～ 数秒は live に出てこない
//! - 終局 → R2 delete までは live に残る (viewer の click 時に既に終局済 cfg)
//! - DO crash で put 済だが delete されない orphan が残るリスクあり
//!   (orphan sweep は https://github.com/SH11235/rshogi/issues/551 で扱う backfill ジョブに統合する)
//! - https://github.com/SH11235/rshogi/issues/636: viewer API (`/api/v1/games/live`) は `caches.default` で
//!   60 秒 TTL の per-URL cache を被せる。R2 put / delete の反映に追加で
//!   **最大 60 秒** の cache stale が乗る。具体的には:
//!     - 対局開始 → live list に現れるまで: 上記 R2 put 反映 + 60 秒
//!     - 終局 → live list から消えるまで: 上記 R2 delete 反映 + 60 秒
//!
//! pagination 中に entry が追加・削除されうるため、同じ cursor で 2 回 list を
//! 呼んでも結果集合が一致しない。viewer 側は live entry を **発見手段** として
//! 扱い、行クリック時に WS spectate 接続で実状態を確認する前提。

use rshogi_csa_server::error::StorageError;
use serde::Serialize;

use crate::floodgate_history::validate_key_component;
use crate::games_index::{ClockSpec, INV_BASE};

/// `live-games-index/` prefix。`/api/v1/games/live` ハンドラはこの prefix に対して
/// R2 list を発行する。
pub const LIVE_KEY_PREFIX: &str = "live-games-index/";

/// 1 対局 1 オブジェクトの live index key を構築する。
///
/// `started_at_ms` が `INV_BASE` を超える場合は `StorageError::Malformed` を返す
/// (write 経路で best-effort 失敗として観測ログに残す)。
pub fn live_games_index_key(started_at_ms: u64, game_id: &str) -> Result<String, StorageError> {
    let validated = validate_key_component(game_id)?;
    if started_at_ms > INV_BASE {
        return Err(StorageError::Malformed(format!(
            "started_at_ms {started_at_ms} exceeds INV_BASE {INV_BASE}"
        )));
    }
    let inv = INV_BASE - started_at_ms;
    Ok(format!("{LIVE_KEY_PREFIX}{inv:014}-{validated}.json"))
}

/// live-games-index に書き込む 1 entry の wire format。
///
/// `started_at_ms` は **常に `play_started_at_ms`** (= `mark_play_started`
/// 観測時刻)。`matched_at_ms` への fallback は意図的に不採用 (live put は
/// `mark_play_started` 経路でしか発火しない契約)。
///
/// `source` は `"kifu"` / `"floodgate"` の 2 値。判定は
/// [`crate::games_index::resolve_index_source`] 共通 helper に集約しており、
/// 本モジュールでは事前に解決済みの値を受け取る。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct LiveGamesIndexEntry<'a> {
    pub game_id: &'a str,
    pub started_at_ms: u64,
    pub black_handle: &'a str,
    pub white_handle: &'a str,
    pub clock: ClockSpec<'a>,
    pub source: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_games_index_key_inv_ms_zero_pads_for_recent_timestamp() {
        // epoch ms (13 桁) でも inv は 14 桁ゼロパディングで揃う。
        let started = 1_777_391_025_209_u64;
        let key = live_games_index_key(started, "lobby-cross-fischer-1777391025209").unwrap();
        // INV_BASE - 1_777_391_025_209 = 98_222_608_974_790 (14 桁)
        assert_eq!(key, "live-games-index/98222608974790-lobby-cross-fischer-1777391025209.json");
    }
}
