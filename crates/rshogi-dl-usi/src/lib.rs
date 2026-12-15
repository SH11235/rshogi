//! DL USI エンジンの局面読み込みと探索上限。

use anyhow::{Result, bail, ensure};
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_core::search::{LimitsType, TimeManagement, TimeOptions};
use rshogi_core::types::{Color, Move, PieceType};
use rshogi_mcts::{ClockBudget, ClockLimits, DistributionClock, History, Limits};
use std::time::Duration;

/// position コマンドを検証し、開始局面からの履歴ごと構築する。
pub fn parse_position(command: &str) -> Result<(Position, History)> {
    let tokens: Vec<_> = command.split_whitespace().collect();
    ensure!(tokens.first() == Some(&"position"), "expected position command");
    let mut pos = Position::new();
    let mut index = match tokens.get(1) {
        Some(&"startpos") => {
            pos.set_hirate();
            2
        }
        Some(&"sfen") => {
            ensure!(tokens.len() >= 6, "incomplete SFEN");
            pos.set_sfen(&tokens[2..6].join(" "))?;
            6
        }
        _ => bail!("expected startpos or sfen"),
    };
    for side in [Color::Black, Color::White] {
        ensure!(pos.pieces(side, PieceType::King).count() == 1, "one king per side is required");
    }
    ensure!(
        pos.attackers_to_c(pos.king_square(!pos.side_to_move()), pos.side_to_move())
            .is_empty(),
        "non-moving side must not be in check"
    );
    let mut history = History::new(&pos);
    if index < tokens.len() {
        ensure!(tokens[index] == "moves", "unexpected position suffix");
        index += 1;
    }
    for text in &tokens[index..] {
        let parsed = Move::from_usi(text).ok_or_else(|| anyhow::anyhow!("invalid move {text}"))?;
        let mv = pos.to_move(parsed).ok_or_else(|| anyhow::anyhow!("invalid move {text}"))?;
        let mut legal = MoveList::new();
        generate_legal_all(&pos, &mut legal);
        ensure!(legal.contains(mv), "illegal move {text}");
        pos.do_move(mv, pos.gives_check(mv));
        history.push(&pos);
    }
    Ok((pos, history))
}

/// 対局時計から各手の予算を決める設定。
#[derive(Debug, Clone, Copy)]
pub struct ClockOptions {
    /// 手数と残り手数を使う配分式を有効にする。
    pub use_move_horizon: bool,
    /// 手数を使う配分式の係数。
    pub timing: TimeOptions,
    /// 追いつけない訪問差による打ち切り。
    pub early_stop: bool,
    /// 合流した読み筋の比較相手を三番手にする。
    pub compare_converging_lines: bool,
    /// 下側信頼限界による着手が残り訪問で変わらなければ打ち切る。
    pub lcb_early_stop: bool,
    /// 根の手の除外に時計の予算からの残り訪問の見積もりを使う。
    pub futile_visits: bool,
    /// 訪問分布の比較による時計の補正。
    pub distribution: DistributionClock,
    /// 僅差での予算延長。
    pub extend: bool,
}

impl Default for ClockOptions {
    fn default() -> Self {
        Self {
            use_move_horizon: false,
            timing: TimeOptions::deep_defaults(),
            early_stop: false,
            compare_converging_lines: false,
            lcb_early_stop: false,
            futile_visits: false,
            distribution: DistributionClock::default(),
            extend: false,
        }
    }
}

/// 対局内での通常予算に対する実時間の平均使用率。
#[derive(Debug, Default, Clone, Copy)]
pub struct TimeUsage {
    samples: u64,
    mean: f64,
}

impl TimeUsage {
    /// 完了した手の予算と実時間を記録する。
    pub fn record(&mut self, allocated: Duration, spent: Duration) {
        if !allocated.is_zero() {
            self.samples = self.samples.saturating_add(1);
            let ratio = spent.as_secs_f64() / allocated.as_secs_f64();
            self.mean += (ratio - self.mean) / self.samples as f64;
        }
    }

    fn adjust(self, time: Duration) -> Duration {
        if self.samples == 0 {
            time
        } else {
            time.div_f64(self.mean.clamp(0.5, 2.0))
        }
    }
}

/// go コマンドで指定された時間と simulation 上限。
#[derive(Debug, Default)]
pub struct Go {
    nodes: Option<u64>,
    movetime: Option<u64>,
    black_time: Option<u64>,
    white_time: Option<u64>,
    black_increment: u64,
    white_increment: u64,
    byoyomi: u64,
    /// infinite では、木が満杯でも stop まで bestmove を返さない。
    pub infinite: bool,
    /// ponderhit まで通常の時計を保留する。
    pub ponder: bool,
}

impl Go {
    /// 対応外の制限を黙って無視せず、明示的に拒否する。
    pub fn parse(command: &str) -> Result<Self> {
        Self::parse_with_ponder(command, false)
    }

    /// USI_Ponder の設定に従って ponder の受理を切り替える。
    pub fn parse_with_ponder(command: &str, ponder: bool) -> Result<Self> {
        let mut tokens = command.split_whitespace();
        ensure!(tokens.next() == Some("go"), "expected go command");
        let mut go = Self::default();
        while let Some(name) = tokens.next() {
            if ponder && name == "ponder" {
                go.ponder = true;
                continue;
            }
            if name == "infinite" {
                go.infinite = true;
                continue;
            }
            ensure!(
                [
                    "nodes", "movetime", "btime", "wtime", "binc", "winc", "byoyomi"
                ]
                .contains(&name),
                "unsupported go parameter {name}"
            );
            let value = tokens
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing {name} value"))?
                .parse::<u64>()?;
            match name {
                "nodes" => go.nodes = Some(value),
                "movetime" => go.movetime = Some(value),
                "btime" => go.black_time = Some(value),
                "wtime" => go.white_time = Some(value),
                "binc" => go.black_increment = value,
                "winc" => go.white_increment = value,
                "byoyomi" => go.byoyomi = value,
                _ => unreachable!(),
            }
        }
        ensure!(
            !go.infinite
                || (go.nodes.is_none()
                    && go.movetime.is_none()
                    && go.black_time.is_none()
                    && go.white_time.is_none()
                    && go.byoyomi == 0),
            "infinite cannot be combined with other limits"
        );
        Ok(go)
    }

    fn side_clock(&self, side: Color) -> (Option<u64>, u64) {
        if side == Color::Black {
            (self.black_time, self.black_increment)
        } else {
            (self.white_time, self.white_increment)
        }
    }

    /// 残り時計の三十分の一と加算を基準に、手元の時計を超えない予算を返す。
    pub fn limits(&self, side: Color, overhead_ms: u64) -> Limits {
        if self.ponder {
            return Limits {
                visits: self.nodes.unwrap_or(u64::MAX),
                time: None,
            };
        }
        let (remaining, increment) = self.side_clock(side);
        let budget = if self.infinite {
            None
        } else if let Some(time) = self.movetime {
            Some(time)
        } else if remaining.is_some() || self.byoyomi > 0 {
            let remaining = remaining.unwrap_or(0);
            Some(
                (remaining / 30)
                    .saturating_add(increment)
                    .saturating_add(self.byoyomi)
                    .min(remaining.saturating_add(self.byoyomi)),
            )
        } else {
            None
        };
        Limits {
            visits: self.nodes.unwrap_or(if self.infinite || budget.is_some() {
                u64::MAX
            } else {
                128
            }),
            time: budget.map(|ms| Duration::from_millis(ms.saturating_sub(overhead_ms))),
        }
    }

    /// 手番の残り時計と現在手数から通常予算と延長可能な上限を求める。
    pub fn clock_limits(
        &self,
        side: Color,
        ply: i32,
        max_ply: i32,
        overhead: u64,
        options: &ClockOptions,
    ) -> ClockLimits {
        self.clock_limits_with_usage(side, ply, max_ply, overhead, options, None)
    }

    /// go で明示的に訪問数を指定したかを返す。
    pub fn has_node_limit(&self) -> bool {
        self.nodes.is_some()
    }

    /// 実績補正の対象は残り持ち時間のある通常の時計探索に限る。
    pub fn tracks_time(&self, side: Color) -> bool {
        !self.ponder
            && !self.infinite
            && self.movetime.is_none()
            && self.nodes.is_none()
            && self.side_clock(side).0.unwrap_or(0) > 0
    }

    /// 同じ対局の時間使用率を通常予算に反映する。
    pub fn clock_limits_with_usage(
        &self,
        side: Color,
        ply: i32,
        max_ply: i32,
        overhead: u64,
        options: &ClockOptions,
        usage: Option<TimeUsage>,
    ) -> ClockLimits {
        let usage = usage.filter(|_| self.tracks_time(side));
        let mut limits = self.limits(side, overhead);
        let Some(fixed_time) = limits.time else {
            return limits.into();
        };
        let distribution_enabled = self.tracks_time(side)
            && (options.distribution.scale_time || options.distribution.min_gain > 0.0);
        if self.nodes.is_some()
            || self.movetime.is_some()
            || !(distribution_enabled
                || usage.is_some()
                || options.use_move_horizon
                || options.early_stop
                || options.lcb_early_stop
                || options.futile_visits
                || options.extend)
        {
            return limits.into();
        }
        let (remaining, increment) = self.side_clock(side);
        let remaining = remaining.unwrap_or(0);
        let deadline =
            Duration::from_millis(remaining.saturating_add(self.byoyomi).saturating_sub(overhead));
        let (minimum, optimum, maximum) = if options.use_move_horizon {
            let mut input = LimitsType::new();
            // コアの符号付き時間演算には手数・SlowMover を掛ける余地が必要。
            let millis = |ms: u64| ms.min((i64::MAX / 4096) as u64) as i64;
            input.time[side] = millis(remaining);
            input.inc[side] = millis(increment);
            input.byoyomi[side] = millis(self.byoyomi);
            let mut manager = TimeManagement::new(Default::default(), Default::default());
            manager.set_options(&options.timing);
            manager.init(&input, side, ply, max_ply);
            let capped = |ms: i64| Duration::from_millis(ms.max(0) as u64).min(deadline);
            (
                capped(manager.minimum()),
                capped(manager.round_up(manager.optimum())),
                capped(manager.maximum()),
            )
        } else {
            (Duration::ZERO, fixed_time, deadline)
        };
        let base_time = optimum.clamp(minimum, maximum);
        let optimum = usage.map_or(optimum, |stats| stats.adjust(optimum)).clamp(minimum, maximum);
        limits.time = Some(optimum);
        let clock = ClockBudget {
            base_time,
            remaining: Duration::from_millis(remaining),
            minimum,
            maximum,
            deadline,
            distribution: if distribution_enabled {
                options.distribution
            } else {
                DistributionClock::default()
            },
            compare_converging_lines: options.compare_converging_lines,
            early_stop: options.early_stop && remaining > 0,
            lcb_early_stop: options.lcb_early_stop && remaining > 0,
            extend: options.extend && remaining > 0 && ply > 20,
        };
        ClockLimits {
            limits,
            clock: Some(clock),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn position_replay_keeps_repetition_history() -> Result<()> {
        let (_, history) = parse_position(
            "position sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1 moves 5i6i 5a6a 6i5i 6a5a 5i6i 5a6a 6i5i 6a5a 5i6i 5a6a 6i5i 6a5a",
        )?;
        assert_eq!(history.outcome(), Some(rshogi_mcts::Outcome::Draw));
        assert!(parse_position("position startpos moves 7g7e").is_err());
        assert!(parse_position("position startpos nonsense").is_err());
        assert!(parse_position("position sfen 9/9/9/9/9/9/9/9/9 b - 1").is_err());
        Ok(())
    }
    #[test]
    fn time_budget_uses_side_clock_and_respects_hard_limit() -> Result<()> {
        let go = Go::parse("go btime 30000 wtime 3000 binc 600 winc 100")?;
        assert_eq!(go.limits(Color::Black, 50).time, Some(Duration::from_millis(1550)));
        assert_eq!(go.limits(Color::White, 50).time, Some(Duration::from_millis(150)));
        let go = Go::parse("go btime 1 wtime 0 binc 600 winc 600")?;
        assert_eq!(go.limits(Color::Black, 50).time, Some(Duration::ZERO));
        assert_eq!(
            Go::parse("go byoyomi 1000")?.limits(Color::Black, 50).time,
            Some(Duration::from_millis(950))
        );
        assert!(Go::parse_with_ponder("go ponder", true)?.ponder);
        assert!(Go::parse("go depth 5").is_err());
        assert!(Go::parse("go nodes").is_err());
        Ok(())
    }

    #[test]
    fn clock_defaults_match_fixed_limits_for_each_go_mode() -> Result<()> {
        for command in [
            "go",
            "go nodes 20",
            "go movetime 10",
            "go infinite",
            "go byoyomi 300",
            "go btime 30000 wtime 9000 binc 100 winc 200",
            "go nodes 3 wtime 0",
        ] {
            let go = Go::parse(command)?;
            for side in [Color::Black, Color::White] {
                let expected = go.limits(side, 50);
                let actual = go.clock_limits(side, 40, 512, 50, &ClockOptions::default());
                assert_eq!(actual.limits.time, expected.time);
                assert_eq!(actual.limits.visits, expected.visits);
                assert!(actual.clock.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn move_horizon_uses_the_side_clock_and_draw_horizon() -> Result<()> {
        let mut opts = ClockOptions {
            use_move_horizon: true,
            ..Default::default()
        };
        opts.timing.round_up_to_full_second = false;
        opts.timing.minimum_thinking_time = 0;
        opts.timing.network_delay = 0;
        opts.timing.network_delay2 = 0;
        let ms = Duration::from_millis;
        for (command, ply, expected) in [
            ("go wtime 60000", 40, 750),
            ("go wtime 60000 winc 100", 40, 957),
            ("go byoyomi 1000", 40, 950),
            ("go wtime 1", 40, 0),
            ("go wtime 500 winc 3000", 40, 450),
            ("go wtime 60000", 512, 59950),
        ] {
            let got = Go::parse(command)?.clock_limits(Color::White, ply, 512, 50, &opts);
            assert_eq!(got.limits.time, Some(ms(expected)), "{command}");
            let clock = got.clock.unwrap();
            assert!(
                clock.minimum <= ms(expected)
                    && ms(expected) <= clock.maximum
                    && clock.maximum <= clock.deadline
            );
        }
        Ok(())
    }

    #[test]
    fn adaptive_clock_requires_saved_time_and_a_late_enough_ply() -> Result<()> {
        let opts = ClockOptions {
            early_stop: true,
            extend: true,
            ..Default::default()
        };
        for (command, ply, early, extend) in [
            ("go btime 30000", 20, true, false),
            ("go btime 30000", 21, true, true),
            ("go btime 30000 byoyomi 1000", 21, true, true),
            ("go byoyomi 1000", 21, false, false),
            ("go nodes 32 btime 30000", 21, false, false),
            ("go movetime 100 btime 30000", 21, false, false),
            ("go infinite", 21, false, false),
        ] {
            let got = Go::parse(command)?.clock_limits(Color::Black, ply, 512, 50, &opts);
            assert_eq!(got.clock.is_some_and(|c| c.early_stop), early);
            assert_eq!(got.clock.is_some_and(|c| c.extend), extend);
        }
        Ok(())
    }
    #[test]
    fn lcb_lead_stop_needs_saved_time_and_futile_visits_build_any_timed_clock() -> Result<()> {
        let lcb = ClockOptions {
            lcb_early_stop: true,
            ..Default::default()
        };
        let futile = ClockOptions {
            futile_visits: true,
            ..Default::default()
        };
        for (command, lcb_stop, timed) in [
            ("go btime 30000", true, true),
            ("go btime 30000 byoyomi 1000", true, true),
            ("go byoyomi 1000", false, true),
            ("go nodes 32 btime 30000", false, false),
            ("go movetime 100 btime 30000", false, false),
            ("go infinite", false, false),
        ] {
            let go = Go::parse(command)?;
            let got = go.clock_limits(Color::Black, 21, 512, 50, &lcb);
            assert_eq!(got.clock.is_some_and(|c| c.lcb_early_stop), lcb_stop, "{command}");
            assert!(!got.clock.is_some_and(|c| c.early_stop));
            let got = go.clock_limits(Color::Black, 21, 512, 50, &futile);
            assert_eq!(got.clock.is_some(), timed, "{command}");
            assert!(!got.clock.is_some_and(|c| c.lcb_early_stop || c.early_stop || c.extend));
        }
        Ok(())
    }

    #[test]
    fn main_time_with_byoyomi_allows_an_early_stop_on_a_forced_reply() -> Result<()> {
        struct Uniform;
        impl rshogi_dl::Evaluator for Uniform {
            fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
                logits.fill(0.0);
                Ok(0.5)
            }
        }
        let (mut pos, mut history) = parse_position("position sfen r8/9/9/9/9/9/2k6/9/K8 b - 21")?;
        let go = Go::parse("go btime 30000 byoyomi 10000")?;
        let opts = ClockOptions {
            early_stop: true,
            ..Default::default()
        };
        let budget = go.clock_limits(Color::Black, 21, 512, 50, &opts);
        let clock = budget.clock.unwrap();
        assert_eq!(clock.minimum, Duration::ZERO);
        assert_eq!(clock.deadline, Duration::from_millis(39950));
        let mut search = rshogi_mcts::Search::new(Default::default())?;
        let result = search.run(
            &mut pos,
            &mut history,
            &mut Uniform,
            budget,
            &std::sync::atomic::AtomicBool::new(false),
        )?;
        assert_eq!(result.visits, 1);
        assert_eq!(result.best_move.to_usi(), "9i8i");
        Ok(())
    }

    #[test]
    fn ponder_defers_all_clock_controls_and_time_history_until_hit() -> Result<()> {
        let mut go = Go::parse_with_ponder("go btime 30000 ponder", true)?;
        let opts = ClockOptions {
            early_stop: true,
            extend: true,
            distribution: DistributionClock {
                scale_time: true,
                min_gain: 1.0,
                interval: 1,
            },
            ..Default::default()
        };
        let mut usage = TimeUsage::default();
        usage.record(Duration::from_secs(1), Duration::from_millis(500));
        let budget =
            |go: &Go| go.clock_limits_with_usage(Color::Black, 21, 512, 0, &opts, Some(usage));
        assert!(!go.tracks_time(Color::Black));
        assert_eq!(budget(&go).limits.visits, u64::MAX);
        assert!(budget(&go).clock.is_none() && budget(&go).limits.time.is_none());
        go.ponder = false;
        assert!(go.tracks_time(Color::Black));
        let clock = budget(&go).clock.unwrap();
        assert!(clock.early_stop && clock.extend && clock.distribution.scale_time);
        assert_eq!(clock.distribution.min_gain, 1.0);
        Ok(())
    }

    #[test]
    fn node_limit_with_a_clock_uses_the_fixed_budget() -> Result<()> {
        let opts = ClockOptions {
            use_move_horizon: true,
            early_stop: true,
            extend: true,
            compare_converging_lines: true,
            distribution: DistributionClock {
                interval: 1,
                scale_time: true,
                min_gain: 1.0,
            },
            ..Default::default()
        };
        let go = Go::parse("go nodes 32 btime 30000 binc 3000 byoyomi 1000")?;
        let mut usage = TimeUsage::default();
        usage.record(Duration::from_secs(2), Duration::from_secs(1));
        let budget = go.clock_limits_with_usage(Color::Black, 21, 512, 50, &opts, Some(usage));
        assert!(budget.clock.is_none());
        assert_eq!(budget.limits.time, Some(Duration::from_millis(4950)));
        assert_eq!(budget.limits.visits, 32);
        Ok(())
    }

    #[test]
    fn usage_corrects_only_game_clock_budgets() -> Result<()> {
        let ms = Duration::from_millis;
        let opts = ClockOptions::default();
        for (spent, expected) in [(500, 2000), (1250, 800)] {
            let mut usage = TimeUsage::default();
            for _ in 0..3 {
                usage.record(ms(1000), ms(spent));
            }
            for (command, expected) in [
                ("go btime 30000", Some(ms(expected))),
                ("go nodes 40 btime 30000", Some(ms(1000))),
                ("go movetime 1100", Some(ms(1100))),
                ("go byoyomi 1100", Some(ms(1100))),
                ("go infinite", None),
            ] {
                let go = Go::parse(command)?;
                let limits =
                    go.clock_limits_with_usage(Color::Black, 1, 512, 0, &opts, Some(usage));
                assert_eq!(limits.limits.time, expected, "{command}");
                if command == "go btime 30000" {
                    assert_eq!(limits.clock.unwrap().base_time, ms(1000));
                }
                assert_eq!(
                    go.clock_limits(Color::Black, 1, 512, 0, &opts).limits.time,
                    go.limits(Color::Black, 0).time
                );
            }
        }
        Ok(())
    }
}
