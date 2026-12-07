use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 手番開始と、停止時の結果反映を調べるための単調時計の記録。
#[derive(Default)]
pub struct TurnStart {
    inference: rshogi_dl::FirstInference,
    pub(super) preparing: OnceLock<Instant>,
    pub(super) root: OnceLock<(Instant, Duration, u64)>,
    first_leaf: OnceLock<Instant>,
    last_apply: Mutex<Option<Instant>>,
}

impl TurnStart {
    /// 履歴照合と根の準備を始めた時刻。
    pub fn preparing(&self) -> Option<Instant> {
        self.preparing.get().copied()
    }

    /// 根が確定した時刻、共有木の根の付け替えと旧根の受け渡しにかかった時間、引き継いだ訪問数。
    pub fn root(&self) -> Option<(Instant, Duration, u64)> {
        self.root.get().copied()
    }

    /// 最初の葉の選択を始めた時刻。
    pub fn first_leaf(&self) -> Option<Instant> {
        self.first_leaf.get().copied()
    }

    /// 探索中に回収した推論時刻。
    pub fn inference(&self) -> &rshogi_dl::FirstInference {
        &self.inference
    }

    /// 探索結果を木へ反映した最後の時刻。
    pub fn last_apply(&self) -> Option<Instant> {
        *self.last_apply.lock().expect("turn start")
    }

    pub(super) fn selecting(&self) {
        self.first_leaf.get_or_init(Instant::now);
    }

    pub(super) fn applied(&self) {
        let applied = Instant::now();
        let mut last = self.last_apply.lock().expect("turn start");
        *last = (*last).max(Some(applied));
    }
}
