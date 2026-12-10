//! PSV のラベル形式と評価値の選択。

use anyhow::{Result, ensure};
use clap::ValueEnum;
use serde::Serialize;

use crate::packed_sfen::PackedSfenValue;

/// PSV の入力形式と使用する評価値。
#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScoreLabel {
    Single,
    DualBase,
    DualDl,
    DualGated,
}

impl ScoreLabel {
    /// 実着手の欄に DL 評価値を収録する dual-label 形式かを返す。
    pub fn is_dual(self) -> bool {
        !matches!(self, Self::Single)
    }

    /// ラベル形式に従って評価値を取り出す。
    pub fn score(self, row: PackedSfenValue) -> Result<i16> {
        if !self.is_dual() {
            return Ok(row.score);
        }
        ensure!(row.padding & !1 == 0, "dual-label の予約ビットが非ゼロ");
        Ok(match self {
            Self::Single | Self::DualBase => row.score,
            Self::DualGated if row.padding == 1 => row.score,
            Self::DualDl | Self::DualGated => row.move16 as i16,
        })
    }
}
