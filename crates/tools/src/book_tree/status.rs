//! serve の進みと、後続の段で増える局面を含む残り時間の推定。

use super::{
    journal::Record,
    targets::{CHECKPOINT, Checkpoint, Line, QUEUE, STATUS_FILE, StatusFile, TargetStatus},
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

const CHUNK: usize = 64 * 1024;
const MAX_LINE: usize = 8 * 1024 * 1024;
const SAMPLES: usize = 400;

#[derive(Args, Debug)]
pub(super) struct StatusArgs {
    /// serve の状態 dir (繰り返し可)
    #[arg(long, required = true)]
    state: Vec<PathBuf>,
    /// state と同じ順序の台帳 (指定する場合は同数)
    #[arg(long)]
    journal: Vec<PathBuf>,
    #[arg(long)]
    json: bool,
    /// progress.json がこの時間より古い台を合計から除外する
    #[arg(long, default_value_t = 2.0)]
    stale_hours: f64,
}

#[derive(Deserialize)]
struct Progress {
    workers: Vec<Worker>,
}

#[derive(Deserialize)]
struct Worker {
    key: Option<String>,
}

struct Snapshot {
    status: StatusFile,
    depths: BTreeMap<(String, String, u32), (usize, usize, usize)>,
    notice: Option<String>,
    progress: Progress,
    stale: bool,
    rate: Option<f64>,
    nps_per_engine: Option<f64>,
}

#[derive(Default, Serialize, Debug)]
struct Row {
    kind: String,
    state: Option<String>,
    status: String,
    reason: Option<String>,
    workers_busy: usize,
    workers_total: usize,
    trees_running: usize,
    trees_waiting: usize,
    trees_done: usize,
    not_ready: usize,
    trees_held: usize,
    positions_read: usize,
    positions_required: usize,
    remaining_visible: usize,
    remaining_mean: f64,
    remaining_p80: f64,
    positions_per_hour: Option<f64>,
    nps_per_engine: Option<f64>,
    nps_total: Option<f64>,
    hours_until_idle_mean: Option<f64>,
    hours_until_idle_p80: Option<f64>,
    depth_histogram: BTreeMap<String, usize>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_reader(BufReader::new(
        File::open(path).with_context(|| format!("開けません: {}", path.display()))?,
    ))
    .with_context(|| format!("JSON を読めません: {}", path.display()))
}

fn snapshot(
    state: &Path,
    journal: Option<&Path>,
    stale_hours: f64,
    now: SystemTime,
) -> Result<Snapshot> {
    let status: StatusFile = read_json(&state.join(STATUS_FILE))?;
    let (depths, notice) = match Checkpoint::load(&state.join(CHECKPOINT))
        .and_then(|checkpoint| checkpoint.context("accepted.json がありません"))
    {
        Ok(checkpoint) => (
            checkpoint
                .targets
                .into_iter()
                .map(|t| {
                    (
                        (t.id, t.own, t.generation),
                        (t.definition.depth, t.definition.extend, t.definition.settle_rounds),
                    )
                })
                .collect(),
            None,
        ),
        Err(error) => {
            let reason = format!("accepted.json を使えません: {error:#}");
            let fallback = queue_depths(&state.join(QUEUE));
            let (fallback, reason) = match fallback {
                Ok(depths) => (depths, reason),
                Err(error) => (BTreeMap::new(), format!("{reason}; {error:#}")),
            };
            let depths = status
                .targets
                .iter()
                .filter_map(|t| fallback.get(&t.id).map(|&depth| (tree_key(t), depth)))
                .collect();
            (
                depths,
                Some(format!("{reason}; depth は targets.jsonl の近似値 (取得できない木は不明)")),
            )
        }
    };
    let progress_path = state.join("progress.json");
    let progress: Progress = read_json(&progress_path)?;
    let age = now
        .duration_since(
            std::fs::metadata(&progress_path)
                .and_then(|metadata| metadata.modified())
                .with_context(|| format!("更新時刻を読めません: {}", progress_path.display()))?,
        )
        .unwrap_or_default();
    let rate = journal
        .map(|path| journal_rate(path, progress.workers.len()))
        .transpose()?
        .unwrap_or_default();
    Ok(Snapshot {
        status,
        depths,
        notice,
        progress,
        stale: age.as_secs_f64() > stale_hours * 3600.0,
        rate: rate.positions_per_hour,
        nps_per_engine: rate.nps_per_engine,
    })
}

fn tree_key(tree: &TargetStatus) -> (String, String, u32) {
    (tree.id.clone(), tree.own.clone(), tree.generation)
}

fn queue_depths(path: &Path) -> Result<BTreeMap<String, (usize, usize, usize)>> {
    let file = File::open(path).with_context(|| format!("開けません: {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    let mut depths = BTreeMap::new();
    loop {
        bytes.clear();
        let size = Read::take(&mut reader, (MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .with_context(|| format!("読めません: {}", path.display()))?;
        if size > MAX_LINE {
            if !bytes.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
            continue;
        }
        if size == 0 || !bytes.ends_with(b"\n") {
            break;
        }
        if let Ok(line) = serde_json::from_slice::<Line>(&bytes)
            && line.check().is_ok()
        {
            depths.entry(line.id).or_insert((
                line.depth,
                line.opts.extend.unwrap_or(0),
                line.opts.settle_rounds.unwrap_or(0),
            ));
        }
    }
    Ok(depths)
}

#[derive(Default, Debug, PartialEq)]
struct JournalRates {
    positions_per_hour: Option<f64>,
    nps_per_engine: Option<f64>,
}

fn journal_rate(path: &Path, workers: usize) -> Result<JournalRates> {
    let mut file = File::open(path).with_context(|| format!("開けません: {}", path.display()))?;
    tail_rate(&mut file, workers)
}

fn tail_rate<R: Read + Seek>(file: &mut R, workers: usize) -> Result<JournalRates> {
    let mut position = file.seek(SeekFrom::End(0))?;
    let mut suffix = Vec::new();
    let mut count = 0;
    let mut seconds = 0.0;
    let mut nps = Vec::with_capacity(SAMPLES);
    while position > 0 {
        let size = position.min(CHUNK as u64) as usize;
        position -= size as u64;
        file.seek(SeekFrom::Start(position))?;
        let mut buffer = vec![0; size];
        file.read_exact(&mut buffer)?;
        buffer.extend_from_slice(&suffix);
        let mut end = buffer.len();
        for start in (0..buffer.len()).rev().filter(|&i| buffer[i] == b'\n') {
            let line = &buffer[start + 1..end];
            if add_duration(line, &mut count, &mut seconds, &mut nps)? && count == SAMPLES {
                return Ok(rate(workers, count, seconds, nps));
            }
            end = start;
        }
        ensure!(end <= MAX_LINE, "台帳の行が上限 {MAX_LINE} bytes を超えています");
        suffix = buffer[..end].to_vec();
    }
    add_duration(&suffix, &mut count, &mut seconds, &mut nps)?;
    Ok(rate(workers, count, seconds, nps))
}

fn add_duration(
    line: &[u8],
    count: &mut usize,
    seconds: &mut f64,
    nps: &mut Vec<f64>,
) -> Result<bool> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(false);
    }
    ensure!(line.len() <= MAX_LINE, "台帳の行が上限 {MAX_LINE} bytes を超えています");
    let Ok(record) = serde_json::from_slice::<Record>(line) else {
        return Ok(false);
    };
    if record.provenance == "engine"
        && !record.reading.is_shallow()
        && record.reading.sec.is_finite()
        && record.reading.sec >= 0.0
    {
        *count += 1;
        *seconds += record.reading.sec;
        if let Some(nodes) = record.reading.nodes
            && record.reading.sec > 0.0
        {
            let sample = nodes as f64 / record.reading.sec;
            if sample.is_finite() {
                nps.push(sample);
            }
        }
        return Ok(true);
    }
    Ok(false)
}

fn rate(workers: usize, count: usize, seconds: f64, mut nps: Vec<f64>) -> JournalRates {
    nps.sort_unstable_by(f64::total_cmp);
    let nps_per_engine = (!nps.is_empty()).then(|| {
        let middle = nps.len() / 2;
        if nps.len().is_multiple_of(2) {
            nps[middle - 1] / 2.0 + nps[middle] / 2.0
        } else {
            nps[middle]
        }
    });
    JournalRates {
        positions_per_hour: (count > 0 && seconds > 0.0)
            .then_some(workers as f64 * 3600.0 * count as f64 / seconds),
        nps_per_engine,
    }
}

#[derive(Default)]
struct Samples {
    reads: Vec<usize>,
    suffix_sums: Vec<f64>,
}

impl Samples {
    fn prepare(&mut self) {
        self.reads.sort_unstable();
        self.suffix_sums = vec![0.0; self.reads.len() + 1];
        for i in (0..self.reads.len()).rev() {
            self.suffix_sums[i] = self.suffix_sums[i + 1] + self.reads[i] as f64;
        }
    }

    fn estimate(&self, required: usize) -> Option<(f64, f64)> {
        let first = self.reads.partition_point(|&read| read < required);
        let count = self.reads.len() - first;
        (count >= 10).then(|| {
            (self.suffix_sums[first] / count as f64, self.reads[first + count * 4 / 5] as f64)
        })
    }
}

type Pool = BTreeMap<((usize, usize, usize), Option<bool>), Samples>;

fn pool(snapshots: &[Result<Snapshot>]) -> Pool {
    let mut pool = Pool::new();
    let mut unique = BTreeMap::new();
    for snapshot in snapshots.iter().filter_map(|s| s.as_ref().ok()) {
        for tree in &snapshot.status.targets {
            if tree.state == "DONE" {
                let depth = snapshot.depths.get(&tree_key(tree)).copied();
                let sample = unique.entry((&tree.id, &tree.own)).or_insert((tree, depth));
                if tree.read > sample.0.read {
                    *sample = (tree, depth);
                }
            }
        }
    }
    for (tree, depth) in unique.into_values() {
        let Some(depth) = depth else { continue };
        for generation in [Some(tree.generation >= 2), None] {
            pool.entry((depth, generation)).or_default().reads.push(tree.read);
        }
    }
    for samples in pool.values_mut() {
        samples.prepare();
    }
    pool
}

fn estimate(tree: &TargetStatus, depth: Option<(usize, usize, usize)>, pool: &Pool) -> (f64, f64) {
    let expected = depth.and_then(|depth| {
        [Some(tree.generation >= 2), None].into_iter().find_map(|generation| {
            pool.get(&(depth, generation))
                .and_then(|samples| samples.estimate(tree.required))
        })
    });
    let (mean, p80) = expected.unwrap_or((tree.required as f64, tree.required as f64));
    let remaining =
        |expected: f64| (expected.max(tree.required as f64) - tree.read as f64).max(0.0);
    (remaining(mean), remaining(p80))
}

fn row(path: &Path, snapshot: &Result<Snapshot>, pool: &Pool) -> Row {
    let mut row = Row {
        kind: "state".into(),
        state: Some(path.display().to_string()),
        status: "unreadable".into(),
        ..Row::default()
    };
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            row.reason = Some(format!("{error:#}"));
            return row;
        }
    };
    row.status = if snapshot.stale { "stale" } else { "ok" }.into();
    row.reason = snapshot.notice.clone();
    row.workers_total = snapshot.progress.workers.len();
    row.workers_busy = snapshot.progress.workers.iter().filter(|w| w.key.is_some()).count();
    row.positions_per_hour = snapshot.rate;
    row.nps_per_engine = snapshot.nps_per_engine;
    row.nps_total = snapshot.nps_per_engine.map(|nps| nps * row.workers_total as f64);
    for tree in &snapshot.status.targets {
        match tree.state.as_str() {
            "RUNNING" => row.trees_running += 1,
            "QUEUED" => row.trees_waiting += 1,
            "NOT_READY" => row.not_ready += 1,
            "DONE" => row.trees_done += 1,
            "HELD" => row.trees_held += 1,
            _ => (),
        }
        if !matches!(tree.state.as_str(), "RUNNING" | "QUEUED") {
            continue;
        }
        row.positions_read += tree.read;
        row.positions_required += tree.required;
        row.remaining_visible += tree.required.saturating_sub(tree.read);
        let depth = snapshot.depths.get(&tree_key(tree)).copied();
        *row.depth_histogram
            .entry(depth.map_or_else(
                || "不明".into(),
                |(depth, extend, settle)| {
                    if settle > 0 {
                        format!("{depth}+{extend}/settle={settle}")
                    } else if extend == 0 {
                        depth.to_string()
                    } else {
                        format!("{depth}+{extend}")
                    }
                },
            ))
            .or_default() += 1;
        let (mean, p80) = estimate(tree, depth, pool);
        row.remaining_mean += mean;
        row.remaining_p80 += p80;
    }
    set_hours(&mut row);
    row
}

fn set_hours(row: &mut Row) {
    let rate = row.positions_per_hour.filter(|r| *r > 0.0);
    row.hours_until_idle_mean = rate.map(|r| row.remaining_mean / r);
    row.hours_until_idle_p80 = rate.map(|r| row.remaining_p80 / r);
}

fn total(rows: &[Row]) -> Row {
    let mut total = Row {
        kind: "total".into(),
        status: "empty".into(),
        ..Row::default()
    };
    let mut complete_rate = true;
    let mut sum_rate = 0.0;
    let mut complete_nps = true;
    let mut sum_nps = 0.0;
    for row in rows.iter().filter(|r| r.status == "ok") {
        total.status = "ok".into();
        total.not_ready += row.not_ready;
        total.workers_busy += row.workers_busy;
        total.workers_total += row.workers_total;
        total.trees_running += row.trees_running;
        total.trees_waiting += row.trees_waiting;
        total.trees_done += row.trees_done;
        total.trees_held += row.trees_held;
        total.positions_read += row.positions_read;
        total.positions_required += row.positions_required;
        total.remaining_visible += row.remaining_visible;
        total.remaining_mean += row.remaining_mean;
        total.remaining_p80 += row.remaining_p80;
        for (depth, count) in &row.depth_histogram {
            *total.depth_histogram.entry(depth.clone()).or_default() += count;
        }
        if let Some(nps) = row.nps_total {
            sum_nps += nps;
        } else {
            complete_nps = false;
        }
        if let Some(rate) = row.positions_per_hour {
            sum_rate += rate;
        } else {
            complete_rate = false;
        }
    }
    total.positions_per_hour =
        (complete_rate && rows.iter().any(|r| r.status == "ok")).then_some(sum_rate);
    total.nps_total = (complete_nps && total.status == "ok").then_some(sum_nps);
    total.nps_per_engine = total
        .nps_total
        .filter(|_| total.workers_total > 0)
        .map(|nps| nps / total.workers_total as f64);
    set_hours(&mut total);
    total
}

fn render(rows: &[Row], json: bool, mut out: impl Write) -> Result<()> {
    if !json {
        writeln!(
            out,
            "| 台 (state) | 状態 | engine 稼働/全 | 木 読み中/待ち/終わった (うち読めずに終わった)/保留 | 局面 読んだ/必要 | 残り 見えている分 | 残り 伸びを見込む 平均/80%点 | 1 時間に読む局面 | 1 engine の NPS | 合計 NPS | 手が空くまで 平均/80%点 (時間) | 深さ×木の数 |"
        )?;
        writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|")?;
    }
    let number = |n: Option<f64>| n.map_or_else(|| "-".into(), |v| format!("{v:.1}"));
    let nps = |n: Option<f64>| n.map_or_else(|| "-".into(), |v| format!("{:.2}M", v / 1e6));
    let escape = |s: &str| s.replace('|', "\\|").replace(['\n', '\r'], " ");
    for row in rows {
        if json {
            serde_json::to_writer(&mut out, row)?;
            writeln!(out)?;
            continue;
        }
        let status = row
            .reason
            .as_ref()
            .map_or_else(|| row.status.clone(), |reason| format!("{}: {reason}", row.status));
        let histogram = row
            .depth_histogram
            .iter()
            .map(|(d, n)| format!("{d}×{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "| {} | {} | {}/{} | {}/{}/{} (うち読めず {})/{} | {}/{} | {} | {:.0}/{:.0} | {} | {} | {} | {}/{} | {} |",
            escape(row.state.as_deref().unwrap_or("合計")),
            escape(&status),
            row.workers_busy,
            row.workers_total,
            row.trees_running,
            row.trees_waiting,
            row.trees_done + row.not_ready,
            row.not_ready,
            row.trees_held,
            row.positions_read,
            row.positions_required,
            row.remaining_visible,
            row.remaining_mean,
            row.remaining_p80,
            row.positions_per_hour.map_or_else(|| "-".into(), |v| format!("{v:.0}")),
            nps(row.nps_per_engine),
            nps(row.nps_total),
            number(row.hours_until_idle_mean),
            number(row.hours_until_idle_p80),
            histogram
        )?;
    }
    Ok(())
}

pub(super) fn run(args: StatusArgs) -> Result<()> {
    ensure!(
        args.journal.is_empty() || args.journal.len() == args.state.len(),
        "--journal は --state と同数を同じ順序で指定してください"
    );
    ensure!(
        args.stale_hours.is_finite() && args.stale_hours >= 0.0,
        "--stale-hours は有限の非負数が必要です"
    );
    let now = SystemTime::now();
    let snapshots: Vec<_> = args
        .state
        .iter()
        .enumerate()
        .map(|(i, state)| {
            snapshot(state, args.journal.get(i).map(PathBuf::as_path), args.stale_hours, now)
        })
        .collect();
    let pool = pool(&snapshots);
    let mut rows: Vec<_> = args
        .state
        .iter()
        .zip(&snapshots)
        .map(|(path, snapshot)| row(path, snapshot, &pool))
        .collect();
    rows.push(total(&rows));
    render(&rows, args.json, std::io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;
    use std::time::Duration;

    fn target(
        id: &str,
        state: &str,
        generation: u32,
        read: usize,
        required: usize,
    ) -> TargetStatus {
        TargetStatus {
            id: id.into(),
            own: "b".into(),
            generation,
            priority: 100,
            hold: state == "HELD",
            state: state.into(),
            ready: state == "DONE",
            read,
            required,
            out: "out".into(),
        }
    }

    fn fixture(path: &Path, targets: Vec<TargetStatus>, depth: usize) {
        std::fs::create_dir_all(path).unwrap();
        let lines = targets
            .iter()
            .map(|tree| {
                json!({"id": tree.id, "root": "startpos", "own": "b", "depth": depth}).to_string()
                    + "\n"
            })
            .collect::<String>();
        std::fs::write(path.join(QUEUE), lines).unwrap();
        let status = json!({"run_id":"test", "processed_bytes":0, "processed_sha256":"", "all_ended":false,
            "queue_error":null, "targets":targets, "rejected":[]});
        std::fs::write(path.join(STATUS_FILE), status.to_string()).unwrap();
        std::fs::write(path.join("progress.json"), r#"{"workers":[{"key":"busy"},{"key":null}]}"#)
            .unwrap();
    }

    fn sample_pool(buckets: Vec<((usize, bool), Vec<usize>)>) -> Pool {
        let mut pool = Pool::new();
        for ((depth, generation), reads) in buckets {
            pool.entry(((depth, 0, 0), None)).or_default().reads.extend(&reads);
            pool.entry(((depth, 0, 0), Some(generation))).or_default().reads.extend(reads);
        }
        for samples in pool.values_mut() {
            samples.prepare();
        }
        pool
    }

    #[test]
    fn growth_bucket_depth_generation_threshold_and_fallbacks() {
        let tree = target("active", "RUNNING", 2, 30, 50);
        let pool = sample_pool(vec![
            ((3, true), (100..110).collect()),
            ((3, false), vec![500; 10]),
            ((4, true), vec![900; 20]),
        ]);
        assert_eq!(estimate(&tree, Some((3, 0, 0)), &pool), (74.5, 78.0));
        let pool = sample_pool(vec![((3, true), vec![60; 5]), ((3, false), vec![100; 5])]);
        assert_eq!(estimate(&tree, Some((3, 0, 0)), &pool), (50.0, 70.0));
        let pool = sample_pool(vec![((3, true), vec![49; 20]), ((3, false), vec![100; 9])]);
        assert_eq!(estimate(&tree, Some((3, 0, 0)), &pool), (20.0, 20.0));
        assert_eq!(estimate(&tree, None, &pool), (20.0, 20.0));
        assert_eq!(estimate(&tree, Some((3, 0, 1)), &pool), (20.0, 20.0));
        assert_eq!(estimate(&target("a", "RUNNING", 1, 60, 50), None, &pool), (0.0, 0.0));
    }

    #[test]
    fn pooled_states_counts_unknown_depth_and_stale_total() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let mut targets = vec![
            target("active", "RUNNING", 2, 10, 20),
            target("wait", "QUEUED", 1, 0, 5),
            target("ended", "NOT_READY", 1, 200, 500),
            target("held", "HELD", 1, 0, 0),
        ];
        targets.extend((0..5).map(|i| target(&format!("done{i}"), "DONE", 2, 100, 100)));
        fixture(&a, targets, 3);
        fixture(
            &b,
            (5..10).map(|i| target(&format!("done{i}"), "DONE", 2, 100, 100)).collect(),
            3,
        );
        let now = SystemTime::now();
        let mut snapshots = vec![snapshot(&a, None, 2.0, now), snapshot(&b, None, 2.0, now)];
        let samples = pool(&snapshots);
        let first = snapshots[0].as_mut().unwrap();
        first.depths.remove(&("wait".into(), "b".into(), 1));
        first.rate = Some(100.0);
        let a_row = row(&a, &snapshots[0], &samples);
        assert_eq!((a_row.workers_busy, a_row.workers_total), (1, 2));
        assert_eq!(
            (a_row.trees_running, a_row.trees_waiting, a_row.trees_done, a_row.trees_held),
            (1, 1, 5, 1)
        );
        assert_eq!(
            (a_row.positions_read, a_row.positions_required, a_row.remaining_visible),
            (10, 25, 15)
        );
        assert_eq!(a_row.not_ready, 1);
        assert_eq!(a_row.remaining_mean, 95.0);
        assert_eq!(a_row.remaining_p80, 95.0);
        assert_eq!(a_row.hours_until_idle_mean, Some(0.95));
        assert_eq!(a_row.depth_histogram.values().sum::<usize>(), 2);
        assert_eq!(a_row.depth_histogram["不明"], 1);
        let stale = snapshot(&a, None, 2.0, now + Duration::from_secs(3 * 3600));
        let stale_row = row(&a, &stale, &samples);
        assert_eq!(stale_row.status, "stale");
        let total = total(&[a_row, stale_row]);
        assert_eq!(total.not_ready, 1);
        assert_eq!(total.remaining_mean, 95.0);
        assert_eq!(total.positions_per_hour, Some(100.0));
        assert_eq!(total.hours_until_idle_mean, Some(0.95));
    }

    #[test]
    fn done_samples_are_unique_by_id_and_own_and_use_largest_read() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fixture(
            &a,
            (0..5).map(|i| target(&format!("done{i}"), "DONE", 1, 100, 100)).collect(),
            3,
        );
        fixture(
            &b,
            (0..5)
                .flat_map(|i| {
                    let black = target(&format!("done{i}"), "DONE", 2, 200, 200);
                    let mut white = black.clone();
                    white.own = "w".into();
                    [black, white]
                })
                .collect(),
            3,
        );
        let now = SystemTime::now();
        let snapshots = vec![snapshot(&a, None, 2.0, now), snapshot(&b, None, 2.0, now)];
        let samples = pool(&snapshots);
        assert_eq!(samples[&((3, 0, 0), None)].reads, vec![200; 10]);
        assert_eq!(samples[&((3, 0, 0), Some(true))].reads, vec![200; 10]);
        assert!(!samples.contains_key(&((3, 0, 0), Some(false))));
        assert_eq!(
            estimate(&target("active", "RUNNING", 2, 10, 20), Some((3, 0, 0)), &samples),
            (190.0, 190.0)
        );
    }

    fn journal_line(provenance: &str, seconds: f64) -> Vec<u8> {
        let record = json!({
            "kind":"book-tree-reading-v1", "provenance":provenance,
            "settings":{"fingerprint":"test", "version":"test", "engine_sha256":"test",
                "options":{}, "content_sha256":{}, "nodes":100, "multipv":1, "hash":1},
            "reading":{"tag":"test", "ply":1, "key":"test", "nodes_limit":100,
                "nodes":100, "sec":seconds, "threads":1, "hash":1, "draw":{},
                "multipv":[], "bestmove":"resign"}
        });
        let mut bytes = record.to_string().into_bytes();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn journal_tail_is_bounded_and_ignores_imports_and_partial_line() {
        let mut bytes = vec![b'x'; CHUNK * 16];
        bytes.push(b'\n');
        for _ in 0..450 {
            bytes.extend(journal_line("engine", 60.0));
            bytes.extend(journal_line("journal:other", 999.0));
        }
        bytes.extend_from_slice(b"{partial");
        let length = bytes.len() as u64;
        let mut cursor = Cursor::new(bytes);
        assert_eq!(tail_rate(&mut cursor, 2).unwrap().positions_per_hour, Some(120.0));
        assert!(cursor.position() >= length - (CHUNK * 8) as u64);
        assert_eq!(
            tail_rate(&mut Cursor::new(journal_line("engine", 120.0)), 1)
                .unwrap()
                .positions_per_hour,
            Some(30.0)
        );
        let mut line = journal_line("engine", 120.0);
        line.pop();
        assert_eq!(tail_rate(&mut Cursor::new(line), 1).unwrap().positions_per_hour, Some(30.0));
        assert_eq!(tail_rate(&mut Cursor::new(b""), 1).unwrap(), JournalRates::default());
    }
}
