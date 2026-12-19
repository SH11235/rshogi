use super::ServeArgs;
use super::journal::{Journal, LockedFile, Pv, Reading, Readings, Settings};
use super::model::{PrefetchCandidate, Tree, remove_candidates};
use super::targets::{
    CHECKPOINT, Checkpoint, Defaults, OUT_ROOT_LOCK, QUEUE, QUEUE_LOCK, RUN_DIR, STATUS_FILE,
    StatusFile, Target, TargetStatus,
};
use crate::common::io::{write_atomic, write_atomic_durable};
use crate::selfplay::{EngineConfig, EngineProcess};
use anyhow::{Context, Result, bail};
use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Collector {
    last: BTreeMap<usize, Pv>,
    nodes: Option<u64>,
    mate: BTreeSet<usize>,
}
impl Collector {
    /// 取り込んだ行の multipv の番号を返す。
    pub fn info(&mut self, line: &str) -> Result<Option<usize>> {
        if !line.starts_with("info") || !line.contains(" pv ") || !line.contains(" score ") {
            return Ok(None);
        }
        let tokens: Vec<_> = line.split_whitespace().collect();
        if tokens.contains(&"lowerbound") || tokens.contains(&"upperbound") {
            return Ok(None);
        }
        let get =
            |name| tokens.iter().position(|t| *t == name).and_then(|i| tokens.get(i + 1)).copied();
        let score = tokens.iter().position(|t| *t == "score").context("score がありません")?;
        let kind = tokens.get(score + 1).context("score 種別がありません")?;
        let n: i32 = tokens.get(score + 2).context("score 値がありません")?.parse()?;
        let cp = if *kind == "cp" {
            n
        } else {
            (30000 - n.checked_abs().context("mate 値が範囲外")?) * if n > 0 { 1 } else { -1 }
        };
        let index: usize = get("multipv").unwrap_or("1").parse()?;
        if get("pv") == Some("win") && index != 1 {
            bail!("宣言勝ちの multipv は 1 が必要です");
        }
        if index == 0 {
            bail!("multipv は正数が必要です");
        }
        if *kind == "cp" {
            self.mate.remove(&index);
        } else {
            self.mate.insert(index);
        }
        self.last.insert(
            index,
            Pv {
                mv: get("pv").context("pv がありません")?.to_owned(),
                cp,
                depth: get("depth").context("depth がありません")?.parse()?,
            },
        );
        if let Some(nodes) = get("nodes") {
            self.nodes = Some(nodes.parse()?);
        }
        Ok(Some(index))
    }
    pub fn finish(self) -> (Vec<Pv>, Option<u64>) {
        (self.last.into_values().collect(), self.nodes)
    }
}

/// multipv 1 から順に出た 1 組の手。探索の途中の上位の手を取るのに使う。
pub(super) struct TopGroup {
    size: usize,
    group: Vec<Pv>,
    pub complete: Option<Vec<Pv>>,
}
impl TopGroup {
    pub fn new(size: usize) -> Self {
        Self {
            size,
            group: Vec::new(),
            complete: None,
        }
    }
    /// bound の行は値が確定していないので、途中の組を捨てる。
    pub fn interrupt(&mut self) {
        self.group.clear();
    }
    pub fn push(&mut self, index: usize, pv: &Pv) {
        if index == 1 {
            self.group.clear();
        }
        if index != self.group.len() + 1 {
            self.group.clear();
            return;
        }
        self.group.push(pv.clone());
        if self.group.len() == self.size {
            self.complete = Some(std::mem::take(&mut self.group));
        }
    }
}

pub(super) struct Demand<'a> {
    pub priority: u32,
    pub order: u64,
    pub missing: Vec<(String, usize)>,
    pub ply: &'a BTreeMap<String, u32>,
}

/// 局面ごとに、それを求める木の (優先度, 受付順, 段) の最小を取る。
#[cfg(test)]
pub(super) fn reading_queue<'a>(
    demands: impl IntoIterator<Item = Demand<'a>>,
    running: &BTreeSet<String>,
) -> Vec<(String, u32)> {
    reading_queue_ranked(demands, running)
        .into_iter()
        .map(|(key, ply, _)| (key, ply))
        .collect()
}

/// 局面ごとに、それを求める木の (優先度, 受付順, 段) の最小を取り、(key, 手数, 優先度) を返す。
fn reading_queue_ranked<'a>(
    demands: impl IntoIterator<Item = Demand<'a>>,
    running: &BTreeSet<String>,
) -> Vec<(String, u32, u32)> {
    let mut queued: BTreeMap<String, (u32, u64, usize, u32)> = BTreeMap::new();
    for demand in demands {
        for (key, depth) in demand.missing {
            if running.contains(&key) {
                continue;
            }
            let rank = (demand.priority, demand.order, depth, demand.ply[&key]);
            queued
                .entry(key)
                .and_modify(|r| {
                    // 同順位の手数は、先に走査した木のものを保つ。
                    if (rank.0, rank.1, rank.2) < (r.0, r.1, r.2) {
                        *r = rank;
                    }
                })
                .or_insert(rank);
        }
    }
    let mut queue: Vec<_> = queued.into_iter().collect();
    queue.sort_by(|(ka, (pa, oa, da, _)), (kb, (pb, ob, db, _))| {
        (pa, oa, da, ka).cmp(&(pb, ob, db, kb))
    });
    queue
        .into_iter()
        .map(|(key, (priority, _, _, ply))| (key, ply, priority))
        .collect()
}

/// 優先する木の子の先読みの key ごとに、(優先度, 受付順, 段, 手数) の最小を取る。
fn urgent_ranks<'a>(
    trees: impl IntoIterator<Item = (u32, u64, &'a [PrefetchCandidate])>,
) -> BTreeMap<String, (u32, u64, usize, u32)> {
    let mut ranks: BTreeMap<String, (u32, u64, usize, u32)> = BTreeMap::new();
    for (priority, order, candidates) in trees {
        for c in candidates {
            let rank = (priority, order, c.level, c.ply);
            ranks
                .entry(c.key.clone())
                .and_modify(|old| *old = (*old).min(rank))
                .or_insert(rank);
        }
    }
    ranks
}

struct Job {
    shallow: bool,
    key: String,
    ply: u32,
    cond: Arc<Settings>,
}
enum Event {
    Done(
        usize,
        String,
        Arc<Settings>,
        bool,
        Option<StopReason>,
        Result<Outcome>,
        Option<Box<Trace>>,
    ),
    Info(usize, u64, u32),
    /// 読みが `--speculate-at` を越えた局面の、その時点の上位の手と 1 位の値。
    Speculate(String, Vec<String>, i32, usize, String),
    Alert(String),
}
struct Worker {
    tx: mpsc::Sender<Option<Job>>,
    handle: JoinHandle<()>,
    restart: Arc<Mutex<Restart>>,
    busy: Option<(String, Instant)>,
    cond: Option<Arc<Settings>>,
    nodes: u64,
    depth: u32,
    prefetch: bool,
    /// 途中の上位の手から挙げた子の先読み。
    speculative: bool,
    /// `--speculate-priority` の木の、外れと分かっていない子の先読みなら、それを求める優先する木の
    /// 優先度の最小。これより優先度の大きい本来の読みには横取りされない。
    urgent: Option<u32>,
    demand: BTreeSet<Request>,
    priority: u32,
}

/// 1 回の探索で記録する info 行の上限。bestmove を返さず info を出し続ける engine で
/// メモリが尽きないようにする (通常の読みは数十 KB)。
const TRACE_LIMIT_BYTES: usize = 4 << 20;

/// 読み 1 回の探索の途中経過。`--trace-dir` のときだけ集める。
struct Trace {
    started: chrono::DateTime<chrono::Utc>,
    finished: chrono::DateTime<chrono::Utc>,
    lines: Vec<String>,
}

/// 1 回の探索の info 行。上限を超えたらその探索の分を捨て、以後は集めない。
struct TraceBuffer {
    lines: Vec<String>,
    bytes: usize,
    limit: usize,
    overflowed: bool,
}
impl TraceBuffer {
    fn new(limit: usize) -> Self {
        Self {
            lines: Vec::new(),
            bytes: 0,
            limit,
            overflowed: false,
        }
    }
    /// 上限を超えたその行でだけ真を返す。
    fn push(&mut self, line: &str) -> bool {
        if self.overflowed {
            return false;
        }
        self.bytes += line.len();
        if self.bytes > self.limit {
            self.overflowed = true;
            self.lines = Vec::new();
            return true;
        }
        self.lines.push(line.to_owned());
        false
    }
}

/// 起動ごとの探索の記録。1 行 1 読みで追記する。
struct TraceLog {
    dir: PathBuf,
    path: PathBuf,
    file: Option<std::fs::File>,
    /// 書きかけで失敗した行がありうる。次の行を改行から始め、壊れた行に繋げない。
    torn: bool,
}
impl TraceLog {
    fn append(&mut self, record: &serde_json::Value) -> Result<()> {
        use std::io::Write;
        let mut text = if self.torn {
            "\n".to_owned()
        } else {
            String::new()
        };
        text.push_str(&serde_json::to_string(record)?);
        text.push('\n');
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                std::fs::create_dir_all(&self.dir)?;
                self.file
                    .insert(std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?)
            }
        };
        if let Err(error) = file.write_all(text.as_bytes()) {
            self.torn = true;
            self.file = None;
            return Err(error.into());
        }
        self.torn = false;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StopReason {
    Preempt,
    NoDemand,
    Stop,
    Workers,
    Restart,
}

enum Outcome {
    Completed(Reading),
    Stopped(StopReason, f64, f64),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Request {
    id: String,
    own: String,
    generation: u32,
    predicted: bool,
    fingerprint: Option<String>,
    require_condition: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct PrefetchStats {
    used: BTreeSet<String>,
    stopped: BTreeMap<StopReason, usize>,
    discarded: f64,
    /// 途中の上位の手を出した局面の数。
    #[serde(default)]
    speculation_sources: usize,
    /// 途中の上位の手から挙げて読み終えた子。`used` との共通部分が使われた数。
    #[serde(default)]
    speculated: BTreeSet<String>,
}
impl PrefetchStats {
    fn load(path: &Path) -> Result<Self> {
        super::paths::reject_symlink(path)?;
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }
    fn save(&self, path: &Path) -> Result<()> {
        write_atomic_durable(path, &serde_json::to_string_pretty(self)?)
    }
    fn mark(&mut self, tree: &Tree, prefetched: &BTreeSet<String>) -> bool {
        let previous = self.used.len();
        self.used.extend(
            prefetched
                .iter()
                .filter(|key| {
                    tree.level.contains_key(*key)
                        && tree.nodes.get(*key).is_none_or(|node| node.structural_move().is_none())
                })
                .cloned(),
        );
        self.used.len() != previous
    }
}

fn median(durations: &VecDeque<f64>) -> Option<f64> {
    if durations.len() < 10 {
        return None;
    }
    let mut sorted: Vec<_> = durations.iter().copied().collect();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    let value = if sorted.len() % 2 == 0 {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    };
    (value > 0.0).then_some(value)
}

fn select_victims(
    mut candidates: Vec<(usize, f64, u32)>,
    needed: usize,
    threshold: f64,
) -> Vec<usize> {
    candidates.retain(|(_, progress, _)| *progress < threshold);
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
    candidates.into_iter().take(needed).map(|(id, _, _)| id).collect()
}

/// 横取りする先読みを選ぶ。`waiting` は本来の列の優先度 (先頭から)、`spare` は空き・譲り待ちの worker 数。
/// 普通の先読みから先に止め、優先の先読み (`Some(優先度)`) は、その優先度以下の本来の読みのうち
/// 空き・先に止めた分で足りない数だけ止める。
fn preempt_victims(
    candidates: Vec<(usize, f64, u32, Option<u32>)>,
    waiting: &[u32],
    spare: usize,
    threshold: f64,
) -> Vec<usize> {
    let needed = waiting.len().saturating_sub(spare);
    let (urgent, plain): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|c| c.3.is_some());
    let mut chosen = select_victims(
        plain
            .into_iter()
            .map(|(id, progress, priority, _)| (id, progress, priority))
            .collect(),
        needed,
        threshold,
    );
    let mut urgent: Vec<_> = urgent.into_iter().filter(|c| c.1 < threshold).collect();
    // 優先の先読みどうしでは、急がない (優先度の大きい) 木の読みから止める。
    urgent.sort_by(|a, b| b.3.cmp(&a.3).then(a.1.total_cmp(&b.1)).then(a.0.cmp(&b.0)));
    for (id, _, _, limit) in urgent {
        let limit = limit.unwrap_or(u32::MAX);
        let before = waiting.iter().filter(|p| **p <= limit).count();
        if chosen.len() < needed && before > spare + chosen.len() {
            chosen.push(id);
        }
    }
    chosen
}

#[derive(Default)]
struct Restart {
    key: Option<String>,
    requested: bool,
    stop: Option<StopReason>,
    sent: Option<Instant>,
    go: Option<Instant>,
}
impl Restart {
    fn progress(&self, seconds_per_node: f64, nodes: u64, limit: u64) -> Option<f64> {
        Some(
            (self.go?.elapsed().as_secs_f64() / (seconds_per_node * limit as f64))
                .max(nodes as f64 / limit as f64),
        )
    }
    fn stop(&mut self, reason: StopReason) {
        if self.key.is_some() && self.stop.is_none() && !self.requested {
            self.stop = Some(reason);
        }
    }
    fn yielding(&self, normal_demand: bool) -> bool {
        self.stop.is_some() && !normal_demand
    }
    fn promote(&mut self) {
        if self.sent.is_none() {
            self.stop = None;
        }
    }
    fn completed(&mut self, prefetch_enabled: bool) -> Result<Option<StopReason>> {
        if !prefetch_enabled {
            return Ok(None);
        }
        if self.requested {
            bail!("制御ファイルによる engine 再起動");
        }
        self.key = None;
        Ok(self.sent.and(self.stop))
    }
    fn request(&mut self) -> bool {
        if self.key.is_none() {
            return false;
        }
        self.requested = true;
        true
    }
    fn finish(&mut self) -> bool {
        let requested = self.requested;
        *self = Self::default();
        requested
    }
}

#[derive(Debug)]
struct InvalidReading(anyhow::Error);
impl std::fmt::Display for InvalidReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "読みの検査失敗: {:#}", self.0)
    }
}
impl std::error::Error for InvalidReading {}

/// 入力照合に成功した後のエンジン起動失敗。入力の読取り失敗は再試行せず停止する。
/// 局面の失敗に数えず、次の周回で起動し直す。
#[derive(Debug)]
struct SpawnFailed(anyhow::Error);
impl std::fmt::Display for SpawnFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "engine を起動できません: {:#}", self.0)
    }
}
impl std::error::Error for SpawnFailed {}

#[derive(Debug)]
struct InputsChanged(anyhow::Error);
impl std::fmt::Display for InputsChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "入力の指紋を確認できません。serve を停止します: {:#}", self.0)
    }
}
impl std::error::Error for InputsChanged {}

#[derive(Debug, PartialEq, Eq)]
enum FailureKind {
    InputsChanged,
    Restart,
    Spawn,
    Prefetch,
    InvalidReading,
    Retry,
}

fn failure_kind(
    error: &anyhow::Error,
    explicit: bool,
    prefetch: bool,
    reason: Option<StopReason>,
) -> FailureKind {
    if error.is::<InputsChanged>() {
        FailureKind::InputsChanged
    } else if explicit {
        FailureKind::Restart
    } else if error.is::<SpawnFailed>() {
        FailureKind::Spawn
    } else if prefetch || reason.is_some() {
        FailureKind::Prefetch
    } else if error.is::<InvalidReading>() {
        FailureKind::InvalidReading
    } else {
        FailureKind::Retry
    }
}

fn verify_inputs(args: &super::ReadingArgs, expected: &Settings) -> Result<()> {
    let actual = Settings::new(args).map_err(InputsChanged)?;
    if !expected.same_condition(&actual) {
        return Err(InputsChanged(anyhow::anyhow!(
            "engine/model/parameter が開始時の条件と一致しません"
        ))
        .into());
    }
    Ok(())
}

fn spawn_worker(
    id: usize,
    args: &ServeArgs,
    settings: &Settings,
    threads: usize,
    events: mpsc::Sender<Event>,
) -> Worker {
    let (tx, rx) = mpsc::channel::<Option<Job>>();
    let settings = settings.clone();
    let reading_args = args.reading.clone();
    let stall = Duration::from_secs(args.stall_secs);
    let restart = Arc::new(Mutex::new(Restart::default()));
    let restart_worker = restart.clone();
    let tracing = args.trace_dir.is_some();
    let prefetch_enabled = args.prefetch;
    let speculate_at = args.speculate_at;
    let handle = thread::spawn(move || {
        let cfg = EngineConfig {
            path: reading_args.engine.clone(),
            args: Vec::new(),
            threads,
            hash_mb: settings.hash,
            network_delay: None,
            network_delay2: None,
            minimum_thinking_time: None,
            slowmover: None,
            ponder: false,
            usi_options: settings.options.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        };
        let mut engine = None;
        let mut multipv = settings.multipv;
        while let Ok(Some(job)) = rx.recv() {
            let mut trace = None;
            let cond = &job.cond;
            let speculate_nodes = speculate_at.map(|at| (at * cond.nodes as f64).ceil() as u64);
            let result = (|| -> Result<Outcome> {
                let starting = engine.is_none();
                if starting {
                    verify_inputs(&reading_args, &settings)?;
                    let process = EngineProcess::spawn(&cfg, format!("tree-{id}"));
                    // 初期化が失敗しても入力変更を局面の再試行に紛れ込ませない。
                    verify_inputs(&reading_args, &settings)?;
                    let process = process.map_err(SpawnFailed)?;
                    for name in settings.options.keys() {
                        if !process.advertises_option(name) {
                            bail!("engine が option を広告していません: {name}");
                        }
                    }
                    engine = Some(process);
                    multipv = settings.multipv;
                }
                let engine = engine.as_mut().context("engine がありません")?;
                if multipv != cond.multipv {
                    engine.write_line(&format!("setoption name MultiPV value {}", cond.multipv))?;
                    multipv = cond.multipv;
                }
                // stop 後の遅れた行は new_game の readyok 同期で読み捨てる。
                let initialized = engine.new_game();
                if starting {
                    verify_inputs(&reading_args, &settings)?;
                }
                initialized?;
                engine.write_line(&format!("position sfen {} {}", job.key, job.ply))?;
                engine.write_line(&format!("go nodes {}", cond.nodes))?;
                let started_at = chrono::Utc::now();
                let mut buffer = tracing.then(|| TraceBuffer::new(TRACE_LIMIT_BYTES));
                let started = Instant::now();
                restart_worker.lock().unwrap_or_else(|e| e.into_inner()).go = Some(started);
                let mut progressed = started;
                let mut high_nodes = 0;
                let mut high_depth = 0;
                let mut alerted = false;
                let mut collector = Collector::default();
                let mut tops = TopGroup::new(cond.multipv);
                let mut speculated = speculate_nodes.is_none();
                let mut drained_before_stop = 0;
                loop {
                    let line = {
                        let mut control = restart_worker.lock().unwrap_or_else(|e| e.into_inner());
                        if control.requested {
                            bail!("制御ファイルによる engine 再起動");
                        }
                        if control.sent.is_some_and(|at| at.elapsed() >= Duration::from_secs(10)) {
                            bail!("stop の応答期限を超えました");
                        }
                        // 受信済み bestmove と stop の順序を、取り消しと同じロック内で確定する。
                        let pending = engine.poll_line(Duration::ZERO)?;
                        if control.stop.is_some() && control.sent.is_none() {
                            // info が途切れなくても stop の送信と応答期限を始める。
                            drained_before_stop += 1;
                            if !pending.as_ref().is_some_and(|line| line.starts_with("bestmove "))
                                && (pending.is_none() || drained_before_stop >= 256)
                            {
                                control.sent = Some(Instant::now());
                                engine.write_line("stop")?;
                            }
                        } else {
                            drained_before_stop = 0;
                        }
                        pending
                    };
                    if !alerted && progressed.elapsed() >= stall {
                        let _ = events.send(Event::Alert(format!(
                            "STALL worker={id} key={} nodes={high_nodes} depth={high_depth}",
                            job.key
                        )));
                        alerted = true;
                    }
                    let line = match line {
                        Some(line) => line,
                        None => match engine.poll_line({
                            let control = restart_worker.lock().unwrap_or_else(|e| e.into_inner());
                            control.sent.map_or(Duration::from_millis(100), |at| {
                                Duration::from_secs(10)
                                    .saturating_sub(at.elapsed())
                                    .min(Duration::from_millis(100))
                            })
                        })? {
                            Some(line) => line,
                            None => continue,
                        },
                    };
                    if let Some(rest) = line.strip_prefix("bestmove ") {
                        let mut control = restart_worker.lock().unwrap_or_else(|e| e.into_inner());
                        if control.sent.is_some_and(|at| at.elapsed() >= Duration::from_secs(10)) {
                            bail!("stop の応答期限を超えました");
                        }
                        if let Some(reason) = control.completed(prefetch_enabled)? {
                            return Ok(Outcome::Stopped(
                                reason,
                                high_nodes as f64 / cond.nodes as f64,
                                started.elapsed().as_secs_f64(),
                            ));
                        }
                        drop(control);
                        let bestmove = rest
                            .split_whitespace()
                            .next()
                            .context("bestmove がありません")?
                            .to_owned();
                        let mate = !collector.mate.is_empty() && job.shallow;
                        let (multipv, nodes) = collector.finish();
                        let reading = Reading {
                            skipped: None,
                            forced_move: None,
                            tag: if mate {
                                "serve:shallow:mate"
                            } else if job.shallow {
                                "serve:shallow"
                            } else {
                                "serve"
                            }
                            .into(),
                            ply: job.ply,
                            key: job.key.clone(),
                            time_limit_ms: None,
                            nodes_limit: Some(cond.nodes),
                            nodes,
                            sec: started.elapsed().as_secs_f64(),
                            threads: cfg.threads,
                            hash: cond.hash,
                            draw: cond.draw(),
                            multipv,
                            bestmove,
                        };
                        reading.validate(cond).map_err(InvalidReading)?;
                        if let Some(buffer) = buffer.take()
                            && !buffer.overflowed
                        {
                            trace = Some(Box::new(Trace {
                                started: started_at,
                                finished: chrono::Utc::now(),
                                lines: buffer.lines,
                            }));
                        }
                        return Ok(Outcome::Completed(reading));
                    }
                    if line.starts_with("info ") && !line.starts_with("info string ") {
                        let tokens: Vec<_> = line.split_whitespace().collect();
                        let number = |name| {
                            tokens
                                .iter()
                                .position(|t| *t == name)
                                .and_then(|i| tokens.get(i + 1))
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0)
                        };
                        let nodes = number("nodes");
                        let depth = u32::try_from(number("depth")).unwrap_or(u32::MAX);
                        if nodes > high_nodes || depth > high_depth {
                            high_nodes = high_nodes.max(nodes);
                            high_depth = high_depth.max(depth);
                            progressed = Instant::now();
                            alerted = false;
                            let _ = events.send(Event::Info(id, high_nodes, high_depth));
                        }
                    }
                    // Collector と同じ接頭辞で集め、記録から台帳の読みを再現できるようにする。
                    if line.starts_with("info")
                        && let Some(buffer) = buffer.as_mut()
                        && buffer.push(&line)
                    {
                        let _ = events.send(Event::Alert(format!(
                            "探索の記録が {TRACE_LIMIT_BYTES} バイトを超えたのでこの読みの記録を捨てます worker={id} key={}",
                            job.key
                        )));
                    }
                    let searching =
                        restart_worker.lock().unwrap_or_else(|e| e.into_inner()).sent.is_none();
                    if searching {
                        match collector.info(&line).map_err(InvalidReading)? {
                            Some(index) => tops.push(index, &collector.last[&index]),
                            None if line.starts_with("info") && line.contains(" pv ") => {
                                tops.interrupt()
                            }
                            None => {}
                        }
                    }
                    if searching
                        && !job.shallow
                        && !speculated
                        && speculate_nodes.is_some_and(|at| high_nodes >= at)
                        && let Some(group) = &tops.complete
                    {
                        speculated = true;
                        let _ = events.send(Event::Speculate(
                            job.key.clone(),
                            group.iter().map(|pv| pv.mv.clone()).collect(),
                            group[0].cp,
                            cond.multipv,
                            cond.fingerprint.clone(),
                        ));
                    }
                }
            })();
            if result.is_err() {
                engine = None;
            }
            let (explicit, reason) = {
                let mut control = restart_worker.lock().unwrap_or_else(|error| error.into_inner());
                let reason = if control.requested {
                    Some(StopReason::Restart)
                } else {
                    control.sent.and(control.stop)
                };
                (control.finish(), reason)
            };
            if events
                .send(Event::Done(id, job.key, job.cond, explicit, reason, result, trace))
                .is_err()
            {
                break;
            }
        }
    });
    Worker {
        tx,
        handle,
        restart,
        busy: None,
        cond: None,
        nodes: 0,
        depth: 0,
        prefetch: false,
        speculative: false,
        urgent: None,
        demand: BTreeSet::new(),
        priority: 0,
    }
}

pub(super) fn configure_tree(tree: &mut Tree, settings: &Settings) -> Result<()> {
    let cond = settings.with_overrides(
        tree.def.multipv.unwrap_or(settings.multipv),
        tree.def.nodes.unwrap_or(settings.nodes),
    )?;
    tree.set_condition(&cond);
    tree.configure_skip(&cond)?;
    Ok(())
}

fn log_startup_stage(stage: &str, started: Instant) {
    eprintln!("serve startup stage={stage} sec={:.3}", started.elapsed().as_secs_f64());
}

fn tree_has_reading(tree: &Tree, cache: &impl Readings, key: &str) -> bool {
    if tree.nodes.get(key).is_some_and(|node| node.structural_move().is_some())
        || tree.skipped(cache, key).is_some()
    {
        return true;
    }
    if tree.def.require_condition {
        tree.def
            .preferred_fingerprint
            .as_deref()
            .is_some_and(|fp| cache.has_exact(key, fp))
    } else {
        cache.get(key).is_some()
    }
}

fn failure_key(tree: &Tree, cache: &impl Readings, key: &str) -> (String, Option<String>) {
    (key.to_owned(), tree.requested_fingerprint(cache, key))
}

const PENDING_FILE: &str = "pending.jsonl";

/// 木が要求していて読みがまだ無い局面を、その木が読む順 (段、局面キー) に 1 行ずつ書く。
/// `root` は `tree enqueue` の `root`・`roots` にそのまま渡せる。
fn pending_lines(
    target: &Target,
    tree: &Tree,
    journal: &impl Readings,
    failures: &BTreeMap<(String, Option<String>), String>,
    busy: &impl Fn(&String) -> bool,
    out: &mut impl std::io::Write,
) -> Result<()> {
    // 並べ替えに持つのは木の列への参照だけで、局面の文字列は複製しない。
    let mut waiting: Vec<_> = tree
        .waiting()
        .iter()
        .filter(|(key, _)| {
            !tree_has_reading(tree, journal, key)
                && !failures.contains_key(&failure_key(tree, journal, key))
        })
        .collect();
    waiting.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    for (key, level) in waiting {
        let ply = tree.ply.get(key).with_context(|| format!("手数がありません: {key}"))?;
        serde_json::to_writer(
            &mut *out,
            &json!({"id":target.id,"own":target.own,"generation":target.generation,"priority":target.priority,"level":level,"root":format!("sfen {key} {ply}"),"running":busy(key)}),
        )?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// 書いた内容の SHA-256 を取りながら下へ流す。
struct Hashing<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: std::io::Write> std::io::Write for Hashing<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 全部の木の行を一時ファイルへ流し、前回と内容が違うときだけ原子的に置き換える。
/// 段 0 の木は数十万行になるので、全文をメモリに持たない。
fn write_pending<'a>(
    state: &Path,
    trees: impl Iterator<Item = (&'a Target, &'a Tree)>,
    journal: &impl Readings,
    failures: &BTreeMap<(String, Option<String>), String>,
    busy: &impl Fn(&String) -> bool,
    last: &mut Option<Vec<u8>>,
) -> Result<()> {
    let mut out = Hashing {
        inner: std::io::BufWriter::new(tempfile::NamedTempFile::new_in(state)?),
        hasher: Sha256::new(),
    };
    for (target, tree) in trees {
        pending_lines(target, tree, journal, failures, busy, &mut out)?;
    }
    let digest = out.hasher.finalize().to_vec();
    if last.as_ref() == Some(&digest) {
        return Ok(());
    }
    let file = out.inner.into_inner().map_err(|e| e.into_error())?;
    file.persist(state.join(PENDING_FILE)).map_err(|e| e.error)?;
    *last = Some(digest);
    Ok(())
}

/// 受け付けた対象 1 本の実行時の状態。チェックポイントの `targets` と同じ順に並ぶ。
struct Live {
    tree: Tree,
    prepared: bool,
    superseded: bool,
    /// 終わった木の (読んだ局面数, 要る局面数)。終わった木は中身を縮めて保持する。
    ended: Option<(usize, usize)>,
    shadow: Vec<PrefetchCandidate>,
    /// 読みかけの局面の途中の上位の手から挙げた子。
    speculative: Vec<PrefetchCandidate>,
    /// `speculative` のうち、`--speculate-priority` の木で今の読みから挙がった子 (外れと分かったものを除く)。
    urgent: Vec<PrefetchCandidate>,
    dirty: bool,
    requests_dirty: bool,
    requests_active: bool,
}

struct TreeAdvance {
    previous_nodes: usize,
    missing: Result<Vec<(String, usize)>>,
}

fn startup_pool() -> Option<ThreadPool> {
    let threads = std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|value| value.parse::<std::num::NonZeroUsize>().ok())
        .map_or_else(
            || thread::available_parallelism().map_or(1, |cpus| cpus.get().min(16)),
            std::num::NonZeroUsize::get,
        );
    match ThreadPoolBuilder::new().num_threads(threads).build() {
        Ok(pool) => Some(pool),
        Err(error) => {
            eprintln!("serve 起動用のスレッドプールを作れないため逐次処理します: {error}");
            None
        }
    }
}

fn advance_and_apply_trees<'a>(
    lives: &'a mut [Live],
    targets: &[Target],
    journal: &Journal,
    pool: Option<&ThreadPool>,
    failures: &BTreeMap<(String, Option<String>), String>,
    alerts: &mut Alerts,
    on_growth: impl FnMut(&mut Live),
) -> Result<Vec<Demand<'a>>> {
    // 1 スレッドの指定は、木を 1 本ずつ展開して出力する逐次の経路で動かす (展開済みの木を溜めない)。
    let Some(pool) = pool.filter(|pool| pool.current_num_threads() > 1) else {
        return apply_tree_results(lives, targets, journal, None, failures, alerts, on_growth);
    };
    // 全部の木を一度に並列で展開してから受付順に反映する。組に分けて組ごとに反映すると、組ごとに
    // 大きい木の終わりを待つので起動が約 2 倍遅くなり、実の台帳で最大 RSS は変わらなかった。
    let results: Vec<_> = pool.install(|| {
        lives
            .par_iter_mut()
            .zip(targets.par_iter())
            .map(|(live, target)| live.advance(target, journal))
            .collect()
    });
    apply_tree_results(
        lives,
        targets,
        journal,
        Some(results.into_iter()),
        failures,
        alerts,
        on_growth,
    )
}

fn apply_tree_results<'a>(
    lives: &'a mut [Live],
    targets: &[Target],
    journal: &Journal,
    mut startup_results: Option<std::vec::IntoIter<Option<TreeAdvance>>>,
    failures: &BTreeMap<(String, Option<String>), String>,
    alerts: &mut Alerts,
    mut on_growth: impl FnMut(&mut Live),
) -> Result<Vec<Demand<'a>>> {
    let mut demands = Vec::new();
    // 木の展開結果は受付順で出力とキューに反映する。
    for (target, live) in targets.iter().zip(lives.iter_mut()) {
        let advanced = match &mut startup_results {
            Some(results) => results.next().flatten(),
            None => live.advance(target, journal),
        };
        let Some(advanced) = advanced else {
            live.shadow.clear();
            live.dirty = true;
            continue;
        };
        if live.tree.nodes.len() != advanced.previous_nodes {
            on_growth(live);
        }
        let tree = &mut live.tree;
        match advanced.missing {
            Ok(missing) => {
                if let Some((key, _)) = missing
                    .iter()
                    .find(|(key, _)| failures.contains_key(&failure_key(tree, journal, key)))
                {
                    tree.failed = true;
                    remove_candidates(&tree.def.out)?;
                    monitor(&tree.def.out.join("STATUS"), "FAIL\n");
                    alerts.push(&format!(
                        "木の失敗 {}: {}",
                        tree.def.out.display(),
                        failures[&failure_key(tree, journal, key)]
                    ));
                    continue;
                }
                if tree.finished {
                    match tree.write_outputs() {
                        Ok(ready) => tree.ready = ready,
                        Err(error) => {
                            tree.failed = true;
                            remove_candidates(&tree.def.out)?;
                            monitor(&tree.def.out.join("STATUS"), "FAIL\n");
                            alerts.push(&format!("出力失敗: {error:#}"));
                        }
                    }
                } else {
                    demands.push(Demand {
                        priority: target.priority,
                        order: target.order,
                        missing,
                        ply: &tree.ply,
                    });
                }
            }
            Err(e) => {
                tree.failed = true;
                remove_candidates(&tree.def.out)?;
                monitor(&tree.def.out.join("STATUS"), "FAIL\n");
                alerts.push(&format!("木の失敗 {}: {e:#}", tree.def.out.display()));
            }
        }
    }
    Ok(demands)
}

impl Live {
    fn new(tree: Tree) -> Self {
        Self {
            tree,
            prepared: false,
            superseded: false,
            ended: None,
            shadow: Vec::new(),
            speculative: Vec::new(),
            urgent: Vec::new(),
            dirty: true,
            requests_dirty: true,
            requests_active: false,
        }
    }

    fn advance(&mut self, target: &Target, journal: &Journal) -> Option<TreeAdvance> {
        let tree = &mut self.tree;
        if !self.prepared || target.hold || tree.finished || tree.failed {
            return None;
        }
        Some(TreeAdvance {
            previous_nodes: tree.nodes.len(),
            missing: tree.advance(journal),
        })
    }

    fn refresh_requests(
        &mut self,
        target: &Target,
        journal: &impl Readings,
        failures: &BTreeMap<(String, Option<String>), String>,
        requests: &mut BTreeMap<String, BTreeSet<Request>>,
    ) {
        let active = !target.hold && !self.tree.finished && !self.tree.failed && self.prepared;
        if self.requests_dirty || self.requests_active != active {
            requests.retain(|_, demand| {
                demand.retain(|r| r.id != target.id || r.own != target.own);
                !demand.is_empty()
            });
            if active {
                for (key, predicted) in self
                    .tree
                    .waiting()
                    .iter()
                    .map(|(key, _)| (key, false))
                    .chain(self.shadow.iter().map(|c| (&c.key, true)))
                    .chain(self.speculative.iter().map(|c| (&c.key, true)))
                {
                    if !tree_has_reading(&self.tree, journal, key)
                        && !failures.contains_key(&failure_key(&self.tree, journal, key))
                    {
                        requests.entry(key.clone()).or_default().insert(Request {
                            id: target.id.clone(),
                            own: target.own.clone(),
                            generation: target.generation,
                            predicted,
                            fingerprint: self.tree.requested_fingerprint(journal, key),
                            require_condition: self.tree.def.require_condition,
                        });
                    }
                }
            }
            self.requests_dirty = false;
            self.requests_active = active;
        }
    }
}

fn rebuild_shadows(
    lives: &mut [Live],
    targets: &[Target],
    cache: &impl Readings,
    work_limit: usize,
    cursor: &mut usize,
) -> Result<()> {
    let mut budget = work_limit;
    let mut rebuilt = 0;
    let start = *cursor;
    for offset in 0..lives.len() {
        let index = (start + offset) % lives.len();
        let live = &mut lives[index];
        let target = &targets[index];
        if !live.dirty || !live.prepared || target.hold || live.tree.finished || live.tree.failed {
            continue;
        }
        if rebuilt == 4 || budget < work_limit || budget == 0 {
            *cursor = index;
            break;
        }
        let report = live.tree.prefetch_report_borrowed(
            target.definition.borrowed_lines(),
            cache,
            false,
            work_limit,
        )?;
        budget = budget.saturating_sub(report.work);
        if !report.limited {
            live.shadow = report.candidates;
            live.requests_dirty = true;
        }
        live.dirty = report.limited;
        rebuilt += 1;
        *cursor = (index + 1) % lives.len();
    }
    Ok(())
}

fn generation_dir(checkpoint: &Checkpoint, target: &Target, generation: u32) -> PathBuf {
    checkpoint
        .out_root
        .join(&target.id)
        .join(&target.own)
        .join(format!("g{generation}"))
}

/// チェックポイントから今の世代の出力の副作用 (dir・記録・QUEUED) を行う。
/// どれも冪等で、失敗したら次の周回でやり直す。
fn prepare(live: &mut Live, target: &Target) -> Result<()> {
    super::paths::artifacts(&target.out)?;
    std::fs::create_dir_all(&target.out)?;
    // serve.lock より前に始まった replay は tree.lock を持っている。終わるまで用意しない
    // (serve.lock を作った後に始まる replay は serve.lock で止まる)。
    let _replay = LockedFile::open(&target.out.join("tree.lock"))?;
    remove_candidates(&target.out)?;
    write_atomic(&target.out.join("paths.record.tsv"), &target.definition.record())?;
    monitor(&target.out.join("STATUS"), if target.hold { "HELD\n" } else { "QUEUED\n" });
    live.prepared = true;
    Ok(())
}

/// 前の世代の dir を SUPERSEDED にする。消された dir は作り直さない。
/// 今の世代の準備とは別にやり直すので、前の世代の失敗で今の世代が止まらない。
fn supersede(checkpoint: &Checkpoint, target: &Target) -> Result<()> {
    for generation in 1..target.generation {
        let dir = generation_dir(checkpoint, target, generation);
        if !dir.try_exists()? {
            continue;
        }
        super::paths::artifacts(&dir)?;
        let _replay = LockedFile::open(&dir.join("tree.lock"))?;
        if std::fs::read_to_string(dir.join("STATUS")).ok().as_deref() != Some("SUPERSEDED\n") {
            write_atomic(&dir.join("STATUS"), "SUPERSEDED\n")?;
        }
    }
    Ok(())
}

/// キューを見た結果。
enum Poll {
    /// 読んでいない (前回と同じ内容、または enqueue が書き込み中)。
    Skipped,
    /// 処理済みの範囲を確かめ、新しい行は無い。
    Clean,
    /// 新しい行と、処理済みの範囲までの hash。
    Lines(Vec<u8>, Sha256),
    /// 処理済みの範囲が変わった。内容が変わるまで読み直さない。
    Broken,
}

fn poll_queue(state: &Path, checkpoint: &Checkpoint, seen: &mut Option<String>) -> Result<Poll> {
    let path = state.join(QUEUE);
    super::paths::reject_symlink(&path)?;
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if metadata.as_ref().is_some_and(|m| !m.file_type().is_file()) {
        bail!("キューは通常のファイルにしてください: {}", path.display());
    }
    let stamp = format!("{:?}", metadata.as_ref().map(|m| (m.len(), m.modified().ok())));
    if seen.as_ref() == Some(&stamp) {
        return Ok(Poll::Skipped);
    }
    let lock_path = state.join(QUEUE_LOCK);
    super::paths::reject_symlink(&lock_path)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    match super::file_lock::try_lock_shared(&lock) {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(Poll::Skipped),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let bytes = match metadata {
        Some(_) => std::fs::read(&path)?,
        None => Vec::new(),
    };
    drop(lock);
    // 読めてから見た内容を覚える (読み取りの失敗は同じ内容のまま次の周回でやり直す)。
    *seen = Some(stamp);
    let processed = usize::try_from(checkpoint.processed_bytes)?;
    let mut hasher = Sha256::new();
    if bytes.len() >= processed {
        hasher.update(&bytes[..processed]);
    }
    if bytes.len() < processed
        || format!("{:x}", hasher.clone().finalize()) != checkpoint.processed_sha256
    {
        return Ok(Poll::Broken);
    }
    let end = bytes[processed..]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(processed, |i| processed + i + 1);
    if end == processed {
        return Ok(Poll::Clean);
    }
    Ok(Poll::Lines(bytes[processed..end].to_vec(), hasher))
}

pub(super) fn serve(args: ServeArgs) -> Result<()> {
    let journal_path = args.journal.clone().unwrap_or_else(|| args.state.join("journal.jsonl"));
    if let Some(imported) = &args.imported_journal {
        super::paths::reject_same_journal(&journal_path, imported)?;
        super::paths::reject_collisions(imported, Some(&args.state), &[])?;
    }
    super::paths::reject_collisions(&journal_path, Some(&args.state), &[])?;
    std::fs::create_dir_all(args.state.join("restart"))?;
    // `tree wait` は共有 lock を一瞬取って serve の生存を確かめるので、その間は待つ。
    let mut attempt = 0;
    let state_lock = loop {
        match LockedFile::open(&args.state.join("lock")) {
            Ok(lock) => break lock,
            Err(_) if attempt < 20 => attempt += 1,
            Err(error) => return Err(error),
        }
        thread::sleep(Duration::from_millis(50));
    };
    let run_id =
        format!("{}-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ"), std::process::id());
    let run_lock = hold_run_lock(&args.state, &run_id);
    let result = run_lock
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e:#}"))
        .and_then(|_| serve_locked(&args, &run_id));
    if let Err(error) = &result {
        monitor(&args.state.join("STATUS"), "FAIL\n");
        alert(&args.state, &format!("FAIL {error:#}"));
    }
    drop(run_lock);
    drop(state_lock);
    result
}

/// 起動ごとの lock を取って保持する。wait は状態のファイルの run_id の lock が取られているかで、
/// その状態を書いた serve 自身の生存を確かめる (前の起動の状態を今の serve のものと取り違えない)。
/// 状態のファイルは、この lock を取った後にしか今の run_id で書かない。
fn hold_run_lock(state: &Path, run_id: &str) -> Result<LockedFile> {
    let dir = state.join(RUN_DIR);
    super::paths::reject_symlink(&dir)?;
    std::fs::create_dir_all(&dir)?;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        // state の lock を持っているので、残っているのは終わった起動の lock だけ。
        if std::fs::symlink_metadata(&path)?.file_type().is_file() {
            std::fs::remove_file(&path)?;
        }
    }
    LockedFile::open(&dir.join(format!("{run_id}.lock")))
}

pub(super) fn monitor(path: &std::path::Path, contents: &str) {
    if let Err(error) = write_atomic(path, contents) {
        eprintln!("監視ファイル書き込み失敗 {}: {error:#}", path.display());
    }
}

/// 内容が変わったときだけ書く。書けたか、既に同じ内容なら真。
fn monitor_changed(path: &std::path::Path, contents: &str) -> bool {
    if std::fs::read_to_string(path).is_ok_and(|current| current == contents) {
        return true;
    }
    match write_atomic(path, contents) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("監視ファイル書き込み失敗 {}: {error:#}", path.display());
            false
        }
    }
}

fn alert(state: &std::path::Path, message: &str) {
    if let Err(error) = append_alert(state, message) {
        eprintln!("ALERT 書き込み失敗: {error:#}; {message}");
    }
}

fn append_alert(state: &std::path::Path, message: &str) -> Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("ALERT"))?;
    writeln!(file, "{} {message}", chrono::Utc::now().to_rfc3339())?;
    Ok(())
}

struct Alerts<'a> {
    state: &'a std::path::Path,
    pending: VecDeque<String>,
}
impl Alerts<'_> {
    fn push(&mut self, message: &str) {
        if !self.pending.iter().any(|s| s == message) {
            self.pending.push_back(message.to_owned());
        }
    }
    fn flush(&mut self) {
        while let Some(message) = self.pending.front() {
            if let Err(error) = append_alert(self.state, message) {
                eprintln!("ALERT 書き込み失敗: {error:#}; {message}");
                break;
            }
            self.pending.pop_front();
        }
    }
}

/// 同じ内容の通知を、内容が変わるまで 1 回にする。
#[derive(Default)]
struct Once(BTreeMap<String, String>);
impl Once {
    fn report(&mut self, alerts: &mut Alerts, slot: &str, message: String) {
        if self.0.get(slot) != Some(&message) {
            alerts.push(&message);
            self.0.insert(slot.to_owned(), message);
        }
    }
    /// 文面によらず、解除されるまで 1 回だけ通知する (失敗の文面が揺れる通知に使う)。
    fn report_first(&mut self, alerts: &mut Alerts, slot: &str, message: String) {
        if !self.0.contains_key(slot) {
            alerts.push(&message);
            self.0.insert(slot.to_owned(), message);
        }
    }
    fn clear(&mut self, slot: &str) {
        self.0.remove(slot);
    }
}

fn invalidate_imported(lives: &mut [Live], appended: &BTreeSet<String>) -> bool {
    if appended.is_empty() {
        return false;
    }
    let mut changed = false;
    for live in lives {
        if live
            .tree
            .level
            .keys()
            .chain(live.shadow.iter().chain(&live.speculative).map(|c| &c.key))
            .any(|key| appended.contains(key))
        {
            live.dirty = true;
            live.requests_dirty = true;
            changed = true;
        }
    }
    changed
}

fn poll_imports(
    imports: &mut super::live_import::Inbox,
    journal: &mut Journal,
    alerts: &mut Alerts,
    lives: &mut [Live],
) -> Result<bool> {
    if let Some(message) = imports.poll(journal)? {
        alerts.push(&message);
    }
    Ok(invalidate_imported(lives, imports.appended()))
}

fn serve_locked(args: &ServeArgs, run_id: &str) -> Result<()> {
    if args.stall_secs == 0 {
        bail!("stall-secs は正数が必要です");
    }
    if !args.prefetch_preempt_below.is_finite()
        || !(0.0..=1.0).contains(&args.prefetch_preempt_below)
    {
        bail!("prefetch-preempt-below は 0 以上 1 以下が必要です");
    }
    if let Some(at) = args.speculate_at {
        if !args.prefetch {
            bail!("speculate-at は --prefetch と一緒に指定します");
        }
        if !at.is_finite() || !(0.0..1.0).contains(&at) || at == 0.0 {
            bail!("speculate-at は 0 より大きく 1 未満が必要です");
        }
    }
    if args.speculate_priority.is_some() && args.speculate_at.is_none() {
        bail!("speculate-priority は --speculate-at と一緒に指定します");
    }
    let defaults = Defaults {
        skip: args.skip_gap.map(|gap| super::model::Skip {
            gap,
            nodes: args.skip_nodes,
        }),
        opp_n: args.opp_n,
        stop: args.stop,
        stop_run: args.stop_run,
        rounds: args.rounds,
        extend: args.extend,
        extend_rounds: args.extend_rounds,
        settle_rounds: args.settle_rounds,
        draw: args.draw,
        multipv: args.reading.multipv,
        nodes: args.reading.nodes,
    };
    defaults.check()?;
    let mut trace_log = args.trace_dir.as_ref().map(|dir| TraceLog {
        dir: dir.clone(),
        path: dir.join(format!("{run_id}.jsonl")),
        file: None,
        torn: false,
    });
    let started = Instant::now();
    let mut settings = Settings::new(&args.reading)?;
    let threads = settings.threads()?;
    settings.engine_version = super::transfer::engine_source_version(&args.reading.engine);
    super::transfer::warn_unknown_version(&args.reading.engine, &settings.engine_version);
    log_startup_stage("settings", started);
    println!("fingerprint={}", settings.fingerprint);
    let journal_path = args.journal.clone().unwrap_or_else(|| args.state.join("journal.jsonl"));
    let (out_root, mut protected) =
        super::paths::reject_out_root(&journal_path, &args.state, &args.out_root)?;
    if let Some(imported) = &args.imported_journal {
        // 木の出力先が取り込みの台帳と重なる行も、受付で拒否する。
        let (_, checked) = super::paths::reject_out_root(imported, &args.state, &args.out_root)?;
        protected.extend(checked.into_iter().take(1));
    }
    if let Some(dir) = &args.trace_dir {
        super::paths::reject_trace_dir(dir, &journal_path, &args.state, &out_root)?;
        if let Some(imported) = &args.imported_journal {
            super::paths::reject_trace_dir(dir, imported, &args.state, &out_root)?;
        }
    }
    std::fs::create_dir_all(&out_root)?;
    // 出力の根の下は、この serve だけが書く (別の serve と、配下の dir への replay を拒む)。
    let out_lock = out_root.join(OUT_ROOT_LOCK);
    super::paths::serve_lock_exists(&out_lock)?;
    let _out_lock =
        LockedFile::open(&out_lock).context("別の serve か replay がこの出力の根を使っています")?;
    let manifest = args.state.join(CHECKPOINT);
    let started = Instant::now();
    let mut checkpoint = match Checkpoint::load(&manifest)? {
        Some(checkpoint) => {
            if checkpoint.out_root != out_root {
                bail!(
                    "--out-root は state に固定されています: {} (指定 {})",
                    checkpoint.out_root.display(),
                    out_root.display()
                );
            }
            checkpoint
        }
        None => Checkpoint::new(out_root, settings.fingerprint.clone()),
    };
    log_startup_stage("checkpoint", started);
    // 受付の後で台帳の場所を変えた再開でも、受け付け済みの木の出力先に台帳を置かせない
    // (木の出力は自分の dir の `d*.jsonl` などを消して書き直す)。
    for target in &checkpoint.targets {
        super::paths::reject_protected(&target.out, &protected)?;
    }
    let status_path = args.state.join(STATUS_FILE);
    // 出力に触れる前に、前回の ready を無効にする。
    write_atomic(
        &status_path,
        &serde_json::to_string_pretty(&StatusFile::resuming(run_id, &checkpoint))?,
    )
    .context("状態のファイルを書けません")?;
    let mut startup_pool = startup_pool();
    let mut journal = Journal::open_split(
        &journal_path,
        args.imported_journal.as_deref(),
        &settings.fingerprint,
        startup_pool.as_ref(),
    )?;
    println!("journal_skipped={}", serde_json::to_string(&journal.skipped_rows)?);
    let mut imports = super::live_import::Inbox::new(&args.state)?;
    if args.pending_secs.is_none() {
        // 前の起動の写しを、今の列と取り違えさせない。
        match std::fs::remove_file(args.state.join(PENDING_FILE)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    let stats_path = args.state.join("prefetch_stats.json");
    let mut stats = if args.prefetch {
        PrefetchStats::load(&stats_path)?
    } else {
        PrefetchStats::default()
    };
    let mut stats_dirty = args.prefetch;
    let mut unused_counts = (0, 0);
    let mut unused_prefetch = 0;
    let mut prefetch_failures: BTreeMap<(String, Option<String>), usize> = BTreeMap::new();
    let mut shadow_cursor = 0usize;
    // 読みかけの局面の途中の上位の手。読み終えたら台帳の読みに替わるので消す。
    let mut tops: BTreeMap<String, (Vec<String>, i32, usize)> = BTreeMap::new();
    let mut speculate_dirty = false;
    let mut requests: BTreeMap<String, BTreeSet<Request>> = BTreeMap::new();
    let started = Instant::now();
    let mut lives = checkpoint
        .targets
        .iter()
        .map(|target| {
            let mut tree = target.definition.build(&target.own, &target.out)?;
            configure_tree(&mut tree, &settings)?;
            Ok(Live::new(tree))
        })
        .collect::<Result<Vec<_>>>()?;
    log_startup_stage("restore_trees", started);
    let workers_file = args.state.join("workers");
    if !workers_file.exists() {
        write_atomic(&workers_file, &args.workers.to_string())?;
    }
    let (events_tx, events_rx) = mpsc::channel();
    let mut workers: BTreeMap<usize, Worker> = BTreeMap::new();
    let mut retries: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut workers_error = None;
    let mut failures = BTreeMap::new();
    let mut alerts = Alerts {
        state: &args.state,
        pending: VecDeque::new(),
    };
    let mut once = Once::default();
    let mut queue_seen = None;
    let mut status_written = None;
    let mut queue_error = None;
    let mut progress_written: Option<(String, Instant)> = None;
    let mut pending_written: Option<Instant> = None;
    let mut pending_digest = None;
    let mut reservations = super::reservation::Reservations::open()?;
    let mut first_turn = true;
    let result = (|| -> Result<()> {
        loop {
            reservations.tick();
            let stopping = args.state.join("stop").exists();
            let desired: usize = match std::fs::read_to_string(&workers_file)
                .context("workers を読めません")
                .and_then(|s| Ok(s.trim().parse()?))
            {
                Ok(n) => {
                    workers_error = None;
                    n
                }
                Err(e) => {
                    let stamp = file_stamp(&workers_file);
                    if workers_error.as_ref() != Some(&stamp) {
                        alerts.push(&format!("workers が不正です: {e}"));
                        workers_error = Some(stamp);
                    }
                    workers.len()
                }
            };
            let desired = if stopping { 0 } else { desired };
            if !stopping {
                match poll_queue(&args.state, &checkpoint, &mut queue_seen) {
                    Ok(Poll::Skipped) => {}
                    Ok(Poll::Clean) => {
                        once.clear("queue");
                        queue_error = None;
                    }
                    Ok(Poll::Lines(chunk, prefix)) => {
                        let (next, mut built) =
                            checkpoint.apply(&chunk, &defaults, &prefix, &protected);
                        match serde_json::to_string_pretty(&next)
                            .map_err(anyhow::Error::from)
                            .and_then(|text| write_atomic_durable(&manifest, &text))
                        {
                            Ok(()) => {
                                once.clear("queue");
                                queue_error = None;
                                built.sort_by_key(|(index, _)| *index);
                                for (index, mut tree) in built {
                                    configure_tree(&mut tree, &settings)?;
                                    if let Some(live) = lives.get_mut(index) {
                                        *live = Live::new(tree);
                                    } else {
                                        lives.push(Live::new(tree));
                                    }
                                }
                                for rejected in &next.rejected[checkpoint.rejected.len()..] {
                                    alerts.push(&format!(
                                        "キューの行を拒否 [{}, {}) id={}: {}",
                                        rejected.start,
                                        rejected.end,
                                        rejected.id.as_deref().unwrap_or("-"),
                                        rejected.reason
                                    ));
                                }
                                requests.retain(|_, demand| {
                                    demand.retain(|request| {
                                        next.targets.iter().any(|target| {
                                            target.id == request.id
                                                && target.own == request.own
                                                && target.generation == request.generation
                                        })
                                    });
                                    !demand.is_empty()
                                });
                                checkpoint = next;
                                speculate_dirty = true;
                            }
                            Err(error) => {
                                queue_seen = None;
                                let message = format!("チェックポイントを書けません: {error:#}");
                                queue_error = Some(message.clone());
                                once.report(&mut alerts, "queue", message);
                            }
                        }
                    }
                    Ok(Poll::Broken) => {
                        let message = "キューの処理済みの範囲が変わりました。戻るまで受付を止めます (読みは続けます)".to_owned();
                        queue_error = Some(message.clone());
                        once.report(&mut alerts, "queue", message);
                    }
                    Err(error) => {
                        // 読めなかった・通常のファイルでなかった後は、内容が前と同じでも確かめ直す。
                        queue_seen = None;
                        let message = format!("{error:#}");
                        queue_error = Some(message.clone());
                        once.report(&mut alerts, "queue", message);
                    }
                }
            }
            let preparing = first_turn.then(Instant::now);
            for (index, live) in lives.iter_mut().enumerate() {
                let target = &checkpoint.targets[index];
                if !live.prepared {
                    let slot = format!("prepare-{index}");
                    match prepare(live, target) {
                        Ok(()) => once.clear(&slot),
                        Err(error) => once.report(
                            &mut alerts,
                            &slot,
                            format!("出力先を用意できません {}: {error:#}", target.out.display()),
                        ),
                    }
                }
                if !live.superseded {
                    let slot = format!("supersede-{index}");
                    match supersede(&checkpoint, target) {
                        Ok(()) => {
                            live.superseded = true;
                            once.clear(&slot);
                        }
                        Err(error) => once.report(
                            &mut alerts,
                            &slot,
                            format!("前の世代を SUPERSEDED にできません {}: {error:#}", target.id),
                        ),
                    }
                }
            }
            if let Some(started) = preparing {
                log_startup_stage("prepare_outputs", started);
            }
            while let Ok(event) = events_rx.try_recv() {
                match event {
                    Event::Alert(message) => alerts.push(&message),
                    Event::Speculate(key, moves, best, multipv, fingerprint) => {
                        // 読み直し (RESTART など) で同じ局面がまた出しても、最初の 1 回だけを使う。
                        if !journal.has_exact(&key, &fingerprint) && !tops.contains_key(&key) {
                            tops.insert(key, (moves, best, multipv));
                            stats.speculation_sources += 1;
                            stats_dirty = true;
                            speculate_dirty = true;
                        }
                    }
                    Event::Info(id, nodes, depth) => {
                        if let Some(worker) = workers.get_mut(&id) {
                            worker.nodes = nodes;
                            worker.depth = depth;
                        }
                    }
                    Event::Done(id, key, cond, explicit, reason, result, trace) => {
                        reservations.finish(id, matches!(&result, Ok(Outcome::Completed(_))));
                        let prefetch = workers.get(&id).is_some_and(|w| w.prefetch);
                        let speculative = workers.get(&id).is_some_and(|w| w.speculative);
                        speculate_dirty = true;
                        if result.is_err()
                            && prefetch
                            && let Some(reason) = reason
                        {
                            stats_dirty = true;
                            *stats.stopped.entry(reason).or_default() += 1;
                            stats.discarded += workers
                                .get(&id)
                                .map_or(0.0, |w| w.nodes as f64 / cond.nodes as f64);
                        }
                        if let Some(worker) = workers.get_mut(&id) {
                            worker.busy = None;
                            worker.demand.clear();
                        }
                        for live in &mut lives {
                            if live.tree.level.contains_key(&key)
                                || live.shadow.iter().any(|c| c.key == key)
                            {
                                live.dirty = true;
                                live.requests_dirty = true;
                            }
                        }
                        match result {
                            Ok(Outcome::Stopped(reason, amount, sec)) => {
                                stats_dirty = true;
                                *stats.stopped.entry(reason).or_default() += 1;
                                stats.discarded += amount.max(
                                    median(&journal.durations).map_or(0.0, |expected| {
                                        sec / (expected * cond.nodes as f64)
                                    }),
                                );
                            }
                            Ok(Outcome::Completed(reading)) => {
                                once.clear("spawn");
                                tops.remove(&reading.key);
                                if prefetch && speculative {
                                    stats.speculated.insert(reading.key.clone());
                                    stats_dirty = true;
                                }
                                let record = trace.map(|t| {
                                    json!({"key":reading.key,"ply":reading.ply,"fingerprint":cond.fingerprint,"worker":id,"started":t.started.to_rfc3339(),"finished":t.finished.to_rfc3339(),"bestmove":reading.bestmove,"lines":t.lines})
                                });
                                if !imports.complete_worker(
                                    &mut journal,
                                    &cond,
                                    reading,
                                    prefetch,
                                    |message| alerts.push(message),
                                )? {
                                    continue;
                                }
                                // 探索の記録は読みの結果に関わらないので、書けなくても読みは止めない。
                                if let (Some(log), Some(record)) = (trace_log.as_mut(), record) {
                                    match log.append(&record) {
                                        Ok(()) => once.clear("trace"),
                                        Err(error) => once.report_first(
                                            &mut alerts,
                                            "trace",
                                            format!(
                                                "探索の記録を書けません {}: {error:#}",
                                                log.path.display()
                                            ),
                                        ),
                                    }
                                }
                            }
                            Err(error) => match failure_kind(&error, explicit, prefetch, reason) {
                                FailureKind::InputsChanged => {
                                    alerts.push(&format!("{error:#}"));
                                    return Err(error);
                                }
                                FailureKind::Restart => {
                                    alerts.push(&format!(
                                        "制御ファイルによる RESTART worker={id} key={key}"
                                    ));
                                }
                                FailureKind::Spawn => {
                                    once.report_first(&mut alerts, "spawn", format!("{error:#}"));
                                }
                                FailureKind::Prefetch => {
                                    *prefetch_failures
                                        .entry((key.clone(), Some(cond.fingerprint.clone())))
                                        .or_default() += 1;
                                    once.report_first(
                                        &mut alerts,
                                        &format!("prefetch-{key}"),
                                        format!("先読みの異常 key={key}: {error:#}"),
                                    );
                                }
                                FailureKind::InvalidReading => {
                                    let message = format!("局面の検査失敗: {key}: {error:#}");
                                    alerts.push(&message);
                                    failures.insert((key, Some(cond.fingerprint.clone())), message);
                                }
                                FailureKind::Retry => {
                                    let attempts = retries
                                        .entry((key.clone(), cond.fingerprint.clone()))
                                        .or_default();
                                    *attempts += 1;
                                    alerts.push(&format!("RESTART worker={id} attempt={attempts} key={key}: {error:#}"));
                                    if *attempts > args.max_restarts {
                                        let message =
                                            format!("局面の失敗 (再起動上限): {key}: {error:#}");
                                        alerts.push(&message);
                                        failures
                                            .insert((key, Some(cond.fingerprint.clone())), message);
                                    }
                                }
                            },
                        }
                    }
                }
            }
            if !stopping {
                speculate_dirty |=
                    poll_imports(&mut imports, &mut journal, &mut alerts, &mut lives)
                        .context("台帳の取り込みを継続できません")?;
            }
            for entry in std::fs::read_dir(args.state.join("restart"))? {
                let entry = entry?;
                if let Err(error) = super::paths::reject_symlink(&entry.path()) {
                    alerts.push(&format!("restart の指示を無視しました: {error:#}"));
                    let _ = std::fs::remove_file(entry.path());
                    continue;
                }
                let id = entry.file_name().to_string_lossy().parse::<usize>().ok();
                let mut targeted = false;
                if let Some(worker) = id.and_then(|id| workers.get(&id)) {
                    let mut control =
                        worker.restart.lock().unwrap_or_else(|error| error.into_inner());
                    targeted = control.request();
                }
                if !targeted {
                    alerts.push(&format!(
                        "restart 対象の読みがありません: {}",
                        entry.path().display()
                    ));
                }
                std::fs::remove_file(entry.path())?;
            }
            let retired: Vec<_> = workers
                .iter()
                .filter(|(id, w)| **id >= desired && w.busy.is_none())
                .map(|(id, _)| *id)
                .collect();
            for id in retired {
                if let Some(worker) = workers.remove(&id) {
                    let _ = worker.tx.send(None);
                    worker.handle.join().map_err(|_| anyhow::anyhow!("worker が panic"))?;
                }
            }
            let applying = first_turn.then(Instant::now);
            let demands = advance_and_apply_trees(
                &mut lives,
                &checkpoint.targets,
                &journal,
                startup_pool.as_ref(),
                &failures,
                &mut alerts,
                |live| {
                    if args.prefetch {
                        stats_dirty |= stats.mark(&live.tree, &journal.prefetched);
                        live.requests_dirty = true;
                        live.dirty = true;
                        speculate_dirty = true;
                    }
                },
            )?;
            if let Some(started) = applying {
                log_startup_stage("advance_and_apply_trees", started);
                drop(startup_pool.take());
                first_turn = false;
            }
            for id in 0..desired {
                workers.entry(id).or_insert_with(|| {
                    spawn_worker(id, args, &settings, threads, events_tx.clone())
                });
            }
            let running: BTreeSet<_> = workers
                .values()
                .filter_map(|w| w.busy.as_ref().map(|(k, _)| k.clone()))
                .collect();
            let mut queue = reading_queue_ranked(demands, &running);
            let mut queue_len = queue.len();
            reservations.filter(&mut queue);
            let cap = args.prefetch_workers.unwrap_or(desired).min(desired);
            if args.prefetch
                && !stopping
                && queue.is_empty()
                && workers.values().any(|w| w.busy.is_none())
            {
                rebuild_shadows(
                    &mut lives,
                    &checkpoint.targets,
                    &journal,
                    args.prefetch_work,
                    &mut shadow_cursor,
                )?;
            }
            let mut predicted: BTreeMap<String, (u32, u64, usize, u32)> = BTreeMap::new();
            let speculating: BTreeSet<String> = workers
                .values()
                .filter(|w| w.speculative && !w.demand.iter().any(|r| !r.predicted))
                .filter_map(|w| w.busy.as_ref().map(|(key, _)| key.clone()))
                .collect();
            if args.speculate_at.is_some() && speculate_dirty {
                speculate_dirty = false;
                for (target, live) in checkpoint.targets.iter().zip(&mut lives) {
                    let tree = &live.tree;
                    let mut next = if target.hold || !live.prepared || tree.def.max_depth() == 0 {
                        Vec::new()
                    } else {
                        tree.speculate(&tops, &journal, super::model::SPECULATE_WORK)
                    };
                    live.urgent = if args.speculate_priority.is_some_and(|p| target.priority <= p) {
                        next.clone()
                    } else {
                        Vec::new()
                    };
                    // 読み始めた子は、親の読みで外れと分かっても読み終える。
                    for old in &live.speculative {
                        if speculating.contains(&old.key) && !next.iter().any(|c| c.key == old.key)
                        {
                            next.push(old.clone());
                        }
                    }
                    if next != live.speculative {
                        live.speculative = next;
                        live.requests_dirty = true;
                    }
                }
            }
            let speculative_keys: BTreeSet<String> = lives
                .iter()
                .flat_map(|live| live.speculative.iter().map(|c| c.key.clone()))
                .collect();
            let urgent_ranks = urgent_ranks(
                checkpoint
                    .targets
                    .iter()
                    .zip(&lives)
                    .filter(|(target, live)| !target.hold && live.ended.is_none())
                    .map(|(target, live)| (target.priority, target.order, live.urgent.as_slice())),
            );
            if !tops.is_empty() {
                // 止められて木からも外れた局面の途中の手は、もう使わない。
                tops.retain(|key, _| {
                    speculative_keys.contains(key)
                        || workers.values().any(|w| w.busy.as_ref().is_some_and(|(k, _)| k == key))
                        || lives.iter().any(|live| live.tree.level.contains_key(key))
                });
            }
            if args.prefetch {
                for (target, live) in checkpoint.targets.iter().zip(&mut lives) {
                    live.refresh_requests(target, &journal, &failures, &mut requests);
                    if target.hold || live.tree.finished || live.tree.failed || !live.prepared {
                        continue;
                    }
                    // 再構築待ちでも需要は保ち、古い候補の新規配布だけを止める。
                    for candidate in &live.shadow {
                        if tree_has_reading(&live.tree, &journal, &candidate.key)
                            || failures.contains_key(&failure_key(
                                &live.tree,
                                &journal,
                                &candidate.key,
                            ))
                        {
                            continue;
                        }
                        if live.dirty
                            || prefetch_failures
                                .get(&failure_key(&live.tree, &journal, &candidate.key))
                                .copied()
                                .unwrap_or(0)
                                >= 2
                        {
                            continue;
                        }
                        let rank = (target.priority, target.order, candidate.level, candidate.ply);
                        predicted
                            .entry(candidate.key.clone())
                            .and_modify(|old| {
                                if (rank.0, rank.1, rank.2) < (old.0, old.1, old.2) {
                                    *old = rank;
                                }
                            })
                            .or_insert(rank);
                    }
                    for candidate in &live.speculative {
                        if tree_has_reading(&live.tree, &journal, &candidate.key)
                            || failures.contains_key(&failure_key(
                                &live.tree,
                                &journal,
                                &candidate.key,
                            ))
                            || prefetch_failures
                                .get(&failure_key(&live.tree, &journal, &candidate.key))
                                .copied()
                                .unwrap_or(0)
                                >= 2
                        {
                            continue;
                        }
                        let rank = (target.priority, target.order, candidate.level, candidate.ply);
                        predicted
                            .entry(candidate.key.clone())
                            .and_modify(|old| {
                                if (rank.0, rank.1, rank.2) < (old.0, old.1, old.2) {
                                    *old = rank;
                                }
                            })
                            .or_insert(rank);
                    }
                }
                for (id, worker) in &mut workers {
                    let Some((key, _)) = &worker.busy else {
                        continue;
                    };
                    // 伸ばし直しの予測で始めた読みが後から子の候補になったときも、読み終える側に入れる。
                    worker.speculative |= worker.prefetch && speculative_keys.contains(key);
                    worker.demand = requests
                        .get(key)
                        .into_iter()
                        .flatten()
                        .filter(|r| {
                            !r.require_condition
                                || worker.cond.as_ref().is_some_and(|c| {
                                    r.fingerprint.as_deref() == Some(&c.fingerprint)
                                })
                        })
                        .cloned()
                        .collect();
                    worker.urgent = urgent_ranks
                        .get(key)
                        .filter(|_| worker.prefetch && !worker.demand.iter().any(|r| !r.predicted))
                        .map(|rank| rank.0);
                    worker.priority = checkpoint
                        .targets
                        .iter()
                        .filter(|target| {
                            worker
                                .demand
                                .iter()
                                .any(|r| r.id == target.id && r.generation == target.generation)
                        })
                        .map(|target| target.priority)
                        .min()
                        .unwrap_or(u32::MAX);
                    let mut control = worker.restart.lock().unwrap_or_else(|e| e.into_inner());
                    if worker.demand.iter().any(|r| !r.predicted) {
                        control.promote();
                    } else if worker.prefetch {
                        if stopping {
                            control.stop(StopReason::Stop);
                        } else if *id >= desired {
                            control.stop(StopReason::Workers);
                        } else if worker.demand.is_empty() {
                            control.stop(StopReason::NoDemand);
                        }
                    }
                }
                let speculative = |w: &&Worker| {
                    w.prefetch && w.busy.is_some() && !w.demand.iter().any(|r| !r.predicted)
                };
                let mut excess = workers
                    .values()
                    .filter(speculative)
                    .filter(|w| w.restart.lock().unwrap_or_else(|e| e.into_inner()).stop.is_none())
                    .count()
                    .saturating_sub(cap);
                // 上限を超えた分は、優先しない先読みから止める。
                let order = workers.values().rev().filter(speculative);
                for worker in order
                    .clone()
                    .filter(|w| w.urgent.is_none())
                    .chain(order.filter(|w| w.urgent.is_some()))
                {
                    if excess == 0 {
                        break;
                    }
                    let mut control = worker.restart.lock().unwrap_or_else(|e| e.into_inner());
                    if control.stop.is_none() {
                        control.stop(StopReason::Workers);
                        excess -= 1;
                    }
                }
                if !stopping && let Some(expected) = median(&journal.durations) {
                    let yielding = workers
                        .iter()
                        .filter(|(id, w)| {
                            **id < desired
                                && w.busy.is_some()
                                && w.restart
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .yielding(w.demand.iter().any(|r| !r.predicted))
                        })
                        .count();
                    let free = workers.values().filter(|w| w.busy.is_none()).count();
                    let mut victims = Vec::new();
                    for (id, worker) in &workers {
                        if !speculative(&worker) {
                            continue;
                        }
                        let control = worker.restart.lock().unwrap_or_else(|e| e.into_inner());
                        if control.stop.is_some() || control.requested || control.key.is_none() {
                            continue;
                        }
                        let Some(progress) = control.progress(
                            expected,
                            worker.nodes,
                            worker.cond.as_ref().map_or(settings.nodes, |c| c.nodes),
                        ) else {
                            continue;
                        };
                        if progress < args.prefetch_preempt_below {
                            victims.push((*id, progress, worker.priority, worker.urgent));
                        }
                    }
                    let waiting: Vec<u32> = queue
                        .iter()
                        .filter(|(key, _, _)| reservations.retry(key).is_none())
                        .map(|(_, _, priority)| *priority)
                        .collect();
                    for id in preempt_victims(
                        victims,
                        &waiting,
                        yielding + free,
                        args.prefetch_preempt_below,
                    ) {
                        workers[&id]
                            .restart
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .stop(StopReason::Preempt);
                    }
                }
            }
            let mut pref_queue: Vec<_> = predicted
                .into_iter()
                .filter(|(key, _)| {
                    !running.contains(key)
                        && requests.get(key).is_some_and(|rows| rows.iter().all(|r| r.predicted))
                })
                .collect();
            pref_queue.sort_by(|(ka, a), (kb, b)| (a.0, a.1, a.2, ka).cmp(&(b.0, b.1, b.2, kb)));
            let mut pref_queue_len = pref_queue.len();
            pref_queue.retain(|(key, _)| !reservations.waiting(key));
            // 優先する木の先読みは、それより優先度の低い木の本来の読みより先に配る。
            // 優先の先読みの順と比べる優先度は、優先する木の需要だけから取る。
            let (urgent_queue, pref_queue): (Vec<_>, Vec<_>) =
                pref_queue.into_iter().partition(|(key, _)| urgent_ranks.contains_key(key));
            let mut urgent_queue: Vec<_> =
                urgent_queue.into_iter().map(|(key, _)| (urgent_ranks[&key], key)).collect();
            urgent_queue.sort();
            urgent_queue.sort_by_key(|(_, key)| reservations.retry(key));
            let mut pref_queue = pref_queue;
            pref_queue.sort_by_key(|(key, _)| reservations.retry(key));
            let urgent_queue: Vec<_> =
                urgent_queue.into_iter().map(|(rank, key)| (key, rank)).collect();
            let mut pref_active = workers
                .values()
                .filter(|w| {
                    w.prefetch && w.busy.is_some() && !w.demand.iter().any(|r| !r.predicted)
                })
                .count();
            if !stopping {
                let mut jobs = queue.into_iter().peekable();
                let mut urgent_jobs = urgent_queue.into_iter().peekable();
                let mut pref_jobs = pref_queue.into_iter();
                for (id, worker) in
                    workers.iter_mut().filter(|(id, w)| **id < desired && w.busy.is_none())
                {
                    while !reservations.exhausted() {
                        let ahead = urgent_jobs.peek().is_some_and(|(urgent, (priority, ..))| {
                            jobs.peek().is_none_or(|(key, _, normal)| {
                                priority < normal
                                    && reservations.retry(urgent) <= reservations.retry(key)
                            })
                        });
                        let job = if args.prefetch && pref_active < cap && ahead {
                            urgent_jobs.next().map(|(key, (priority, _, _, ply))| {
                                pref_active += 1;
                                pref_queue_len -= 1;
                                (key, ply, true, priority)
                            })
                        } else if let Some((key, ply, _)) = jobs.next() {
                            queue_len -= 1;
                            Some((key, ply, false, 0))
                        } else if args.prefetch && pref_active < cap {
                            urgent_jobs.next().or_else(|| pref_jobs.next()).map(
                                |(key, (priority, _, _, ply))| {
                                    pref_active += 1;
                                    pref_queue_len -= 1;
                                    (key, ply, true, priority)
                                },
                            )
                        } else {
                            None
                        };
                        if let Some((key, ply, prefetch, priority)) = job {
                            let selected = checkpoint
                                .targets
                                .iter()
                                .zip(&lives)
                                .filter(|(target, live)| {
                                    !target.hold
                                        && live.prepared
                                        && !live.tree.finished
                                        && !live.tree.failed
                                })
                                .filter(|(_, live)| {
                                    if prefetch {
                                        ((!live.dirty && live.shadow.iter().any(|c| c.key == key))
                                            || live.speculative.iter().any(|c| c.key == key))
                                            && !failures.contains_key(&failure_key(
                                                &live.tree, &journal, &key,
                                            ))
                                            && prefetch_failures
                                                .get(&failure_key(&live.tree, &journal, &key))
                                                .copied()
                                                .unwrap_or(0)
                                                < 2
                                    } else {
                                        live.tree.waiting().iter().any(|(k, _)| k == &key)
                                    }
                                })
                                .filter(|(_, live)| !tree_has_reading(&live.tree, &journal, &key))
                                .min_by_key(|(target, _)| (target.priority, target.order));
                            let Some((_, live)) = selected else {
                                continue;
                            };
                            let requested = live.tree.requested_fingerprint(&journal, &key);
                            let cond = Arc::new(
                                if let Some(short) = &live.tree.skip_condition
                                    && requested.as_deref() == Some(&short.fingerprint)
                                {
                                    short.clone()
                                } else {
                                    settings.with_overrides(
                                        live.tree.def.multipv.unwrap_or(settings.multipv),
                                        live.tree.def.nodes.unwrap_or(settings.nodes),
                                    )?
                                },
                            );
                            let shallow = live.tree.skip_condition.as_ref().is_some_and(|short| {
                                requested.as_deref() == Some(&short.fingerprint)
                            });
                            let exact =
                                (cond.nodes == 0 || shallow || live.tree.def.require_condition)
                                    .then_some(cond.fingerprint.as_str());
                            if !reservations.claim(*id, &key, cond.nodes, cond.multipv, exact) {
                                if prefetch {
                                    pref_active -= 1;
                                    pref_queue_len += 1;
                                } else {
                                    queue_len += 1;
                                }
                                continue;
                            }
                            worker.cond = Some(cond.clone());
                            *worker.restart.lock().unwrap_or_else(|error| error.into_inner()) =
                                Restart {
                                    key: Some(key.clone()),
                                    ..Restart::default()
                                };
                            worker.busy = Some((key.clone(), Instant::now()));
                            worker.nodes = 0;
                            worker.depth = 0;
                            worker.prefetch = prefetch;
                            worker.speculative = prefetch && speculative_keys.contains(&key);
                            worker.urgent =
                                urgent_ranks.get(&key).filter(|_| prefetch).map(|rank| rank.0);
                            worker.priority = priority;
                            worker.demand = requests
                                .get(&key)
                                .into_iter()
                                .flatten()
                                .filter(|r| {
                                    !r.require_condition
                                        || r.fingerprint.as_deref() == Some(&cond.fingerprint)
                                })
                                .cloned()
                                .collect();
                            worker
                                .tx
                                .send(Some(Job {
                                    key,
                                    ply,
                                    cond,
                                    shallow,
                                }))
                                .with_context(|| format!("worker {id} が終了しました"))?;
                        }
                        break;
                    }
                }
            }
            let active = workers.values().filter(|w| w.busy.is_some()).count();
            let status = if desired == 0 && active == 0 {
                "STOPPED"
            } else if active == 0 && queue_len == 0 && (pref_queue_len == 0 || cap == 0) {
                "IDLE"
            } else {
                "RUNNING"
            };
            monitor_changed(&args.state.join("STATUS"), &format!("{status} {run_id}\n"));
            // 段 0 の木は数十万局面を持つので、局面ごとに worker を走査しない。
            let busy_keys: BTreeSet<&String> = workers
                .values()
                .filter(|w| !args.prefetch || w.demand.iter().any(|r| !r.predicted))
                .filter_map(|w| w.busy.as_ref().map(|(k, _)| k))
                .collect();
            let busy = |key: &String| busy_keys.contains(key);
            // 終わった木は列にも読みにも関わらないので、局面を数え直さない。
            let counts = |live: &Live| live.ended.unwrap_or_else(|| live.tree.reading_counts());
            let active_tree =
                |live: &Live| live.ended.is_none() && !live.tree.finished && !live.tree.failed;
            let counts_now = (journal.prefetched.len(), stats.used.len());
            if args.prefetch && unused_counts != counts_now {
                unused_prefetch = journal.prefetched.difference(&stats.used).count();
                unused_counts = counts_now;
            }
            if progress_written
                .as_ref()
                .is_none_or(|(last, at)| last != status || at.elapsed() >= Duration::from_secs(1))
            {
                let trees: Vec<_> = checkpoint.targets.iter().zip(&lives).map(|(target, live)| {
                    let t = &live.tree;
                    let (read, requested) = counts(live);
                    let (queued, running) = if active_tree(live) && (!args.prefetch || !target.hold) {
                        (
                            t.level.keys().filter(|k| !tree_has_reading(t, &journal, k) && !busy(k)).count(),
                            busy_keys.iter().filter(|k| t.level.contains_key(**k)).count(),
                        )
                    } else {
                        (0, 0)
                    };
                    json!({"id":target.id,"own":target.own,"generation":target.generation,"priority":target.priority,"hold":target.hold,"out":t.def.out,"round":t.round,"read":read,"requested":requested,"queued":queued,"running":running,"finished":t.finished,"failed":t.failed})
                }).collect();
                let mut progress = json!({"status":status,"run_id":run_id,"fingerprint":settings.fingerprint,"queued":queue_len,"workers":workers.iter().map(|(id,w)|json!({"id":id,"key":w.busy.as_ref().map(|(k,_)|k),"elapsed_secs":w.busy.as_ref().map(|(_,t)|t.elapsed().as_secs_f64()),"nodes":w.nodes,"depth":w.depth})).collect::<Vec<_>>(),"trees":trees});
                if args.prefetch {
                    progress["queued"] = json!({"normal": queue_len, "prefetch": pref_queue_len});
                    progress["prefetch"] = json!({"queued": pref_queue_len, "running": pref_active, "stopped": stats.stopped, "discarded": stats.discarded, "read": journal.prefetched.len(), "used": stats.used.len(), "unused": unused_prefetch});
                }
                if args.speculate_at.is_some() {
                    let used = stats.speculated.intersection(&stats.used).count();
                    let urgent =
                        workers.values().filter(|w| w.urgent.is_some() && w.busy.is_some()).count();
                    progress["speculate"] = json!({"sources": stats.speculation_sources, "running": speculating.len(), "urgent": urgent, "read": stats.speculated.len(), "used": used, "unused": stats.speculated.len() - used});
                }
                monitor(
                    &args.state.join("progress.json"),
                    &serde_json::to_string_pretty(&progress)?,
                );
                progress_written = Some((status.to_owned(), Instant::now()));
            }
            if let Some(secs) = args.pending_secs
                && pending_written.is_none_or(|at| at.elapsed() >= Duration::from_secs(secs))
            {
                let trees = checkpoint
                    .targets
                    .iter()
                    .zip(&lives)
                    .filter(|(target, live)| !target.hold && live.prepared && active_tree(live))
                    .map(|(target, live)| (target, &live.tree));
                // 先読みだけの読みや条件の違う読みでも、その局面を読んでいる worker があれば真にする。
                let reading: BTreeSet<&String> =
                    workers.values().filter_map(|w| w.busy.as_ref().map(|(k, _)| k)).collect();
                // 外の道具のための写しなので、書けなくても読みは止めない。
                if let Err(error) = write_pending(
                    &args.state,
                    trees,
                    &journal,
                    &failures,
                    &|key: &String| reading.contains(key),
                    &mut pending_digest,
                ) {
                    eprintln!("監視ファイル書き込み失敗 {PENDING_FILE}: {error:#}");
                }
                pending_written = Some(Instant::now());
            }
            let mut statuses = Vec::new();
            for (target, live) in checkpoint.targets.iter().zip(lives.iter_mut()) {
                let (read, required) = counts(live);
                let tree = &live.tree;
                let reading = active_tree(live)
                    && (!args.prefetch || !target.hold)
                    && busy_keys.iter().any(|k| tree.level.contains_key(*k));
                let tree_status = if tree.failed {
                    "FAIL"
                } else if tree.finished {
                    if tree.ready { "DONE" } else { "NOT_READY" }
                } else if target.hold {
                    "HELD"
                } else if desired == 0 && !reading {
                    "STOPPED"
                } else if read == 0 && !reading {
                    "QUEUED"
                } else {
                    "RUNNING"
                };
                let state = match tree_status {
                    "STOPPED" if read == 0 => "QUEUED",
                    "STOPPED" => "RUNNING",
                    other => other,
                };
                statuses.push(TargetStatus {
                    id: target.id.clone(),
                    own: target.own.clone(),
                    generation: target.generation,
                    priority: target.priority,
                    hold: target.hold,
                    state: state.into(),
                    ready: tree.finished && tree.ready,
                    read,
                    required,
                    out: target.out.clone(),
                });
                if !live.prepared || live.ended.is_some() {
                    continue;
                }
                let ended = tree.finished || tree.failed;
                let written = if ended && !tree.def.out.is_dir() {
                    true
                } else {
                    monitor_changed(&tree.def.out.join("STATUS"), &format!("{tree_status}\n"))
                };
                // 終わった木は STATUS を書けてから中身を縮める。
                if ended && written {
                    live.ended = Some((read, required));
                    live.shadow.clear();
                    live.speculative.clear();
                    live.tree.shrink();
                }
            }
            let mut status_value = serde_json::to_value(StatusFile::new(
                run_id,
                &checkpoint,
                statuses,
                queue_error.clone(),
            ))?;
            status_value["import"] = imports.status();
            let text = serde_json::to_string_pretty(&status_value)?;
            if status_written.as_ref() != Some(&text) {
                match write_atomic(&status_path, &text) {
                    Ok(()) => {
                        once.clear("status");
                        status_written = Some(text);
                    }
                    Err(error) => once.report(
                        &mut alerts,
                        "status",
                        format!("状態のファイルを書けません: {error:#}"),
                    ),
                }
            }
            // 次の周回で世代が置き換わっても、旧世代での利用を復元できるよう先に確定する。
            if args.prefetch && stats_dirty {
                stats.save(&stats_path)?;
                stats_dirty = false;
            }
            alerts.flush();
            if stopping && active == 0 {
                if args.prefetch {
                    stats.save(&stats_path)?;
                }
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    })();
    if result.is_err() {
        for live in &lives {
            let tree = &live.tree;
            if live.prepared && !tree.finished && !tree.failed {
                if let Err(error) = remove_candidates(&tree.def.out) {
                    alerts.push(&format!("候補の削除失敗: {error:#}"));
                }
                monitor(&tree.def.out.join("STATUS"), "FAIL\n");
            }
        }
    }
    alerts.flush();
    for worker in workers.into_values() {
        let _ = worker.tx.send(None);
        if result.is_err() {
            worker.restart.lock().unwrap_or_else(|error| error.into_inner()).requested = true;
        }
        let _ = worker.handle.join();
    }
    reservations.close();
    result
}

// 内容と metadata の両方で変更を捉え、同じ受付エラーの連続通知を避ける。
// 通常のファイル以外 (リンク・FIFO など) は開かない。書き手のいない FIFO を読むと受付が止まる。
fn file_stamp(path: &std::path::Path) -> String {
    let metadata = std::fs::symlink_metadata(path);
    let content = match &metadata {
        Ok(m) if m.file_type().is_file() => format!("{:?}", std::fs::read(path)),
        Ok(m) if m.file_type().is_symlink() => format!("{:?}", std::fs::read_link(path)),
        _ => String::new(),
    };
    format!("{:?}:{content}", metadata.map(|m| (m.modified().ok(), m.len())))
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_import_reports_alert_and_keeps_polling() {
        let dir = tempfile::tempdir().unwrap();
        let settings = super::super::tests::settings();
        let mut imports = super::super::live_import::Inbox::new(dir.path()).unwrap();
        let mut journal =
            super::Journal::open(&dir.path().join("journal.jsonl"), &settings.fingerprint).unwrap();
        let mut alerts = super::Alerts {
            state: dir.path(),
            pending: std::collections::VecDeque::new(),
        };
        std::fs::write(dir.path().join("import/bad.jsonl"), "invalid\n").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            assert!(std::time::Instant::now() < deadline);
            super::poll_imports(&mut imports, &mut journal, &mut alerts, &mut []).unwrap();
            alerts.flush();
            if imports.status()["state"] == "failed" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            std::fs::read_to_string(dir.path().join("ALERT"))
                .unwrap()
                .contains("取り込み失敗")
        );
        super::poll_imports(&mut imports, &mut journal, &mut alerts, &mut []).unwrap();
    }

    #[test]
    fn parallel_startup_trees_match_ordered_results_and_outputs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = super::super::tests::settings();
        let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let child = super::super::model::child(root, "5i5h")?;
        let other = super::super::model::child(root, "5i4h")?;
        let chunk: String = [
            (root, 1, 0, false),
            (&child, 2, 0, false),
            (root, 1, 1, false),
            (&child, 4, 0, false),
            (&other, 2, 0, false),
            (root, 1, 0, true),
            (&other, 4, 0, false),
            (&child, 6, 0, false),
            (&other, 6, 0, false),
            (root, 3, 0, false),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (key, ply, depth, hold))| {
            format!(
                "{}\n",
                json!({"id":format!("tree{i}"),"root":format!("sfen {key} {ply}"),"own":"b","depth":depth,"hold":hold,"priority":1})
            )
        })
        .collect();
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 3,
            nodes: 100,
        };
        let (checkpoint, _) = Checkpoint::new(
            dir.path().join("trees"),
            settings.fingerprint.clone(),
        )
        .apply(chunk.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty());
        assert_eq!(checkpoint.targets.len(), 10);

        let mut journal = Journal::open(&dir.path().join("journal"), &settings.fingerprint)?;
        journal.append(
            super::super::tests::reading(
                root,
                &[("5i5h", 30), ("5i4h", 20), ("5i6h", 10)],
                &settings,
            ),
            &settings,
            "fixture".into(),
        )?;
        let build = |label| -> Result<Vec<_>> {
            checkpoint
                .targets
                .iter()
                .map(|target| {
                    let out = dir.path().join(label).join(&target.id);
                    std::fs::create_dir_all(&out)?;
                    let mut tree = target.definition.build(&target.own, &out)?;
                    configure_tree(&mut tree, &settings)?;
                    if target.order == 2 {
                        // SFEN の受付では到達しない手数を置き、子の展開時にオーバーフローさせる。
                        tree.ply.insert(root.to_owned(), u32::MAX);
                    }
                    let mut live = Live::new(tree);
                    live.prepared = true;
                    Ok(live)
                })
                .collect()
        };
        let pool = ThreadPoolBuilder::new().num_threads(2).build()?;
        let run = |label, pool: Option<&ThreadPool>| -> Result<_> {
            let mut lives = build(label)?;
            let mut alerts = Alerts {
                state: dir.path(),
                pending: VecDeque::new(),
            };
            let demands = advance_and_apply_trees(
                &mut lives,
                &checkpoint.targets,
                &journal,
                pool,
                &BTreeMap::new(),
                &mut alerts,
                |_| {},
            )?;
            let order: Vec<_> = demands.iter().map(|d| d.order).collect();
            assert_eq!(order, [1, 3, 4, 6, 7, 8]);
            let queue = reading_queue_ranked(demands, &BTreeSet::new());
            assert_eq!(alerts.pending.len(), 1);
            assert!(alerts.pending[0].contains("手数の上限"));
            for (index, live) in lives.iter().enumerate() {
                assert_eq!(live.tree.failed, index == 2);
            }
            assert_eq!(std::fs::read_to_string(lives[2].tree.def.out.join("STATUS"))?, "FAIL\n");
            let mut outputs = Vec::new();
            for (index, ply) in [(0, 1), (9, 3)] {
                let tree = &lives[index].tree;
                assert!(tree.finished && tree.ready);
                let read = |name: &str| std::fs::read_to_string(tree.def.out.join(name));
                assert_eq!(read("STATUS")?, "DONE\n");
                let status: serde_json::Value =
                    serde_json::from_str(&read("registration_status.json")?)?;
                assert_eq!(status["ready"], true);
                assert_eq!(status["depth"], 0);
                assert_eq!(status["unresolved"], json!({}));
                let reading: serde_json::Value = serde_json::from_str(&read("d0.jsonl")?)?;
                assert_eq!(reading["key"], root);
                assert_eq!(reading["ply"], ply);
                assert_eq!(reading["bestmove"], "5i5h");
                assert_eq!(reading["multipv"][0]["cp"], 30);
                for name in ["tree.db", "tree_rule.db", "tree_bp_min.db"] {
                    let book = read(name)?;
                    assert!(book.starts_with(crate::book_db::BOOK_HEADER), "{name}");
                    assert!(book.contains(&format!("sfen {root} {ply}\n")), "{name}");
                    assert!(book.contains("5i5h none 30 "), "{name}");
                }
                assert!(read("report.txt")?.contains(&format!("根 {root}")));
                assert!(read("own_nodes.tsv")?.contains(&format!("{root}\t{ply}\t")));
                assert!(
                    read("node_moves.tsv")?
                        .contains(&format!("{root}\t{ply}\t0\t0\t100\t5i5h\t30\t0\t1\n"))
                );
                outputs.push(tree_output_files(tree)?);
            }
            Ok((queue, order, outputs))
        };
        let serial = run("serial", None)?;
        let parallel = run("parallel", Some(&pool))?;
        assert_eq!(serial.0, [(child, 2, 1), (other, 2, 1)]);
        assert_eq!(parallel, serial);
        Ok(())
    }

    fn tree_output_files(tree: &Tree) -> Result<BTreeMap<std::ffi::OsString, Vec<u8>>> {
        std::fs::read_dir(&tree.def.out)?
            .map(|entry| {
                let entry = entry?;
                Ok((entry.file_name(), std::fs::read(entry.path())?))
            })
            .collect()
    }

    #[test]
    fn import_iteration_removes_requests_and_advances_only_affected_tree() {
        let dir = tempfile::tempdir().unwrap();
        let settings = super::super::tests::settings();
        let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let other = super::super::model::child(root, "5i5h").unwrap();
        let chunk: String = [root, &other].iter().enumerate().map(|(id, key)| {
            format!("{}\n", json!({"id":format!("tree{id}"),"root":format!("sfen {key} 1"),"own":"b","depth":0}))
        }).collect();
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let (checkpoint, built) = Checkpoint::new(
            dir.path().join("trees"),
            settings.fingerprint.clone(),
        )
        .apply(chunk.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty());
        let mut lives: Vec<_> = built
            .into_iter()
            .map(|(_, tree)| {
                let mut live = Live::new(tree);
                live.prepared = true;
                live
            })
            .collect();
        let mut journal =
            Journal::open(&dir.path().join("journal.jsonl"), &settings.fingerprint).unwrap();
        let mut requests = BTreeMap::new();
        for (live, target) in lives.iter_mut().zip(&checkpoint.targets) {
            assert!(!live.tree.advance(&journal).unwrap().is_empty());
            live.refresh_requests(target, &journal, &BTreeMap::new(), &mut requests);
            live.dirty = false;
        }
        assert_eq!(requests.len(), 2);
        let mut imports = super::super::live_import::Inbox::new(dir.path()).unwrap();
        let source = dir.path().join("import/source.jsonl");
        let answer = super::super::tests::reading(root, &[], &settings);
        Journal::open(&source, &settings.fingerprint)
            .unwrap()
            .append(answer, &settings, "fixture".into())
            .unwrap();
        let mut alerts = Alerts {
            state: dir.path(),
            pending: VecDeque::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline);
            let changed =
                poll_imports(&mut imports, &mut journal, &mut alerts, &mut lives).unwrap();
            assert!(!lives[1].dirty);
            if changed {
                assert!(lives[0].dirty && lives[0].requests_dirty);
                break;
            }
            assert!(!lives[0].dirty);
            std::thread::sleep(Duration::from_millis(1));
        }
        for (live, target) in lives.iter_mut().zip(&checkpoint.targets) {
            live.tree.advance(&journal).unwrap();
            live.refresh_requests(target, &journal, &BTreeMap::new(), &mut requests);
        }
        assert!(lives[0].tree.finished);
        assert!(!lives[1].tree.finished);
        assert!(!requests.contains_key(root));
        assert!(requests.contains_key(&other));
        lives[0].dirty = false;
        assert!(!poll_imports(&mut imports, &mut journal, &mut alerts, &mut lives).unwrap());
        assert!(lives.iter().all(|live| !live.dirty));
    }

    #[test]
    fn settle_requests_resume_from_checkpoint_and_journal() {
        let dir = tempfile::tempdir().unwrap();
        let settings = super::super::tests::settings();
        let (_, cache, keys) = super::super::model::prefetch_tests::settle_fixture(3);
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 3,
            extend_rounds: 0,
            settle_rounds: 3,
            draw: 0,
            multipv: 3,
            nodes: settings.nodes,
        };
        let row = format!(
            "{}\n",
            json!({"id":"settle", "root":format!("sfen {} 1", keys[0]),
            "own":"b", "depth":1, "game":[["5i4i", "5a6a"]]})
        );
        let (checkpoint, built) = Checkpoint::new(
            dir.path().join("trees"),
            settings.fingerprint.clone(),
        )
        .apply(row.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty());
        let path = dir.path().join("journal.jsonl");
        let mut journal = Journal::open(&path, &settings.fingerprint).unwrap();
        for read in cache.values() {
            let mut read = read.clone();
            read.nodes_limit = Some(settings.nodes);
            read.hash = settings.hash;
            read.draw = settings.draw();
            journal.append(read, &settings, "fixture".into()).unwrap();
        }
        let mut live = Live::new(built.into_iter().next().unwrap().1);
        live.prepared = true;
        let next = super::super::model::child(&keys[1], "5a6a").unwrap();
        assert_eq!(live.tree.advance(&journal).unwrap(), vec![(next.clone(), 2)]);
        let mut requests = BTreeMap::new();
        live.refresh_requests(&checkpoint.targets[0], &journal, &BTreeMap::new(), &mut requests);
        assert_eq!(requests.keys().collect::<Vec<_>>(), vec![&next]);
        let saved = serde_json::to_vec(&checkpoint).unwrap();
        drop(journal);
        let restored: Checkpoint = serde_json::from_slice(&saved).unwrap();
        let target = &restored.targets[0];
        let mut resumed = Live::new(target.definition.build(&target.own, &target.out).unwrap());
        resumed.prepared = true;
        let mut journal = Journal::open(&path, &settings.fingerprint).unwrap();
        assert_eq!(resumed.tree.advance(&journal).unwrap(), live.tree.waiting());
        assert_eq!(resumed.tree.settle_rounds_used, 1);
        journal
            .append(
                super::super::tests::reading(&next, &[("4i3i", -300)], &settings),
                &settings,
                "fixture".into(),
            )
            .unwrap();
        assert!(resumed.tree.advance(&journal).unwrap().is_empty());
        assert!(live.tree.advance(&journal).unwrap().is_empty());
        assert_eq!(resumed.tree.edge, live.tree.edge);
        assert_eq!(resumed.tree.settle_rounds_used, live.tree.settle_rounds_used);
        resumed.requests_dirty = true;
        resumed.refresh_requests(target, &journal, &BTreeMap::new(), &mut requests);
        assert!(requests.is_empty());
        assert!(super::super::lines::unsettled(&resumed.tree).unwrap().is_empty());
    }

    #[test]
    fn pending_lines_list_unread_requests_in_reading_order_as_enqueue_roots() {
        let dir = tempfile::tempdir().unwrap();
        let settings = super::super::tests::settings();
        let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let other = "4k4/9/9/9/9/9/9/9/5K3 b -";
        let line = format!(
            "{}\n",
            json!({"id":"tree","root":format!("sfen {root} 7"),"roots":[format!("sfen {other} 9")],"own":"b","depth":1,"priority":3})
        );
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let (checkpoint, built) = Checkpoint::new(
            dir.path().join("trees"),
            settings.fingerprint.clone(),
        )
        .apply(line.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty(), "{:?}", checkpoint.rejected.len());
        let target = &checkpoint.targets[0];
        let mut tree = built.into_iter().next().unwrap().1;
        let mut journal =
            Journal::open(&dir.path().join("journal.jsonl"), &settings.fingerprint).unwrap();
        tree.advance(&journal).unwrap();
        let lines = |tree: &Tree, journal: &Journal, failures: &BTreeMap<_, _>| {
            let mut out = Vec::new();
            pending_lines(target, tree, journal, failures, &|key: &String| key == root, &mut out)
                .unwrap();
            String::from_utf8(out)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let mut expected = vec![
            json!({"id":"tree","own":"b","generation":target.generation,"priority":3,"level":0,"root":format!("sfen {root} 7"),"running":true}),
            json!({"id":"tree","own":"b","generation":target.generation,"priority":3,"level":0,"root":format!("sfen {other} 9"),"running":false}),
        ];
        expected.sort_by_key(|row| row["root"].as_str().unwrap().to_owned());
        assert_eq!(lines(&tree, &journal, &BTreeMap::new()), expected);
        // 行の root は受付の検査を通る。
        for row in &expected {
            super::super::targets::parse_root(row["root"].as_str().unwrap()).unwrap();
        }
        // 失敗した局面と読みのある局面は出さない。
        let failed = BTreeMap::from([(failure_key(&tree, &journal, other), "x".to_owned())]);
        assert_eq!(lines(&tree, &journal, &failed).len(), 1);
        // 段が先、局面キーが後。子の局面キーは `other` より前に並ぶが、段 1 なので後に出る。
        journal
            .append(
                super::super::tests::reading(root, &[("5i5h", 10)], &settings),
                &settings,
                "engine".into(),
            )
            .unwrap();
        tree.advance(&journal).unwrap();
        let child = super::super::model::child(root, "5i5h").unwrap();
        assert!(child.as_str() < other);
        let rest = lines(&tree, &journal, &BTreeMap::new());
        assert_eq!(
            rest.iter().map(|row| row["level"].as_u64().unwrap()).collect::<Vec<_>>(),
            [0, 1, 1]
        );
        assert_eq!(rest[0]["root"], format!("sfen {other} 9"));
        assert_eq!(rest[1]["root"], format!("sfen {child} 8"));
        assert!(rest[1]["root"].as_str() < rest[2]["root"].as_str());

        // 内容が同じ間は置き換えず、変わったら置き換える。一時ファイルは残さない。
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let path = state.join(PENDING_FILE);
        let mut digest = None;
        let write = |journal: &Journal, digest: &mut Option<Vec<u8>>| {
            write_pending(
                &state,
                std::iter::once((target, &tree)),
                journal,
                &BTreeMap::new(),
                &|_: &String| false,
                digest,
            )
            .unwrap();
            assert_eq!(std::fs::read_dir(&state).unwrap().count(), 1);
            std::fs::read_to_string(&path).unwrap()
        };
        let first = write(&journal, &mut digest);
        assert_eq!(first.lines().count(), 3);
        std::fs::write(&path, "kept").unwrap();
        assert_eq!(write(&journal, &mut digest), "kept");
        journal
            .append(super::super::tests::reading(other, &[], &settings), &settings, "engine".into())
            .unwrap();
        assert_eq!(write(&journal, &mut digest).lines().count(), 2);
    }

    #[test]
    fn restart_rejects_journals_placed_inside_an_accepted_tree_output() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let engine = dir.path().join("engine");
        std::fs::write(&engine, "").unwrap();
        let args = |journal: &Path, imported: Option<PathBuf>| {
            let mut args = super::super::tests::serve_args(
                &state,
                journal,
                &dir.path().join("trees"),
                &engine,
            );
            args.imported_journal = imported;
            args
        };
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let line = format!(
            "{}\n",
            json!({"id":"tree","root":"sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1","own":"b","depth":0})
        );
        let settings = Settings::new(&args(&dir.path().join("j"), None).reading).unwrap();
        let (checkpoint, _) = Checkpoint::new(
            super::super::paths::reject_out_root(
                &dir.path().join("j"),
                &state,
                &dir.path().join("trees"),
            )
            .unwrap()
            .0,
            settings.fingerprint,
        )
        .apply(line.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty());
        std::fs::write(state.join(CHECKPOINT), serde_json::to_string(&checkpoint).unwrap())
            .unwrap();
        std::fs::create_dir_all(&checkpoint.targets[0].out).unwrap();
        let inside = checkpoint.targets[0].out.join("d999.jsonl");
        let outside = dir.path().join("journal.jsonl");
        for (journal, imported) in [
            (outside.clone(), Some(inside.clone())),
            (inside.clone(), None),
        ] {
            let error = serve(args(&journal, imported)).unwrap_err();
            assert!(error.to_string().contains("対象の出力先と保護パスが衝突"), "{error:#}");
            assert!(!inside.exists() && !outside.exists());
            assert!(!state.join(STATUS_FILE).exists());
        }
    }

    use super::*;

    #[test]
    fn stopped_anomalies_and_spawn_failures_do_not_consume_normal_retries() {
        for prefetch in [false, true] {
            for reason in [
                StopReason::Preempt,
                StopReason::NoDemand,
                StopReason::Stop,
                StopReason::Workers,
            ] {
                for message in ["stop の応答期限", "EOF", "stop の送信失敗"] {
                    assert_eq!(
                        failure_kind(&anyhow::anyhow!(message), false, prefetch, Some(reason)),
                        FailureKind::Prefetch
                    );
                }
            }
            assert_eq!(
                failure_kind(&SpawnFailed(anyhow::anyhow!("spawn")).into(), false, prefetch, None),
                FailureKind::Spawn
            );
            assert_eq!(
                failure_kind(
                    &InputsChanged(anyhow::anyhow!("input")).into(),
                    false,
                    prefetch,
                    Some(StopReason::Stop)
                ),
                FailureKind::InputsChanged
            );
            assert_eq!(
                failure_kind(
                    &anyhow::anyhow!("restart"),
                    true,
                    prefetch,
                    Some(StopReason::Restart)
                ),
                FailureKind::Restart
            );
        }
        assert_eq!(failure_kind(&anyhow::anyhow!("EOF"), false, false, None), FailureKind::Retry);
        assert_eq!(
            failure_kind(&InvalidReading(anyhow::anyhow!("reading")).into(), false, false, None),
            FailureKind::InvalidReading
        );
    }

    #[test]
    fn default_bestmove_keeps_restart_key_and_accepts_pending_restart() {
        for requested in [false, true] {
            let mut control = Restart {
                key: Some("key".into()),
                requested,
                ..Restart::default()
            };
            assert_eq!(control.completed(false).unwrap(), None);
            assert_eq!(control.key.as_deref(), Some("key"));
            assert!(control.request());
            assert!(control.finish());
            assert!(control.key.is_none());
        }
    }

    #[test]
    fn bestmove_before_stop_write_completes_and_after_write_is_discarded() {
        let mut control = Restart {
            key: Some("key".into()),
            ..Restart::default()
        };
        control.stop(StopReason::Preempt);
        assert_eq!(control.completed(true).unwrap(), None);
        assert!(!control.request());
        let mut control = Restart {
            key: Some("key".into()),
            sent: Some(Instant::now()),
            stop: Some(StopReason::Preempt),
            ..Restart::default()
        };
        assert_eq!(control.completed(true).unwrap(), Some(StopReason::Preempt));
        let mut control = Restart {
            key: Some("key".into()),
            sent: Some(Instant::now()),
            stop: Some(StopReason::Preempt),
            ..Restart::default()
        };
        assert!(control.request());
        assert!(control.completed(true).is_err());
    }

    #[test]
    fn stop_promotion_and_restart_order_are_atomic() {
        for reason in [
            StopReason::Preempt,
            StopReason::NoDemand,
            StopReason::Stop,
            StopReason::Workers,
        ] {
            let mut control = Restart {
                key: Some("key".into()),
                ..Restart::default()
            };
            control.stop(reason);
            assert_eq!(control.stop, Some(reason));
            control.promote();
            assert_eq!(control.stop, None);
            control.stop(reason);
            control.sent = Some(Instant::now());
            assert!(control.yielding(false));
            control.promote();
            assert_eq!(control.stop, Some(reason));
            assert!(!control.yielding(true));
            assert!(control.request());
            control.stop(StopReason::Preempt);
            assert!(control.finish());
            assert!(control.key.is_none());
            assert!(control.stop.is_none());
        }
    }

    #[test]
    fn preempt_threshold_priority_and_per_iteration_limit() {
        let candidates = vec![(0, 0.25, 9), (1, 0.10, 1), (2, 0.10, 5), (3, 0.2, 99)];
        assert_eq!(select_victims(candidates.clone(), 1, 0.25), [2]);
        assert_eq!(select_victims(candidates.clone(), 9, 0.25), [2, 1, 3]);
        assert!(select_victims(candidates.clone(), 0, 0.25).is_empty());
        assert!(select_victims(candidates, 9, 0.0).is_empty());
    }

    #[test]
    fn progress_uses_go_and_observed_nodes_to_protect_work() {
        let mut control = Restart::default();
        assert!(control.progress(0.1, 0, 100).is_none());
        control.go = Some(Instant::now() - Duration::from_secs(2));
        let progress = control.progress(0.1, 0, 100).unwrap();
        assert!((0.2..0.21).contains(&progress));
        assert!((0.1..0.11).contains(&control.progress(0.1, 0, 200).unwrap()));
        assert_eq!(control.progress(0.1, 50, 100), Some(0.5));
        assert!(
            select_victims(vec![(0, control.progress(0.1, 25, 100).unwrap(), 0)], 1, 0.25)
                .is_empty()
        );
    }

    #[test]
    fn duration_estimate_requires_ten_and_uses_median() {
        assert!(median(&(1..10).map(f64::from).collect()).is_none());
        assert_eq!(median(&(1..11).map(f64::from).collect()), Some(5.5));
        assert_eq!(median(&(1..12).rev().map(f64::from).collect()), Some(6.0));
        assert!(median(&VecDeque::from(vec![0.0; 10])).is_none());
    }

    #[test]
    fn shadow_iteration_defers_dirty_trees_and_rotates_after_work_limits() {
        let dir = tempfile::tempdir().unwrap();
        let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let chunk: String = (0..6).map(|id| format!("{}\n", json!({"id":format!("tree{id}"),"root":format!("sfen {root} 1"),"own":"b","depth":1}))).collect();
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 1,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let (checkpoint, built) = Checkpoint::new(dir.path().join("trees"), "fp".into()).apply(
            chunk.as_bytes(),
            &defaults,
            &Sha256::new(),
            &[],
        );
        assert!(checkpoint.rejected.is_empty());
        let mut lives: Vec<_> = built
            .into_iter()
            .map(|(_, tree)| {
                let mut live = Live::new(tree);
                live.prepared = true;
                live
            })
            .collect();
        let cache = BTreeMap::<String, Reading>::new();
        let mut cursor = 0;
        rebuild_shadows(
            &mut lives,
            &checkpoint.targets,
            &cache,
            super::super::model::PREFETCH_WORK,
            &mut cursor,
        )
        .unwrap();
        assert_eq!(lives.iter().filter(|live| !live.dirty).count(), 1);
        assert_eq!(cursor, 1);
        for _ in 0..4 {
            rebuild_shadows(
                &mut lives,
                &checkpoint.targets,
                &cache,
                super::super::model::PREFETCH_WORK,
                &mut cursor,
            )
            .unwrap();
        }
        rebuild_shadows(
            &mut lives,
            &checkpoint.targets,
            &cache,
            super::super::model::PREFETCH_WORK,
            &mut cursor,
        )
        .unwrap();
        assert!(lives.iter().all(|live| !live.dirty && !live.shadow.is_empty()));
        for live in &mut lives {
            live.dirty = true;
        }
        cursor = 0;
        rebuild_shadows(&mut lives, &checkpoint.targets, &cache, 1, &mut cursor).unwrap();
        assert!(lives.iter().all(|live| live.dirty));
        assert!(lives.iter().all(|live| !live.shadow.is_empty()));
        assert_eq!(cursor, 1);
        let mut requests = BTreeMap::new();
        for (live, target) in lives.iter_mut().zip(&checkpoint.targets) {
            live.refresh_requests(target, &cache, &BTreeMap::new(), &mut requests);
        }
        assert_eq!(requests[root].len(), lives.len());
        assert!(requests[root].iter().all(|request| request.predicted));
        rebuild_shadows(
            &mut lives,
            &checkpoint.targets,
            &cache,
            super::super::model::PREFETCH_WORK,
            &mut cursor,
        )
        .unwrap();
        assert!(!lives[1].dirty);

        lives.truncate(2);
        let work = lives[0]
            .tree
            .prefetch_report_borrowed(
                checkpoint.targets[0].definition.borrowed_lines(),
                &cache,
                false,
                super::super::model::PREFETCH_WORK,
            )
            .unwrap()
            .work;
        assert!(work > 1);
        for live in &mut lives {
            live.dirty = true;
            live.shadow.clear();
        }
        cursor = 0;
        rebuild_shadows(&mut lives, &checkpoint.targets, &cache, 2 * work - 1, &mut cursor)
            .unwrap();
        assert_eq!(cursor, 1);
        assert!(lives[1].shadow.is_empty());
        lives[0].dirty = true;
        rebuild_shadows(&mut lives, &checkpoint.targets, &cache, 2 * work - 1, &mut cursor)
            .unwrap();
        assert!(!lives[1].dirty);
        assert!(!lives[1].shadow.is_empty());
    }

    #[test]
    fn prefetch_stats_survive_shrink_and_shared_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefetch_stats.json");
        let key = "4k4/9/9/9/9/9/9/9/4K4 b -".to_owned();
        let def = super::super::model::TreeParams {
            skip: None,
            out: dir.path().join("tree"),
            depth: 0,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            own: "b".into(),
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            extra: vec![],
            draw: 0,
            draw_black: None,
            draw_white: None,
            multipv: None,
            nodes: None,
            preferred_fingerprint: None,
            require_condition: false,
        };
        let mut tree = Tree::build(def.clone(), &[(key.clone(), 1, vec![])]).unwrap();
        let prefetched = BTreeSet::from([key.clone(), "unused".into()]);
        let mut stats = PrefetchStats::load(&path).unwrap();
        assert!(stats.mark(&tree, &prefetched));
        tree.shrink();
        assert!(!stats.mark(&tree, &prefetched));
        let next = Tree::build(def, &[(key.clone(), 1, vec![])]).unwrap();
        assert!(!stats.mark(&next, &prefetched));
        stats.stopped.insert(StopReason::Preempt, 2);
        stats.discarded = 0.3;
        stats.save(&path).unwrap();
        let restored = PrefetchStats::load(&path).unwrap();
        assert_eq!(restored.used, BTreeSet::from([key]));
        assert_eq!(restored.stopped[&StopReason::Preempt], 2);
        assert_eq!(restored.discarded, 0.3);
    }

    #[test]
    fn group_only_change_keeps_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 11";
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let first = format!("{}\n", json!({"id":"t","root":root,"own":"b","depth":1}));
        let (checkpoint, built) = Checkpoint::new(dir.path().join("trees"), "fp".into()).apply(
            first.as_bytes(),
            &defaults,
            &Sha256::new(),
            &[],
        );
        assert_eq!(built.len(), 1);
        let second = format!(
            "{}\n",
            json!({"id":"t","root":root,"own":"b","depth":1,"priority":5,"group":"g"})
        );
        let (checkpoint, built) =
            checkpoint.apply(second.as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(checkpoint.rejected.is_empty() && built.is_empty());
        assert_eq!((checkpoint.targets[0].generation, checkpoint.targets[0].priority), (1, 5));
    }

    #[test]
    fn old_checkpoint_priority_only_change_keeps_generation() {
        let dir = tempfile::tempdir().unwrap();
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 3,
            nodes: 100,
        };
        let line = json!({"id":"t","root":"startpos","own":"b","depth":1});
        let (checkpoint, built) = Checkpoint::new(dir.path().join("trees"), "fp".into()).apply(
            format!("{line}\n").as_bytes(),
            &defaults,
            &Sha256::new(),
            &[],
        );
        assert_eq!(built.len(), 1);
        let mut old = serde_json::to_value(checkpoint).unwrap();
        for target in old["targets"].as_array_mut().unwrap() {
            target["definition"].as_object_mut().unwrap().remove("multipv");
            target["definition"].as_object_mut().unwrap().remove("nodes");
        }
        let checkpoint: Checkpoint = serde_json::from_value(old).unwrap();
        let mut next = line;
        next["priority"] = 5.into();
        let (checkpoint, built) =
            checkpoint.apply(format!("{next}\n").as_bytes(), &defaults, &Sha256::new(), &[]);
        assert!(built.is_empty());
        assert!(checkpoint.rejected.is_empty());
        assert_eq!((checkpoint.targets[0].generation, checkpoint.targets[0].priority), (1, 5));
    }

    #[test]
    fn fixed_readings_preserve_normal_dispatch_across_shared_trees() {
        let dir = tempfile::tempdir().unwrap();
        let root = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let chunk = format!(
            "{}\n{}\n",
            json!({"id":"low","root":format!("sfen {root} 11"),"own":"b","depth":1,"priority":10}),
            json!({"id":"high","root":format!("sfen {root} 21"),"own":"b","depth":1,"priority":1})
        );
        let defaults = Defaults {
            skip: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            multipv: 1,
            nodes: 100,
        };
        let (checkpoint, built) = Checkpoint::new(dir.path().join("trees"), "fp".into()).apply(
            chunk.as_bytes(),
            &defaults,
            &Sha256::new(),
            &[],
        );
        assert!(checkpoint.rejected.is_empty());
        let mut trees: Vec<_> = built.into_iter().map(|(_, tree)| tree).collect();
        let mut cache = BTreeMap::new();
        let queue = |trees: &mut Vec<Tree>,
                     cache: &BTreeMap<String, Reading>,
                     running: &BTreeSet<String>| {
            let missing: Vec<_> =
                trees.iter_mut().map(|tree| tree.advance(cache).unwrap()).collect();
            reading_queue(
                trees.iter().zip(&checkpoint.targets).zip(missing).map(
                    |((tree, target), missing)| Demand {
                        priority: target.priority,
                        order: target.order,
                        missing,
                        ply: &tree.ply,
                    },
                ),
                running,
            )
        };
        assert_eq!(queue(&mut trees, &cache, &BTreeSet::new()), [(root.into(), 21)]);
        assert!(queue(&mut trees, &cache, &BTreeSet::from([root.into()])).is_empty());
        cache.insert(
            root.into(),
            Reading {
                skipped: None,
                forced_move: None,
                tag: "fixed".into(),
                key: root.into(),
                ply: 21,
                time_limit_ms: None,
                nodes_limit: Some(100),
                nodes: Some(100),
                sec: 1.0,
                threads: 1,
                hash: 16,
                draw: BTreeMap::new(),
                bestmove: "5i4i".into(),
                multipv: vec![Pv {
                    mv: "5i4i".into(),
                    cp: 10,
                    depth: 8,
                }],
            },
        );
        let child = super::super::model::child(root, "5i4i").unwrap();
        assert_eq!(queue(&mut trees, &cache, &BTreeSet::new()), [(child.clone(), 22)]);
        let mut reading = cache[root].clone();
        reading.key = child.clone();
        reading.ply = 22;
        reading.bestmove = "resign".into();
        reading.multipv.clear();
        cache.insert(child, reading);
        assert!(queue(&mut trees, &cache, &BTreeSet::new()).is_empty());
        assert!(trees.iter().all(|tree| tree.finished && tree.nodes.len() == 2));
    }

    #[test]
    fn preemption_stops_plain_prefetch_first_and_urgent_only_for_waiting_at_its_priority() {
        // 本来の列は優先度 0 が 1 件と 10 が 2 件。空きは無い。
        let waiting = [0, 10, 10];
        let urgent = vec![
            (1, 0.1, 5, Some(5)),
            (2, 0.2, 5, Some(5)),
            (3, 0.05, 5, Some(5)),
        ];
        assert_eq!(preempt_victims(urgent.clone(), &waiting, 0, 0.25), [3]);
        // 普通の先読みがあれば、そちらから止める。
        let mut mixed = urgent.clone();
        mixed.push((4, 0.2, 10, None));
        assert_eq!(preempt_victims(mixed, &waiting, 0, 0.25), [4]);
        // 空きが優先度 0 の分を賄うなら、優先の先読みは止めない。
        assert!(preempt_victims(urgent.clone(), &waiting, 1, 0.25).is_empty());
        // 優先の先読みどうしでは、優先度の大きい木の読みから止める。
        let two = vec![(1, 0.05, 0, Some(0)), (2, 0.1, 5, Some(5))];
        assert_eq!(preempt_victims(two, &waiting, 0, 0.25), [2]);
        // 進みが線を越えた読みは止めない。
        assert!(preempt_victims(vec![(1, 0.3, 5, Some(5))], &waiting, 0, 0.25).is_empty());
    }

    #[test]
    fn urgent_ranks_take_the_minimum_over_prioritized_trees_only() {
        let candidate = |key: &str, level, ply| PrefetchCandidate {
            key: key.into(),
            level,
            ply,
        };
        let a = [candidate("x", 2, 30), candidate("y", 1, 20)];
        let b = [candidate("x", 1, 25)];
        let ranks = urgent_ranks([(5, 2, &a[..]), (3, 7, &b[..])]);
        assert_eq!(ranks["x"], (3, 7, 1, 25));
        assert_eq!(ranks["y"], (5, 2, 1, 20));
        assert_eq!(ranks.len(), 2);
    }

    #[test]
    fn reading_queue_preserves_first_ply_on_equal_rank() {
        let first = BTreeMap::from([("shared".into(), 19)]);
        let second = BTreeMap::from([("shared".into(), 3)]);
        let demands = [&first, &second].map(|ply| Demand {
            priority: 2,
            order: 7,
            missing: vec![("shared".into(), 1)],
            ply,
        });
        assert_eq!(reading_queue(demands, &BTreeSet::new()), [("shared".into(), 19)]);
    }

    #[test]
    fn reading_queue_orders_equal_ranks_by_key_and_excludes_running() {
        let ply = BTreeMap::from([("c".into(), 3), ("a".into(), 9), ("b".into(), 1)]);
        let demand = Demand {
            priority: 2,
            order: 7,
            missing: vec![("c".into(), 1), ("a".into(), 1), ("b".into(), 1)],
            ply: &ply,
        };
        assert_eq!(
            reading_queue([demand], &BTreeSet::from(["b".into()])),
            [("a".into(), 9), ("c".into(), 3)]
        );
    }

    #[test]
    fn reading_queue_merges_by_priority_order_then_depth() {
        let first = BTreeMap::from([("p".into(), 10), ("o".into(), 11), ("d".into(), 12)]);
        let second = BTreeMap::from([("p".into(), 20), ("o".into(), 21), ("d".into(), 22)]);
        let demands = vec![
            Demand {
                priority: 2,
                order: 0,
                missing: vec![("p".into(), 0)],
                ply: &first,
            },
            Demand {
                priority: 1,
                order: 9,
                missing: vec![("p".into(), 9)],
                ply: &second,
            },
            Demand {
                priority: 1,
                order: 8,
                missing: vec![("o".into(), 0)],
                ply: &first,
            },
            Demand {
                priority: 1,
                order: 7,
                missing: vec![("o".into(), 9)],
                ply: &second,
            },
            Demand {
                priority: 1,
                order: 7,
                missing: vec![("d".into(), 8)],
                ply: &first,
            },
            Demand {
                priority: 1,
                order: 7,
                missing: vec![("d".into(), 2)],
                ply: &second,
            },
        ];
        assert_eq!(
            reading_queue(demands, &BTreeSet::new()),
            [("d".into(), 22), ("o".into(), 21), ("p".into(), 20)]
        );
    }

    #[test]
    fn trace_buffer_drops_the_search_once_over_the_limit() {
        let mut buffer = TraceBuffer::new(10);
        assert!(!buffer.push("info 12345"));
        assert_eq!(buffer.lines, ["info 12345"]);
        assert!(buffer.push("i"));
        assert!(buffer.overflowed && buffer.lines.is_empty());
        assert!(!buffer.push("i"));
        assert!(buffer.lines.is_empty());
    }

    #[test]
    fn trace_after_failed_write_starts_on_a_new_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.jsonl");
        std::fs::write(&path, "{\"key\":\"tor").unwrap();
        let mut log = TraceLog {
            dir: dir.path().to_owned(),
            path: path.clone(),
            file: None,
            torn: true,
        };
        log.append(&json!({"key": "a"})).unwrap();
        log.append(&json!({"key": "b"})).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines, ["{\"key\":\"tor", "{\"key\":\"a\"}", "{\"key\":\"b\"}"]);
    }

    #[test]
    fn input_verification_covers_directory_members_and_explicit_spsa() {
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("engine");
        let model = dir.path().join("model");
        let params = dir.path().join("explicit.params");
        std::fs::write(&engine, "engine").unwrap();
        std::fs::create_dir(&model).unwrap();
        let weights = model.join("nn.bin");
        std::fs::write(&weights, "weights").unwrap();
        std::fs::write(&params, "params").unwrap();
        let args = super::super::ReadingArgs {
            engine,
            engine_options: vec![
                format!("EvalDir={}", model.display()),
                format!("SPSAParamsFile={}", params.display()),
            ],
            nodes: 100,
            multipv: 1,
            hash: 16,
            threads: 1,
        };
        let settings = Settings::new(&args).unwrap();
        verify_inputs(&args, &settings).unwrap();
        for path in [&weights, &params] {
            let original = std::fs::read(path).unwrap();
            std::fs::write(path, "changed").unwrap();
            assert!(verify_inputs(&args, &settings).unwrap_err().is::<InputsChanged>());
            std::fs::remove_file(path).unwrap();
            assert!(verify_inputs(&args, &settings).unwrap_err().is::<InputsChanged>());
            std::fs::write(path, original).unwrap();
            verify_inputs(&args, &settings).unwrap();
        }
        std::fs::write(model.join("new.bin"), "new").unwrap();
        assert!(verify_inputs(&args, &settings).unwrap_err().is::<InputsChanged>());
        std::fs::remove_file(model.join("new.bin")).unwrap();
        verify_inputs(&args, &settings).unwrap();
        assert_eq!(Settings::new(&args).unwrap().fingerprint, settings.fingerprint);
    }

    #[test]
    fn completed_job_clears_restart_before_done_is_received() {
        let control = Arc::new(Mutex::new(Restart {
            key: Some("first".into()),
            requested: true,
            ..Restart::default()
        }));
        let (tx, rx) = mpsc::channel();
        let worker_control = control.clone();
        let thread = thread::spawn(move || {
            let mut state = worker_control.lock().unwrap();
            let explicit = state.finish();
            drop(state);
            tx.send(explicit).unwrap();
        });
        thread.join().unwrap();
        {
            let mut state = control.lock().unwrap();
            assert!(state.key.is_none());
            assert!(!state.request());
            assert!(!state.requested);
            // Done が未受信でも次の局面に再起動要求を持ち越さない。
            *state = Restart {
                key: Some("second".into()),
                requested: false,
                ..Restart::default()
            };
        }
        assert!(rx.recv().unwrap());
        assert!(!control.lock().unwrap().requested);
    }
}
