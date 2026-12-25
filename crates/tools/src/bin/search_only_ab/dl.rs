use anyhow::{Context, Result};
use clap::Args;
use serde::Serialize;
use std::num::NonZeroU64;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Args, Clone)]
pub(super) struct SearchOptions {
    /// エンジンに要求する固定訪問数。
    #[arg(long, conflicts_with = "movetime_ms")]
    nodes: Option<NonZeroU64>,
    /// 固定訪問数の探索で bestmove を待つ上限（ミリ秒）。
    #[arg(long, requires = "nodes", default_value = "300000")]
    nodes_timeout_ms: NonZeroU64,
    /// rshogi-dl-usi の推論回数・行数とキャッシュ・メモリの統計を集計する。
    #[arg(long)]
    pub(super) dl_stats: bool,
}

impl SearchOptions {
    pub(super) fn nodes(&self) -> Option<NonZeroU64> {
        self.nodes
    }
    pub(super) fn timeout_ms(&self) -> Option<NonZeroU64> {
        self.nodes.map(|_| self.nodes_timeout_ms)
    }
    pub(super) fn command(&self, movetime: u64) -> String {
        match self.nodes {
            Some(n) => format!("go nodes {n}"),
            None => format!("go movetime {movetime}"),
        }
    }
    pub(super) fn timeout(&self, movetime: u64) -> Duration {
        Duration::from_millis(
            self.timeout_ms()
                .map_or_else(|| movetime.saturating_mul(2) + 5000, NonZeroU64::get),
        )
    }
    fn is_engine_error(&self, line: &str) -> bool {
        (self.nodes.is_some() || self.dl_stats) && line.starts_with("info string Error:")
    }

    pub(super) fn wait_for_ready(
        &self,
        output: &Receiver<String>,
        label: &str,
        timeout: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match output.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) if self.is_engine_error(&line) => anyhow::bail!("{label}: {line}"),
                Ok(line) if line.starts_with("readyok") => return Ok(()),
                Ok(_) => continue,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("{label}: engine disconnected while waiting for readyok")
                }
            }
        }
        anyhow::bail!("{label}: timeout waiting for readyok")
    }

    pub(super) fn receive_bestmove(
        &self,
        output: &Receiver<String>,
        movetime: u64,
        label: &str,
        position: &str,
        verbose: bool,
        mut update_info: impl FnMut(&str),
    ) -> Result<(String, Result<Option<Totals>>)> {
        let start = Instant::now();
        let timeout = self.timeout(movetime);
        let mut diagnostics = Diagnostics::default();
        let mut stats_error = None;
        let mut engine_error = None;
        while start.elapsed() < timeout {
            let line = match output.recv_timeout(POLL_INTERVAL) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(engine_error.unwrap_or_else(|| {
                        anyhow::anyhow!("{label}: engine output channel disconnected")
                    }));
                }
            };
            if verbose {
                eprintln!("[{label}] {line}");
            }
            if line.starts_with("info ") {
                update_info(&line);
                if self.is_engine_error(&line) {
                    engine_error.get_or_insert_with(|| anyhow::anyhow!("{position}: {line}"));
                } else if self.dl_stats && stats_error.is_none() {
                    stats_error = diagnostics
                        .read(&line)
                        .with_context(|| format!("{position}: {line}"))
                        .err();
                }
            } else if let Some(mv) = line.strip_prefix("bestmove ") {
                let stats = match engine_error.or(stats_error) {
                    Some(error) => Err(error),
                    None if self.dl_stats => diagnostics.finish().map(Some),
                    None => Ok(None),
                };
                return Ok((mv.split_whitespace().next().unwrap_or("none").to_owned(), stats));
            }
        }
        Err(engine_error.unwrap_or_else(|| {
            anyhow::anyhow!("{label}: timed out waiting for bestmove for position {position}")
        }))
    }
}

#[derive(Debug, Default)]
pub(super) struct Diagnostics {
    calls: Option<u64>,
    hits: Option<u64>,
    positions: Option<u64>,
    full: Option<bool>,
}

impl Diagnostics {
    pub(super) fn read(&mut self, line: &str) -> Result<()> {
        let Some(fields) = line.strip_prefix("info string ") else {
            return Ok(());
        };
        let mut fields = fields.split_whitespace();
        while let (Some(key), Some(value)) = (fields.next(), fields.next()) {
            match key {
                "nn_calls" => self.calls = Some(value.parse().context("nn_calls")?),
                "cache_hits" => self.hits = Some(value.parse().context("cache_hits")?),
                "nn_positions" => self.positions = Some(value.parse().context("nn_positions")?),
                "memory_full" => self.full = Some(value.parse().context("memory_full")?),
                _ => {}
            }
        }
        Ok(())
    }
    pub(super) fn finish(self) -> Result<Totals> {
        let nn_calls = self.calls.context("missing nn_calls")?;
        Ok(Totals::new(
            nn_calls,
            self.positions.unwrap_or(nn_calls),
            self.hits.context("missing cache_hits")?,
            u64::from(self.full.context("missing memory_full")?),
        ))
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub(super) struct Totals {
    nn_calls: u64,
    nn_positions: u64,
    cache_hits: u64,
    memory_full_runs: u64,
    mean_batch: Option<f64>,
}

impl Totals {
    fn new(nn_calls: u64, nn_positions: u64, cache_hits: u64, memory_full_runs: u64) -> Self {
        Self {
            nn_calls,
            nn_positions,
            cache_hits,
            memory_full_runs,
            mean_batch: (nn_calls > 0).then_some(nn_positions as f64 / nn_calls as f64),
        }
    }
    pub(super) fn sum<'a>(mut samples: impl Iterator<Item = &'a Self>) -> Option<Self> {
        let first = samples.next()?.clone();
        Some(samples.fold(first, |a, b| {
            Self::new(
                a.nn_calls + b.nn_calls,
                a.nn_positions + b.nn_positions,
                a.cache_hits + b.cache_hits,
                a.memory_full_runs + b.memory_full_runs,
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        options: SearchOptions,
        #[arg(long, default_value = "10000")]
        movetime_ms: u64,
    }

    #[test]
    fn time_and_visit_commands() {
        let args = Cli::parse_from(["bench"]);
        assert_eq!(args.options.command(args.movetime_ms), "go movetime 10000");
        assert_eq!(args.options.timeout(args.movetime_ms), Duration::from_secs(25));
        assert!(!args.options.dl_stats);
        let args = Cli::parse_from(["bench", "--nodes", "4000"]);
        assert_eq!(args.options.command(args.movetime_ms), "go nodes 4000");
        assert!(Cli::try_parse_from(["bench", "--nodes", "0"]).is_err());
        assert!(Cli::try_parse_from(["bench", "--nodes", "1", "--movetime-ms", "1"]).is_err());
    }

    #[test]
    fn initialization_error_before_readyok() -> Result<()> {
        let error = "info string Error: invalid DNN_Batch_Size";
        for (args, fails) in [
            (&["--nodes", "4"][..], true),
            (&["--dl-stats"][..], true),
            (&[][..], false),
        ] {
            let cli = Cli::parse_from(std::iter::once("bench").chain(args.iter().copied()));
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(error.to_owned())?;
            tx.send("readyok".to_owned())?;
            let result = cli.options.wait_for_ready(&rx, "candidate", Duration::from_secs(1));
            if fails {
                assert_eq!(result.unwrap_err().to_string(), format!("candidate: {error}"));
            } else {
                result?;
            }
        }
        Ok(())
    }

    #[test]
    fn search_errors_are_reported_after_bestmove() -> Result<()> {
        for (args, first, fails) in [
            (vec!["--nodes", "4"], "info string Error: illegal move", true),
            (vec!["--dl-stats"], "info string Error: illegal move", true),
            (vec!["--dl-stats"], "info string nn_calls invalid", true),
            (vec![], "info string Error: illegal move", false),
        ] {
            let cli = Cli::parse_from(std::iter::once("bench").chain(args));
            let (tx, rx) = std::sync::mpsc::channel();
            for line in [
                first,
                "info string nn_calls 3 cache_hits 1 memory_full false",
                "bestmove 7g7f",
                "after",
            ] {
                tx.send(line.to_owned())?;
            }
            let (mv, stats) =
                cli.options
                    .receive_bestmove(&rx, 100, "engine", "test position", false, |_| {})?;
            assert_eq!(mv, "7g7f");
            assert_eq!(rx.try_recv()?, "after");
            if fails {
                assert_eq!(stats.unwrap_err().to_string(), format!("test position: {first}"));
            } else {
                assert!(stats?.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn scalar_and_batched_diagnostics() -> Result<()> {
        let mut diag = Diagnostics::default();
        assert!(Diagnostics::default().finish().is_err());
        diag.read("info string evaluations 4 memory_full false outcome Unknown")?;
        diag.read("info string nn_calls 3 cache_hits 1 cache_bytes 160")?;
        let scalar = diag.finish()?;
        let mut diag = Diagnostics::default();
        diag.read("info string evaluations 8 memory_full true outcome Unknown")?;
        diag.read("info string nn_calls 2 cache_hits 2 cache_bytes 160")?;
        diag.read("info string nn_positions 6 nn_batch_limit 4 nn_batch_mean 3.000")?;
        let batched = diag.finish()?;
        let total = Totals::sum([&scalar, &batched].into_iter()).unwrap();
        assert_eq!(
            (total.nn_positions, total.cache_hits, total.memory_full_runs, total.mean_batch),
            (9, 3, 1, Some(1.8))
        );
        Ok(())
    }
}
