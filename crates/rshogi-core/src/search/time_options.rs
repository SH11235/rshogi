//! 時間管理オプション
use super::TimePoint;

/// 時間管理に関するオプション（USI setoption相当）
#[derive(Clone, Copy, Debug)]
pub struct TimeOptions {
    pub network_delay: TimePoint,
    pub network_delay2: TimePoint,
    pub minimum_thinking_time: TimePoint,
    pub slow_mover: i32,
    pub usi_ponder: bool,
    pub stochastic_ponder: bool,
    /// 1 手の思考時間を秒境界に切り上げる。
    ///
    /// false にすると秒境界への切り上げ、MinimumThinkingTime の 1 秒の下限、
    /// 残り時間の見積もりから 1 手 1 秒を引く項を外し、消費時間が時計に比例するようにする。
    pub round_up_to_full_second: bool,
    /// 0 以外なら、探索した局面数をこの値で割ったものを経過ミリ秒として時間管理を行う
    /// (1 ms = `nodes_per_ms` 局面)。0 なら壁時計で測る。
    pub nodes_per_ms: u64,
    /// 0 以外なら、補助スレッドも含めて目安時間に達したスレッドがこの百分率以上になったときに止める。
    /// 0 なら main スレッドだけで判定する。
    pub soft_stop_vote_pct: u32,
}

// 深い探索(GPU/ネットワーク待ちが長い環境)用プリセット。
// Cargo feature "deep" で有効化すると default() の遅延マージンが 400/1400ms になる。
#[cfg(feature = "deep")]
const DEFAULT_NETWORK_DELAY: TimePoint = 400;
#[cfg(feature = "deep")]
const DEFAULT_NETWORK_DELAY2: TimePoint = 1400;

#[cfg(not(feature = "deep"))]
const DEFAULT_NETWORK_DELAY: TimePoint = 120;
#[cfg(not(feature = "deep"))]
const DEFAULT_NETWORK_DELAY2: TimePoint = 1120;

impl Default for TimeOptions {
    fn default() -> Self {
        Self {
            network_delay: DEFAULT_NETWORK_DELAY,
            network_delay2: DEFAULT_NETWORK_DELAY2,
            minimum_thinking_time: 2000,
            slow_mover: 100,
            usi_ponder: false,
            stochastic_ponder: false,
            round_up_to_full_second: true,
            nodes_per_ms: 0,
            soft_stop_vote_pct: 0,
        }
    }
}

impl TimeOptions {
    /// Deep版のデフォルトを取得
    pub fn deep_defaults() -> Self {
        Self {
            network_delay: 400,
            network_delay2: 1400,
            minimum_thinking_time: 2000,
            slow_mover: 100,
            usi_ponder: false,
            stochastic_ponder: false,
            round_up_to_full_second: true,
            nodes_per_ms: 0,
            soft_stop_vote_pct: 0,
        }
    }
}
