//! 状態ファイル (`--job-status-file`) の書き手と、停止要求ファイル (`--job-stop-file`) の見張り。
//!
//! どちらも指定が無ければ何もしない。指定があるときだけ見張りのスレッドを 1 本立て、
//! 進みは登録された `ProgressBar` か数値を書くときに読むので、ツールの処理ループには
//! 負荷を足さない。

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use indicatif::ProgressBar;
use serde::Serialize;

use super::JobArgs;

/// 状態ファイルの形式の番号。
pub const STATUS_SCHEMA: u32 = 1;

/// `artifacts` に載せる件数の上限。
pub const MAX_ARTIFACTS: usize = 50;

/// 停止要求ファイルと停止フラグを見る間隔。
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// 定期の書き出しの間隔。
const WRITE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Starting,
    Running,
    Stopping,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 目的を達した。
    Completed,
    /// 停止要求か Ctrl-C を受け、未完了のまま穏やかに止まった。
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressUnit {
    Games,
    Records,
    Files,
    Chunks,
    Positions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRole {
    Output,
    GameRecords,
    Report,
    Log,
    /// 書きかけの出力。
    Partial,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Artifact {
    pub role: ArtifactRole,
    pub path: String,
    /// そのファイル・ディレクトリが、使える形で確定しているか。
    pub complete: bool,
}

impl Artifact {
    pub fn new(role: ArtifactRole, path: &Path, complete: bool) -> Self {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        Self {
            role,
            path: absolute.to_string_lossy().into_owned(),
            complete,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Phase {
    pub id: String,
    pub label: String,
    /// 1 始まり。
    pub index: u32,
    pub count: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Progress {
    pub completed: u64,
    pub total: Option<u64>,
    pub skipped: u64,
    pub unit: ProgressUnit,
    pub rate: Option<f64>,
    pub eta_secs: Option<u64>,
}

/// 状態ファイルの JSON。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StatusFile {
    pub schema: u32,
    pub seq: u64,
    pub tool: String,
    pub pid: u32,
    pub state: JobState,
    pub outcome: Option<Outcome>,
    pub error: Option<String>,
    pub phase: Option<Phase>,
    pub progress: Option<Progress>,
    pub current: Option<String>,
    pub message: Option<String>,
    pub metrics: BTreeMap<String, f64>,
    pub artifacts: Vec<Artifact>,
    pub resumable: bool,
    pub updated_at: String,
}

/// 既存の停止フラグ。停止要求ファイルを受け付けたときに立てる。
#[derive(Clone)]
pub enum StopFlag {
    Static(&'static AtomicBool),
    Shared(Arc<AtomicBool>),
}

impl StopFlag {
    fn get(&self) -> &AtomicBool {
        match self {
            Self::Static(flag) => flag,
            Self::Shared(flag) => flag,
        }
    }
}

impl From<&'static AtomicBool> for StopFlag {
    fn from(flag: &'static AtomicBool) -> Self {
        Self::Static(flag)
    }
}

impl From<Arc<AtomicBool>> for StopFlag {
    fn from(flag: Arc<AtomicBool>) -> Self {
        Self::Shared(flag)
    }
}

enum ProgressSource {
    None,
    Bar(ProgressBar),
    Manual { completed: u64, total: Option<u64> },
}

struct Fields {
    seq: u64,
    state: JobState,
    outcome: Option<Outcome>,
    error: Option<String>,
    phase: Option<Phase>,
    source: ProgressSource,
    unit: ProgressUnit,
    skipped: u64,
    progress_started: Instant,
    current: Option<String>,
    message: Option<String>,
    metrics: BTreeMap<String, f64>,
    artifacts: Vec<Artifact>,
    resumable: bool,
    stop_flag: Option<StopFlag>,
    stop_file_seen: bool,
    last_written: Option<StatusFile>,
}

struct Inner {
    tool: String,
    status_path: Option<PathBuf>,
    stop_path: Option<PathBuf>,
    fields: Mutex<Fields>,
    stop_requested: AtomicBool,
    warned: AtomicBool,
}

/// ジョブの状態の報告先。`Clone` した全部が同じ状態を指す。
///
/// 状態ファイルも停止要求ファイルも指定されていなければ、どの操作も何もしない。
#[derive(Clone)]
pub struct Job {
    inner: Option<Arc<Inner>>,
}

impl Job {
    /// 何も報告しない `Job`。
    pub fn disabled() -> Self {
        Self { inner: None }
    }

    /// 指定があれば `starting` を書き、見張りを始める。
    pub fn start(tool: &str, args: &JobArgs) -> Self {
        if args.job_status_file.is_none() && args.job_stop_file.is_none() {
            return Self::disabled();
        }
        let inner = Arc::new(Inner {
            tool: tool.to_string(),
            status_path: args.job_status_file.clone(),
            stop_path: args.job_stop_file.clone(),
            fields: Mutex::new(Fields {
                seq: 0,
                state: JobState::Starting,
                outcome: None,
                error: None,
                phase: None,
                source: ProgressSource::None,
                unit: ProgressUnit::Records,
                skipped: 0,
                progress_started: Instant::now(),
                current: None,
                message: None,
                metrics: BTreeMap::new(),
                artifacts: Vec::new(),
                resumable: false,
                stop_flag: None,
                stop_file_seen: false,
                last_written: None,
            }),
            stop_requested: AtomicBool::new(false),
            warned: AtomicBool::new(false),
        });
        inner.write(&mut inner.lock(), true);
        let weak = Arc::downgrade(&inner);
        let spawned = std::thread::Builder::new()
            .name("job-status".to_string())
            .spawn(move || monitor(weak));
        if let Err(error) = spawned {
            inner.warn_once(&format!("failed to start the job status thread: {error}"));
        }
        Self { inner: Some(inner) }
    }

    fn update(&self, immediate: bool, apply: impl FnOnce(&mut Fields)) {
        let Some(inner) = &self.inner else {
            return;
        };
        let mut fields = inner.lock();
        if fields.state == JobState::Finished {
            return;
        }
        apply(&mut fields);
        if immediate {
            inner.write(&mut fields, true);
        }
    }

    /// 停止要求ファイルを受け付けたときに立てるフラグをつなぐ。
    ///
    /// フラグが別の経路 (Ctrl-C) で立ったときも `stopping` を書く。
    pub fn bind_stop_flag(&self, flag: impl Into<StopFlag>) {
        let flag = flag.into();
        if let Some(inner) = &self.inner
            && inner.stop_requested.load(Ordering::SeqCst)
        {
            flag.get().store(true, Ordering::SeqCst);
        }
        self.update(false, |fields| fields.stop_flag = Some(flag));
    }

    /// 停止要求ファイルを受け付けたか。停止フラグを持たないツールが区切りで見る。
    pub fn stop_requested(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.stop_requested.load(Ordering::SeqCst))
    }

    /// 段を切り替える。進みは消え、すぐ書く。
    pub fn set_phase(&self, id: &str, label: &str, index: u32, count: Option<u32>) {
        self.update(true, |fields| {
            if fields.state == JobState::Starting {
                fields.state = JobState::Running;
            }
            fields.phase = Some(Phase {
                id: id.to_string(),
                label: label.to_string(),
                index,
                count,
            });
            fields.source = ProgressSource::None;
            fields.skipped = 0;
            fields.progress_started = Instant::now();
            fields.current = None;
        });
    }

    /// 今の段の進みを `bar` の位置と長さから読むようにする。
    pub fn track_bar(&self, bar: &ProgressBar, unit: ProgressUnit) {
        self.update(false, |fields| {
            fields.source = ProgressSource::Bar(bar.clone());
            fields.unit = unit;
            fields.progress_started = Instant::now();
        });
    }

    /// 今の段の進みを数値で置く。
    pub fn set_progress(&self, completed: u64, total: Option<u64>, unit: ProgressUnit) {
        self.update(false, |fields| {
            if !matches!(fields.source, ProgressSource::Manual { .. }) {
                fields.progress_started = Instant::now();
            }
            fields.source = ProgressSource::Manual { completed, total };
            fields.unit = unit;
        });
    }

    /// 済みとして飛ばした分 (`completed` に含まれる)。速さの計算から除く。
    pub fn set_skipped(&self, skipped: u64) {
        self.update(false, |fields| fields.skipped = skipped);
    }

    pub fn set_current(&self, current: Option<String>) {
        self.update(false, |fields| fields.current = current);
    }

    pub fn set_message(&self, message: Option<String>) {
        self.update(false, |fields| fields.message = message);
    }

    pub fn set_metric(&self, name: &str, value: f64) {
        self.update(false, |fields| {
            fields.metrics.insert(name.to_string(), value);
        });
    }

    /// 成果物の一覧を置き換える。上限を超えた分は載せない。
    pub fn set_artifacts(&self, mut artifacts: Vec<Artifact>) {
        artifacts.truncate(MAX_ARTIFACTS);
        self.update(false, |fields| fields.artifacts = artifacts);
    }

    pub fn set_resumable(&self, resumable: bool) {
        self.update(false, |fields| fields.resumable = resumable);
    }

    /// 終わり方を確定して最後の 1 回を書く。2 回目以降は何もしない。
    pub fn finish(&self, outcome: Outcome, error: Option<String>) {
        self.update(true, |fields| {
            fields.state = JobState::Finished;
            fields.outcome = Some(outcome);
            fields.error = error;
        });
    }

    /// `result` から終わり方を決めて [`Self::finish`] を呼ぶ。`Err` は `failed`。
    pub fn finish_with<E: std::fmt::Display>(&self, result: &Result<Outcome, E>) {
        match result {
            Ok(outcome) => self.finish(*outcome, None),
            Err(error) => self.finish(Outcome::Failed, Some(one_line(&format!("{error:#}")))),
        }
    }
}

fn one_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_string()
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Fields> {
        self.fields.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn warn_once(&self, message: &str) {
        if !self.warned.swap(true, Ordering::SeqCst) {
            eprintln!("warning: {message}");
        }
    }

    fn snapshot(&self, fields: &Fields) -> StatusFile {
        let position = match &fields.source {
            ProgressSource::None => None,
            ProgressSource::Bar(bar) => Some((bar.position(), bar.length())),
            ProgressSource::Manual { completed, total } => Some((*completed, *total)),
        };
        let progress = position.map(|(completed, total)| {
            let elapsed = fields.progress_started.elapsed().as_secs_f64();
            let advanced = completed.saturating_sub(fields.skipped);
            let rate = (elapsed > 0.0 && advanced > 0).then(|| advanced as f64 / elapsed);
            let eta_secs = match (rate, total) {
                (Some(rate), Some(total)) => {
                    Some((total.saturating_sub(completed) as f64 / rate).ceil() as u64)
                }
                _ => None,
            };
            Progress {
                completed,
                total,
                skipped: fields.skipped,
                unit: fields.unit,
                rate,
                eta_secs,
            }
        });
        StatusFile {
            schema: STATUS_SCHEMA,
            seq: fields.seq,
            tool: self.tool.clone(),
            pid: std::process::id(),
            state: fields.state,
            outcome: fields.outcome,
            error: fields.error.clone(),
            phase: fields.phase.clone(),
            progress,
            current: fields.current.clone(),
            message: fields.message.clone(),
            metrics: fields.metrics.clone(),
            artifacts: fields.artifacts.clone(),
            resumable: fields.resumable,
            updated_at: String::new(),
        }
    }

    /// `force` でなければ、前に書いた内容から変わったときだけ書く。
    fn write(&self, fields: &mut Fields, force: bool) {
        let Some(path) = &self.status_path else {
            return;
        };
        let mut status = self.snapshot(fields);
        if !force && fields.last_written.as_ref().is_some_and(|last| same_content(last, &status)) {
            return;
        }
        fields.seq += 1;
        status.seq = fields.seq;
        status.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        if let Err(error) = write_replacing(path, &status) {
            self.warn_once(&format!(
                "failed to write the job status file {}: {error}",
                path.display()
            ));
        }
        fields.last_written = Some(status);
    }

    /// 停止要求ファイルと停止フラグを見て、止まり始めたら `stopping` を書く。
    fn poll_stop(&self) {
        let mut fields = self.lock();
        if fields.state == JobState::Finished {
            return;
        }
        if !fields.stop_file_seen
            && let Some(path) = &self.stop_path
            && path.exists()
        {
            fields.stop_file_seen = true;
            self.stop_requested.store(true, Ordering::SeqCst);
            eprintln!("\nStop requested by {}", path.display());
            if let Some(flag) = &fields.stop_flag {
                flag.get().store(true, Ordering::SeqCst);
            }
        }
        let flagged =
            fields.stop_flag.as_ref().is_some_and(|flag| flag.get().load(Ordering::SeqCst));
        if (flagged || fields.stop_file_seen) && fields.state != JobState::Stopping {
            fields.state = JobState::Stopping;
            self.write(&mut fields, true);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let mut fields = self.lock();
        if fields.state != JobState::Finished {
            fields.state = JobState::Finished;
            fields.outcome = Some(Outcome::Failed);
            fields.error = Some("the tool ended without reporting an outcome".to_string());
            self.write(&mut fields, true);
        }
    }
}

fn monitor(inner: Weak<Inner>) {
    let mut last_write = Instant::now();
    loop {
        std::thread::sleep(POLL_INTERVAL);
        let Some(inner) = inner.upgrade() else {
            return;
        };
        inner.poll_stop();
        if last_write.elapsed() >= WRITE_INTERVAL {
            last_write = Instant::now();
            let mut fields = inner.lock();
            if fields.state == JobState::Finished {
                return;
            }
            inner.write(&mut fields, false);
        }
    }
}

fn same_content(last: &StatusFile, next: &StatusFile) -> bool {
    let strip = |status: &StatusFile| {
        let mut status = status.clone();
        status.seq = 0;
        status.updated_at.clear();
        if let Some(progress) = &mut status.progress {
            progress.rate = None;
            progress.eta_secs = None;
        }
        status
    };
    strip(last) == strip(next)
}

#[cfg(windows)]
const REPLACE_ATTEMPTS: u32 = 5;
#[cfg(not(windows))]
const REPLACE_ATTEMPTS: u32 = 1;
const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(20);

/// 読み手がファイルを開いている間の置き換えの失敗 (Windows の共有違反) を、短く待ってやり直す。
fn retry_replace(
    attempts: u32,
    delay: Duration,
    mut replace: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut attempt = 1;
    loop {
        match replace() {
            Ok(()) => return Ok(()),
            Err(error) if attempt >= attempts => return Err(error),
            Err(_) => {
                attempt += 1;
                std::thread::sleep(delay);
            }
        }
    }
}

/// 同じディレクトリの一時ファイルに書いてから rename で置き換える。失敗したら古いファイルを残す。
fn write_replacing(path: &Path, status: &StatusFile) -> std::io::Result<()> {
    let json = serde_json::to_vec(status).map_err(std::io::Error::other)?;
    let mut temp_name = path.file_name().unwrap_or_default().to_os_string();
    temp_name.push(format!(".tmp.{}", std::process::id()));
    let temp_path = path.with_file_name(temp_name);
    let result = (|| {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(&json)?;
        file.write_all(b"\n")?;
        drop(file);
        retry_replace(REPLACE_ATTEMPTS, REPLACE_RETRY_DELAY, || std::fs::rename(&temp_path, path))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn wait_for(path: &Path, what: &str, pred: impl Fn(&serde_json::Value) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if path.exists() && pred(&read(path)) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn job_args(status: Option<&Path>, stop: Option<&Path>) -> JobArgs {
        JobArgs {
            job_status_file: status.map(Path::to_path_buf),
            job_stop_file: stop.map(Path::to_path_buf),
            ..JobArgs::default()
        }
    }

    #[test]
    fn disabled_without_job_files() {
        let job = Job::start("t", &JobArgs::default());
        assert!(job.inner.is_none());
        job.set_phase("a", "A", 1, None);
        job.finish(Outcome::Completed, None);
        assert!(!job.stop_requested());
    }

    #[test]
    fn writes_start_phase_and_finish_with_all_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("shuffle_psv", &job_args(Some(&path), None));
        let first = read(&path);
        assert_eq!(first["schema"], 1);
        assert_eq!(first["seq"], 1);
        assert_eq!(first["state"], "starting");
        assert_eq!(first["tool"], "shuffle_psv");
        assert_eq!(first["pid"], std::process::id());
        for key in [
            "outcome",
            "error",
            "phase",
            "progress",
            "current",
            "message",
            "metrics",
            "artifacts",
            "resumable",
            "updated_at",
        ] {
            assert!(first.get(key).is_some(), "{key}");
        }
        assert!(first["updated_at"].as_str().unwrap().ends_with('Z'));

        job.set_progress(3, Some(10), ProgressUnit::Records);
        job.set_phase("write", "書き出し", 2, Some(2));
        let second = read(&path);
        assert_eq!(second["seq"], 2);
        assert_eq!(second["state"], "running");
        assert_eq!(second["phase"]["id"], "write");
        assert_eq!(second["phase"]["count"], 2);
        assert!(second["progress"].is_null());

        job.set_progress(10, Some(10), ProgressUnit::Chunks);
        job.set_metric("sprt_llr", 1.5);
        job.set_artifacts(vec![Artifact::new(ArtifactRole::Output, &path, true)]);
        job.finish(Outcome::Completed, None);
        let last = read(&path);
        assert_eq!(last["seq"], 3);
        assert_eq!(last["state"], "finished");
        assert_eq!(last["outcome"], "completed");
        assert_eq!(last["progress"]["completed"], 10);
        assert_eq!(last["progress"]["unit"], "chunks");
        assert_eq!(last["metrics"]["sprt_llr"], 1.5);
        assert_eq!(last["artifacts"][0]["role"], "output");
        assert_eq!(last["artifacts"][0]["complete"], true);

        job.finish(Outcome::Failed, Some("late".to_string()));
        assert_eq!(read(&path)["outcome"], "completed");
    }

    #[test]
    fn periodic_writes_are_throttled_and_skip_unchanged_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        job.set_phase("p", "P", 1, Some(1));
        for completed in 0..1000 {
            job.set_progress(completed, Some(1000), ProgressUnit::Records);
        }
        assert!(
            read(&path)["seq"].as_u64().unwrap() <= 3,
            "set_progress must not write by itself"
        );
        wait_for(&path, "periodic write", |status| status["progress"]["completed"] == 999);
        let seq = read(&path)["seq"].as_u64().unwrap();
        assert!(seq <= 4, "seq {seq}");
        std::thread::sleep(WRITE_INTERVAL * 2 + POLL_INTERVAL);
        assert_eq!(read(&path)["seq"], seq, "unchanged content must not be rewritten");
        job.finish(Outcome::Completed, None);
    }

    #[test]
    fn hidden_progress_bar_is_tracked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        let bar = ProgressBar::hidden();
        bar.set_length(8);
        job.set_phase("p", "P", 1, None);
        job.track_bar(&bar, ProgressUnit::Records);
        bar.inc(5);
        job.finish(Outcome::Stopped, None);
        let status = read(&path);
        assert_eq!(status["outcome"], "stopped");
        assert_eq!(status["progress"]["completed"], 5);
        assert_eq!(status["progress"]["total"], 8);
        assert_eq!(status["progress"]["unit"], "records");
    }

    #[test]
    fn stop_file_sets_flag_once_and_marks_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let stop = dir.path().join("stop");
        let job = Job::start("t", &job_args(Some(&path), Some(&stop)));
        let flag = Arc::new(AtomicBool::new(false));
        job.bind_stop_flag(flag.clone());
        job.set_phase("p", "P", 1, None);
        assert!(!job.stop_requested());

        std::fs::write(&stop, b"").unwrap();
        wait_for(&path, "stopping", |status| status["state"] == "stopping");
        assert!(flag.load(Ordering::SeqCst));
        assert!(job.stop_requested());

        flag.store(false, Ordering::SeqCst);
        std::thread::sleep(POLL_INTERVAL * 4);
        assert!(!flag.load(Ordering::SeqCst), "a remaining stop file must not request again");
        job.finish(Outcome::Stopped, None);
        assert_eq!(read(&path)["state"], "finished");
    }

    #[test]
    fn flag_raised_elsewhere_marks_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        let flag = Arc::new(AtomicBool::new(false));
        job.bind_stop_flag(flag.clone());
        flag.store(true, Ordering::SeqCst);
        wait_for(&path, "stopping", |status| status["state"] == "stopping");
        assert!(!job.stop_requested());
        job.finish(Outcome::Completed, None);
    }

    #[test]
    fn stop_file_seen_before_binding_raises_flag_on_bind() {
        let dir = tempfile::tempdir().unwrap();
        let stop = dir.path().join("stop");
        std::fs::write(&stop, b"").unwrap();
        let job = Job::start("t", &job_args(None, Some(&stop)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !job.stop_requested() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let flag = Arc::new(AtomicBool::new(false));
        job.bind_stop_flag(flag.clone());
        assert!(flag.load(Ordering::SeqCst));
    }

    #[test]
    fn unwritable_status_file_does_not_fail_the_job() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-dir").join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        job.set_phase("p", "P", 1, None);
        job.finish(Outcome::Completed, None);
        assert!(!path.exists());
    }

    #[test]
    fn dropping_without_finish_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        job.set_phase("p", "P", 1, None);
        drop(job);
        wait_for(&path, "failed", |status| status["outcome"] == "failed");
        assert!(read(&path)["error"].is_string());
    }

    #[test]
    fn finish_with_maps_errors_to_failed_single_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        let result: Result<Outcome, anyhow::Error> =
            Err(anyhow::anyhow!("inner\nsecond line").context("outer"));
        job.finish_with(&result);
        let status = read(&path);
        assert_eq!(status["outcome"], "failed");
        assert_eq!(status["error"], "outer: inner");
    }

    #[test]
    fn replace_is_retried_then_gives_up() {
        let mut calls = 0;
        let result = retry_replace(3, Duration::ZERO, || {
            calls += 1;
            if calls < 3 {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls, 3);

        let mut calls = 0;
        let result = retry_replace(3, Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert!(result.is_err());
        assert_eq!(calls, 3);
    }

    #[test]
    fn failed_replace_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        let job = Job::start("t", &job_args(Some(&path), None));
        let before = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), &before).unwrap();
        job.set_phase("p", "P", 1, None);
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        job.finish(Outcome::Completed, None);
    }
}
