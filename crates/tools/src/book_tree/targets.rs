//! 読む対象のキュー (`<state>/targets.jsonl`) の行と、serve のチェックポイント・状態の形。

use super::model::{GameLine, Tree, TreeParams, child, side};
use crate::book_db::{parse_position_line, strip_ply};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub(super) const QUEUE: &str = "targets.jsonl";
pub(super) const QUEUE_LOCK: &str = "targets.lock";
pub(super) const CHECKPOINT: &str = "accepted.json";
pub(super) const STATUS_FILE: &str = "targets.status.json";
pub(super) const RUN_DIR: &str = "run";
/// 出力の根に置く serve の lock。id は `.` を含まないので対象の dir と重ならない。
pub(super) const OUT_ROOT_LOCK: &str = "serve.lock";
const CHECKPOINT_VERSION: &str = "book-tree-queue-v1";
pub(super) const DEFAULT_PRIORITY: u32 = 100;
pub(super) const MAX_PRIORITY: u32 = 1_000_000;
pub(super) const MAX_DEPTH: usize = 20;
pub(super) const MAX_EXTRA: usize = 8;
pub(super) const MAX_GROUP: usize = 128;

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn is_one(value: &usize) -> bool {
    *value == 1
}

pub(super) fn default_extend_rounds() -> usize {
    1
}

pub(super) fn default_stop_run() -> usize {
    1
}

pub(super) const MAX_STOP_RUN: usize = 10;

/// 伸ばし方の値。書かない項目は serve の既定で解決する。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Opts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opp_n: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multipv: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_condition: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_run: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extend: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extend_rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw: Option<i32>,
    /// 先手番の局面で循環に入る手の値 (先手から見た値)。省くと `draw`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_black: Option<i32>,
    /// 後手番の局面で循環に入る手の値 (後手から見た値)。省くと `draw`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_white: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Vec<String>>,
}
impl Opts {
    /// キューで指定できる値の範囲を検査する。
    pub fn check(&self) -> Result<()> {
        let o = self;
        if let Some(v) = o.multipv {
            check_range("multipv", v, 1, usize::MAX)?;
        }
        if let Some(v) = o.nodes {
            check_range("nodes", v, 1, u64::MAX)?;
        }
        if let Some(v) = o.opp_n {
            check_range("opp_n", v, 1, 8)?;
        }
        if let Some(v) = o.stop {
            check_range("stop", v, 1, 30000)?;
        }
        if let Some(v) = o.stop_run {
            check_range("stop_run", v, 1, MAX_STOP_RUN)?;
        }
        if let Some(v) = o.extend {
            check_range("extend", v, 0, 200)?;
        }
        if let Some(v) = o.settle_rounds {
            check_range("settle_rounds", v, 0, MAX_SETTLE_ROUNDS)?;
        }
        if let Some(v) = o.extend_rounds {
            check_range("extend_rounds", v, 0, 10)?;
        }
        if let Some(v) = o.rounds {
            check_range("rounds", v, 0, 10)?;
        }
        for (name, v) in [
            ("draw", o.draw),
            ("draw_black", o.draw_black),
            ("draw_white", o.draw_white),
        ] {
            if let Some(v) = v {
                check_range(name, v, -30000, 30000)?;
            }
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

fn default_priority() -> u32 {
    DEFAULT_PRIORITY
}

/// キューの 1 行。同じ `id` では検査を通った最後の行が有効になる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Line {
    pub id: String,
    pub root: String,
    /// `root` と同じ手番の追加の根 (形は `root` と同じ)。段 0 で多くの局面を読むときに使う。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<String>,
    pub own: String,
    pub depth: usize,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default)]
    pub hold: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub game: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Opts::is_empty")]
    pub opts: Opts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memo: Option<String>,
    /// 一緒に読み切りたい木のまとまりの名前。serve は使わず、`tree queue-review` が読む。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// 根の局面 (手数を除く key と手数)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Root {
    pub key: String,
    pub ply: u32,
}

pub(super) fn parse_root(root: &str) -> Result<Root> {
    let tokens: Vec<_> = root.split_whitespace().collect();
    let valid = match tokens.as_slice() {
        ["sfen", _, _, _, _] => true,
        ["startpos", rest @ ..] => rest.is_empty() || rest[0] == "moves",
        _ => false,
    };
    if !valid {
        bail!("root は `sfen <盤> <手番> <持駒> <手数>` か `startpos moves <手順>` が必要です");
    }
    let sfen = parse_position_line(root)?;
    let key = strip_ply(&sfen).to_owned();
    let ply: u32 = sfen
        .rsplit_once(' ')
        .map(|(_, ply)| ply)
        .context("root の手数がありません")?
        .parse()
        .context("root の手数が不正です")?;
    if ply == 0 {
        bail!("root の手数は正数が必要です");
    }
    Ok(Root { key, ply })
}

/// JSON Lines を逐次読み込み、enqueue と同じ検査を通して、1 始まりの行番号とともに渡す。
pub(super) fn read_checked_lines(
    path: &Path,
    mut visit: impl FnMut(Line, Root, usize) -> Result<()>,
) -> Result<()> {
    let file = File::open(path).with_context(|| format!("開けません: {}", path.display()))?;
    for (n, text) in BufReader::new(file).lines().enumerate() {
        let location = || format!("{}:{}", path.display(), n + 1);
        let text = text.with_context(location)?;
        if text.trim().is_empty() {
            continue;
        }
        let line: Line = serde_json::from_str(&text).with_context(location)?;
        let root = line.check().with_context(location)?;
        visit(line, root, n + 1).with_context(location)?;
    }
    Ok(())
}

/// settle は未展開の終端が無くなると回数を残して終わるので、上限は桁違いの指定を断るためだけにある。
pub(crate) const MAX_SETTLE_ROUNDS: usize = 499;

fn check_range<T: PartialOrd + std::fmt::Display>(name: &str, v: T, lo: T, hi: T) -> Result<()> {
    if v < lo || v > hi {
        bail!("{name} は {lo}〜{hi} が必要です: {v}");
    }
    Ok(())
}

/// serve の既定 (`--opp-n` など)。行の書かない項目をこれで解決する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Defaults {
    pub skip: Option<super::model::Skip>,
    pub multipv: usize,
    pub nodes: u64,
    pub opp_n: usize,
    pub stop: i32,
    pub stop_run: usize,
    pub rounds: usize,
    pub extend: usize,
    pub extend_rounds: usize,
    pub settle_rounds: usize,
    pub draw: i32,
}
impl Defaults {
    pub fn check(&self) -> Result<()> {
        check_range("multipv", self.multipv, 1, usize::MAX)?;
        check_range("nodes", self.nodes, 1, u64::MAX)?;
        check_range("opp_n", self.opp_n, 1, 8)?;
        check_range("stop", self.stop, 1, 30000)?;
        check_range("stop_run", self.stop_run, 1, MAX_STOP_RUN)?;
        check_range("rounds", self.rounds, 0, 10)?;
        check_range("extend", self.extend, 0, 200)?;
        check_range("extend_rounds", self.extend_rounds, 0, 10)?;
        check_range("settle_rounds", self.settle_rounds, 0, MAX_SETTLE_ROUNDS)?;
        check_range("draw", self.draw, -30000, 30000)
    }
}

impl Line {
    /// 行の形と局面・手順の合法性を検査する。enqueue と serve が同じ検査を使う。
    pub fn check(&self) -> Result<Root> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            bail!("id は [A-Za-z0-9_-] の 1〜64 文字が必要です: {}", self.id);
        }
        if !matches!(self.own.as_str(), "b" | "w" | "bw") {
            bail!("own は b / w / bw が必要です: {}", self.own);
        }
        check_range("depth", self.depth, 0, MAX_DEPTH)?;
        check_range("priority", self.priority, 0, MAX_PRIORITY)?;
        if let Some(group) = &self.group
            && (group.is_empty() || group.len() > MAX_GROUP || group.chars().any(char::is_control))
        {
            bail!("group は制御文字を含まない 1〜{MAX_GROUP} バイトが必要です: {group:?}");
        }
        let root = parse_root(&self.root)?;
        for more in &self.roots {
            let more = parse_root(more)?;
            if side(&more.key) != side(&root.key) {
                bail!("roots は root と同じ手番が必要です: {}", more.key);
            }
        }
        for moves in &self.game {
            let mut key = root.key.clone();
            for mv in moves {
                key = child(&key, mv).with_context(|| format!("game の手が不正です: {mv}"))?;
            }
        }
        self.opts.check()?;
        if let Some(extra) = &self.opts.extra {
            if extra.len() > MAX_EXTRA {
                bail!("extra は {MAX_EXTRA} 手までです");
            }
            for mv in extra {
                child(&root.key, mv).with_context(|| format!("extra の手が根で不正です: {mv}"))?;
            }
        }
        Ok(root)
    }

    pub fn sides(&self) -> Vec<String> {
        self.own.chars().map(String::from).collect()
    }

    pub fn resolve(&self, root: &Root, defaults: &Defaults) -> Result<Resolved> {
        let extend = self.opts.extend.unwrap_or(defaults.extend);
        Ok(Resolved {
            skip: if self.depth == 0 && extend == 0 {
                None
            } else {
                defaults.skip
            },
            key: root.key.clone(),
            ply: root.ply,
            roots: self
                .roots
                .iter()
                .map(|r| parse_root(r).map(|r| (r.key, r.ply)))
                .collect::<Result<_>>()?,
            depth: self.depth,
            multipv: self.opts.multipv,
            nodes: self.opts.nodes,
            require_condition: self.opts.require_condition,
            opp_n: self.opts.opp_n.unwrap_or(defaults.opp_n),
            stop: self.opts.stop.unwrap_or(defaults.stop),
            stop_run: self.opts.stop_run.unwrap_or(defaults.stop_run),
            rounds: self.opts.rounds.unwrap_or(defaults.rounds),
            extend,
            // 延長しない木では意味が無いので既定にそろえ、serve の既定の変更で世代を替えない。
            extend_rounds: if extend == 0 {
                default_extend_rounds()
            } else {
                self.opts.extend_rounds.unwrap_or(defaults.extend_rounds)
            },
            settle_rounds: self.opts.settle_rounds.unwrap_or(defaults.settle_rounds),
            draw: self.opts.draw.unwrap_or(defaults.draw),
            draw_black: self.opts.draw_black,
            draw_white: self.opts.draw_white,
            extra: self.opts.extra.clone().unwrap_or_default(),
            game: self.game.clone(),
        })
    }
}

/// 既定で解決した木の定義。これが今の世代と違えば新しい世代を作る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resolved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<super::model::Skip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multipv: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_condition: bool,
    pub key: String,
    pub ply: u32,
    /// 追加の根 (局面 key と手数)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<(String, u32)>,
    pub depth: usize,
    pub opp_n: usize,
    pub stop: i32,
    #[serde(default = "default_stop_run", skip_serializing_if = "is_one")]
    pub stop_run: usize,
    pub rounds: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extend: usize,
    #[serde(default = "default_extend_rounds", skip_serializing_if = "is_one")]
    pub extend_rounds: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub settle_rounds: usize,
    pub draw: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_black: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_white: Option<i32>,
    pub extra: Vec<String>,
    pub game: Vec<Vec<String>>,
}
impl Resolved {
    pub fn params(&self, own: &str, out: &Path) -> TreeParams {
        TreeParams {
            skip: self.skip,
            out: out.to_owned(),
            multipv: self.multipv,
            nodes: self.nodes,
            require_condition: self.require_condition,
            preferred_fingerprint: None,
            depth: self.depth,
            opp_n: self.opp_n,
            stop: self.stop,
            stop_run: self.stop_run,
            own: own.to_owned(),
            rounds: self.rounds,
            extend: self.extend,
            extend_rounds: self.extend_rounds,
            settle_rounds: self.settle_rounds,
            extra: self.extra.clone(),
            draw: self.draw,
            draw_black: self.draw_black,
            draw_white: self.draw_white,
        }
    }

    pub fn borrowed_lines(&self) -> impl Iterator<Item = (&str, u32, &[String])> {
        let root = std::iter::once((self.key.as_str(), self.ply, [].as_slice()))
            .take(usize::from(self.game.is_empty()));
        root.chain(self.game.iter().map(|moves| (self.key.as_str(), self.ply, moves.as_slice())))
            .chain(self.roots.iter().map(|(key, ply)| (key.as_str(), *ply, [].as_slice())))
    }

    pub fn lines(&self) -> Vec<GameLine> {
        let mut lines: Vec<GameLine> = if self.game.is_empty() {
            vec![(self.key.clone(), self.ply, Vec::new())]
        } else {
            self.game
                .iter()
                .map(|moves| (self.key.clone(), self.ply, moves.clone()))
                .collect()
        };
        lines.extend(self.roots.iter().map(|(key, ply)| (key.clone(), *ply, Vec::new())));
        lines
    }

    /// 記録用の paths.tsv 形式 (`tree replay` の paths にも使える)。
    pub fn record(&self) -> String {
        self.lines()
            .iter()
            .map(|(key, ply, moves)| format!("{key}\t{ply}\t{}\tqueue\n", moves.join(" ")))
            .collect()
    }

    pub fn build(&self, own: &str, out: &Path) -> Result<Tree> {
        Tree::build(self.params(own, out), &self.lines())
    }
}

/// 受け付けた対象 1 本 (`bw` は手番ごとに 2 本)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub id: String,
    pub own: String,
    /// `id` が最初に受け付けられた順。世代を変えても変わらない。
    pub order: u64,
    pub generation: u32,
    pub definition: Resolved,
    pub out: PathBuf,
    pub priority: u32,
    pub hold: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memo: Option<String>,
}

/// 拒否した行。位置はキューのバイト範囲 `[start, end)`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rejected {
    pub start: u64,
    pub end: u64,
    pub id: Option<String>,
    pub reason: String,
}

/// 受付・拒否・処理位置を 1 回の書き込みで確定する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    pub version: String,
    pub out_root: PathBuf,
    #[serde(default)]
    pub fingerprint: String,
    pub processed_bytes: u64,
    pub processed_sha256: String,
    pub next_order: u64,
    pub targets: Vec<Target>,
    pub rejected: Vec<Rejected>,
}
impl Checkpoint {
    pub fn new(out_root: PathBuf, fingerprint: String) -> Self {
        Self {
            version: CHECKPOINT_VERSION.into(),
            out_root,
            fingerprint,
            processed_bytes: 0,
            processed_sha256: format!("{:x}", Sha256::digest([])),
            next_order: 0,
            targets: Vec::new(),
            rejected: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .with_context(|| format!("チェックポイントを読めません: {}", path.display()))?;
        if value.is_array() {
            bail!(
                "inbox 受付の state ({}) からは再開できません。新しい state dir で起動し、--journal で古い台帳を指定してください",
                path.display()
            );
        }
        let checkpoint: Self = serde_json::from_value(value)
            .with_context(|| format!("チェックポイントの形式が不正です: {}", path.display()))?;
        if checkpoint.version != CHECKPOINT_VERSION {
            bail!("チェックポイントの版が違います: {}", checkpoint.version);
        }
        Ok(Some(checkpoint))
    }

    pub fn position(&self, id: &str, own: &str) -> Option<usize> {
        self.targets.iter().position(|t| t.id == id && t.own == own)
    }

    /// 改行で終わる新しい行 (`chunk` はキューの `processed_bytes` から始まる) を順に処理した
    /// 次のチェックポイントと、世代が変わった対象の位置と木を返す。ファイルには書かない。
    pub fn apply(
        &self,
        chunk: &[u8],
        defaults: &Defaults,
        prefix: &Sha256,
        protected: &[PathBuf],
    ) -> (Self, Vec<(usize, Tree)>) {
        let mut next = self.clone();
        let mut built: Vec<(usize, Tree)> = Vec::new();
        let mut hasher = prefix.clone();
        let mut offset = self.processed_bytes;
        for line in chunk.split_inclusive(|b| *b == b'\n') {
            let start = offset;
            offset += line.len() as u64;
            hasher.update(line);
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match next.accept(line, defaults, protected) {
                Ok(changed) => {
                    for (index, tree) in changed {
                        built.retain(|(i, _)| *i != index);
                        built.push((index, tree));
                    }
                }
                Err(error) => next.rejected.push(Rejected {
                    start,
                    end: offset,
                    id: serde_json::from_slice::<serde_json::Value>(line)
                        .ok()
                        .and_then(|v| v.get("id").and_then(|id| id.as_str()).map(str::to_owned)),
                    reason: format!("{error:#}"),
                }),
            }
        }
        next.processed_bytes = offset;
        next.processed_sha256 = format!("{:x}", hasher.finalize());
        (next, built)
    }

    fn accept(
        &mut self,
        bytes: &[u8],
        defaults: &Defaults,
        protected: &[PathBuf],
    ) -> Result<Vec<(usize, Tree)>> {
        let line: Line = serde_json::from_slice(bytes).context("行の形式が不正です")?;
        let root = line.check()?;
        let resolved = line.resolve(&root, defaults)?;
        let sides = line.sides();
        // Windows では大小文字だけ違う id が同じ出力先になる。
        if self
            .targets
            .iter()
            .any(|t| t.id != line.id && t.id.eq_ignore_ascii_case(&line.id))
        {
            bail!("大小文字だけが違う id が既にあります: {}", line.id);
        }
        let known: Vec<_> = self.targets.iter().filter(|t| t.id == line.id).collect();
        if let Some(first) = known.first() {
            let known_sides: Vec<_> = known.iter().map(|t| t.own.clone()).collect();
            if known_sides != sides
                || first.definition.key != resolved.key
                || first.definition.ply != resolved.ply
            {
                bail!(
                    "id ごとに root と own は変えられません (別の id で足してください): {}",
                    line.id
                );
            }
        }
        let order = known.first().map_or(self.next_order, |t| t.order);
        let mut staged = Vec::new();
        for side in &sides {
            let current = self.position(&line.id, side).map(|i| &self.targets[i]);
            if let Some(current) = current
                && current.definition == resolved
            {
                staged.push((
                    Target {
                        priority: line.priority,
                        hold: line.hold,
                        memo: line.memo.clone(),
                        ..current.clone()
                    },
                    None,
                ));
                continue;
            }
            let generation = current.map_or(1, |t| t.generation + 1);
            let out = self.out_root.join(&line.id).join(side).join(format!("g{generation}"));
            for path in [
                out.parent().and_then(Path::parent),
                out.parent(),
                Some(out.as_path()),
            ]
            .into_iter()
            .flatten()
            {
                super::paths::reject_symlink(path)?;
            }
            super::paths::reject_protected(&out, protected)?;
            let tree = resolved.build(side, &out)?;
            staged.push((
                Target {
                    id: line.id.clone(),
                    own: side.clone(),
                    order,
                    generation,
                    definition: resolved.clone(),
                    out,
                    priority: line.priority,
                    hold: line.hold,
                    memo: line.memo.clone(),
                },
                Some(tree),
            ));
        }
        // bw は 2 本とも作れたときだけここまで来る。
        if known.is_empty() {
            self.next_order += 1;
        }
        let mut changed = Vec::new();
        for (target, tree) in staged {
            let index = match self.position(&target.id, &target.own) {
                Some(index) => {
                    self.targets[index] = target;
                    index
                }
                None => {
                    self.targets.push(target);
                    self.targets.len() - 1
                }
            };
            if let Some(tree) = tree {
                changed.push((index, tree));
            }
        }
        Ok(changed)
    }
}

/// 対象ごとの状態。`targets.status.json` に出す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TargetStatus {
    pub id: String,
    pub own: String,
    pub generation: u32,
    pub priority: u32,
    pub hold: bool,
    pub state: String,
    pub ready: bool,
    pub read: usize,
    pub required: usize,
    pub out: PathBuf,
}

/// `targets.status.json` の中身。チェックポイントからいつでも作り直せる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StatusFile {
    pub run_id: String,
    pub processed_bytes: u64,
    pub processed_sha256: String,
    pub all_ended: bool,
    /// キューの受付が止まっている理由 (処理済みの範囲の変化、チェックポイントを書けないなど)。
    pub queue_error: Option<String>,
    pub targets: Vec<TargetStatus>,
    pub rejected: Vec<Rejected>,
}

pub(super) const ENDED: [&str; 4] = ["DONE", "NOT_READY", "FAIL", "HELD"];

impl StatusFile {
    pub fn new(
        run_id: &str,
        checkpoint: &Checkpoint,
        targets: Vec<TargetStatus>,
        queue_error: Option<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            processed_bytes: checkpoint.processed_bytes,
            processed_sha256: checkpoint.processed_sha256.clone(),
            all_ended: targets.iter().all(|t| ENDED.contains(&t.state.as_str())),
            queue_error,
            targets,
            rejected: checkpoint.rejected.clone(),
        }
    }

    /// 再開直後、出力に触れる前に出す状態。
    pub fn resuming(run_id: &str, checkpoint: &Checkpoint) -> Self {
        let targets = checkpoint
            .targets
            .iter()
            .map(|t| TargetStatus {
                id: t.id.clone(),
                own: t.own.clone(),
                generation: t.generation,
                priority: t.priority,
                hold: t.hold,
                state: "RESUMING".into(),
                ready: false,
                read: 0,
                required: 0,
                out: t.out.clone(),
            })
            .collect();
        Self::new(run_id, checkpoint, targets, None)
    }
}

/// enqueue が標準出力に出す受領。この追記のバイト範囲 `[start, end)` と行数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub start: u64,
    pub end: u64,
    pub lines: usize,
}

#[cfg(test)]
mod condition_tests {
    use super::*;

    #[test]
    fn extend_range_defaults_and_roundtrip() {
        let defaults = Defaults {
            skip: None,
            multipv: 3,
            nodes: 100,
            opp_n: 2,
            stop: 300,
            stop_run: 1,
            rounds: 3,
            extend: 7,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
        };
        let mut line: Line =
            serde_json::from_str(r#"{"id":"extend","root":"startpos","own":"b","depth":1}"#)
                .unwrap();
        let root = line.check().unwrap();
        assert_eq!(line.resolve(&root, &defaults).unwrap().extend, 7);
        for extend in [0, 200] {
            line.opts.extend = Some(extend);
            line.check().unwrap();
            let restored: Line =
                serde_json::from_str(&serde_json::to_string(&line).unwrap()).unwrap();
            assert_eq!(restored.opts.extend, Some(extend));
            let resolved = restored.resolve(&root, &defaults).unwrap();
            assert_eq!(resolved.params("b", Path::new("out")).extend, extend);
            let json = serde_json::to_value(&resolved).unwrap();
            assert_eq!(json.get("extend").is_none(), extend == 0);
            assert_eq!(
                serde_json::from_value::<Resolved>(serde_json::to_value(&resolved).unwrap())
                    .unwrap(),
                resolved
            );
        }
        line.opts.extend = Some(201);
        assert!(line.check().is_err());
        assert!(
            Defaults {
                skip: None,
                extend: 201,
                ..defaults
            }
            .check()
            .is_err()
        );
        assert!(serde_json::from_str::<Opts>(r#"{"extend":-1}"#).is_err());
    }

    #[test]
    fn stop_run_range_defaults_and_one_keeps_resolved_bytes() {
        let defaults = Defaults {
            skip: None,
            multipv: 3,
            nodes: 100,
            opp_n: 2,
            stop: 300,
            stop_run: 1,
            rounds: 3,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
        };
        let mut line: Line =
            serde_json::from_str(r#"{"id":"run","root":"startpos","own":"b","depth":1}"#).unwrap();
        let root = line.check().unwrap();
        let resolved = line.resolve(&root, &defaults).unwrap();
        assert!(serde_json::to_value(&resolved).unwrap().get("stop_run").is_none());
        let served = Defaults {
            stop_run: 3,
            ..defaults
        };
        assert_eq!(line.resolve(&root, &served).unwrap().stop_run, 3);
        for run in [1, MAX_STOP_RUN] {
            line.opts.stop_run = Some(run);
            line.check().unwrap();
            let restored: Line =
                serde_json::from_str(&serde_json::to_string(&line).unwrap()).unwrap();
            let resolved = restored.resolve(&root, &served).unwrap();
            assert_eq!(resolved.params("b", Path::new("out")).stop_run, run);
            assert_eq!(
                serde_json::from_value::<Resolved>(serde_json::to_value(&resolved).unwrap())
                    .unwrap(),
                resolved
            );
        }
        for run in [0, MAX_STOP_RUN + 1] {
            line.opts.stop_run = Some(run);
            assert!(line.check().is_err());
            assert!(
                Defaults {
                    stop_run: run,
                    ..defaults
                }
                .check()
                .is_err()
            );
        }
    }

    #[test]
    fn settle_rounds_validation_and_zero_preserves_resolved_bytes() {
        let defaults = Defaults {
            skip: None,
            multipv: 3,
            nodes: 100,
            opp_n: 2,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 3,
            extend_rounds: 0,
            settle_rounds: 0,
            draw: 0,
        };
        let mut line: Line =
            serde_json::from_str(r#"{"id":"settle","root":"startpos","own":"b","depth":1}"#)
                .unwrap();
        let root = line.check().unwrap();
        let original = serde_json::to_vec(&line.resolve(&root, &defaults).unwrap()).unwrap();
        assert!(!String::from_utf8_lossy(&original).contains("settle"));
        line.opts.settle_rounds = Some(0);
        assert_eq!(serde_json::to_vec(&line.resolve(&root, &defaults).unwrap()).unwrap(), original);
        for rounds in [0, 1, 80, MAX_SETTLE_ROUNDS, MAX_SETTLE_ROUNDS + 1] {
            line.opts.settle_rounds = Some(rounds);
            assert_eq!(line.check().is_ok(), rounds <= MAX_SETTLE_ROUNDS);
            assert_eq!(
                Defaults {
                    skip: None,
                    settle_rounds: rounds,
                    ..defaults
                }
                .check()
                .is_ok(),
                rounds <= MAX_SETTLE_ROUNDS
            );
            if rounds <= MAX_SETTLE_ROUNDS {
                let resolved = line.resolve(&root, &defaults).unwrap();
                assert_eq!(resolved.params("b", Path::new("out")).settle_rounds, rounds);
                assert_eq!(
                    serde_json::from_slice::<Resolved>(&serde_json::to_vec(&resolved).unwrap())
                        .unwrap(),
                    resolved
                );
            }
        }
        assert!(serde_json::from_str::<Opts>(r#"{"settle_rounds":-1}"#).is_err());
    }

    #[test]
    fn extend_rounds_range_defaults_and_roundtrip() {
        let defaults = Defaults {
            skip: None,
            multipv: 3,
            nodes: 100,
            opp_n: 2,
            stop: 300,
            stop_run: 1,
            rounds: 3,
            extend: 20,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
        };
        let mut line: Line =
            serde_json::from_str(r#"{"id":"extension","root":"startpos","own":"b","depth":1}"#)
                .unwrap();
        let root = line.check().unwrap();
        assert_eq!(line.resolve(&root, &defaults).unwrap().extend_rounds, 1);
        assert_eq!(
            line.resolve(
                &root,
                &Defaults {
                    skip: None,
                    extend_rounds: 4,
                    ..defaults
                }
            )
            .unwrap()
            .extend_rounds,
            4
        );
        for extend_rounds in [0, 1, 10] {
            line.opts.extend_rounds = Some(extend_rounds);
            line.check().unwrap();
            let restored: Line =
                serde_json::from_value(serde_json::to_value(&line).unwrap()).unwrap();
            assert_eq!(restored.opts.extend_rounds, Some(extend_rounds));
            let resolved = restored.resolve(&root, &defaults).unwrap();
            assert_eq!(resolved.params("b", Path::new("out")).extend_rounds, extend_rounds);
            let json = serde_json::to_value(&resolved).unwrap();
            assert_eq!(json.get("extend_rounds").is_none(), extend_rounds == 1);
            assert_eq!(serde_json::from_value::<Resolved>(json).unwrap(), resolved);
        }
        line.opts.extend = Some(0);
        line.opts.extend_rounds = Some(4);
        let unextended = line.resolve(&root, &defaults).unwrap();
        assert_eq!(unextended.extend_rounds, 1);
        assert!(serde_json::to_value(&unextended).unwrap().get("extend_rounds").is_none());
        line.opts.extend = None;
        line.opts.extend_rounds = Some(11);
        assert!(line.check().is_err());
        assert!(
            Defaults {
                skip: None,
                extend_rounds: 11,
                ..defaults
            }
            .check()
            .is_err()
        );
        assert!(serde_json::from_str::<Opts>(r#"{"extend_rounds":-1}"#).is_err());
    }

    #[test]
    fn per_tree_condition_options_resolve_and_validate() {
        let defaults = Defaults {
            skip: None,
            multipv: 3,
            nodes: 100,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
        };
        let mut line: Line = serde_json::from_str(
            r#"{"id":"tree","root":"startpos","own":"b","depth":0,"opts":{"multipv":2,"nodes":50,"require_condition":true}}"#,
        ).unwrap();
        let root = line.check().unwrap();
        let resolved = line.resolve(&root, &defaults).unwrap();
        assert_eq!(resolved.multipv, Some(2));
        assert_eq!(resolved.nodes, Some(50));
        assert!(resolved.require_condition);
        line.opts = Opts::default();
        let resolved = line.resolve(&root, &defaults).unwrap();
        assert_eq!(resolved.multipv, None);
        assert_eq!(resolved.nodes, None);
        assert!(!resolved.require_condition);
        line.opts.multipv = Some(0);
        assert!(line.check().is_err());
        line.opts.multipv = Some(1);
        line.opts.nodes = Some(0);
        assert!(line.check().is_err());
    }

    #[test]
    fn checkpoints_accept_optional_informational_fingerprint_and_old_definitions() {
        let checkpoint = Checkpoint::new(PathBuf::from("output"), "old".into());
        let mut value = serde_json::to_value(&checkpoint).unwrap();
        value.as_object_mut().unwrap().remove("fingerprint");
        let restored: Checkpoint = serde_json::from_value(value).unwrap();
        assert!(restored.fingerprint.is_empty());
        let definition: Resolved = serde_json::from_str(
            r#"{"key":"root","ply":1,"depth":0,"opp_n":1,"stop":300,"rounds":0,"draw":0,"extra":[],"game":[]}"#,
        ).unwrap();
        assert_eq!(definition.extend, 0);
        assert_eq!(definition.extend_rounds, 1);
        assert_eq!(definition.stop_run, 1);
        assert_eq!(definition.multipv, None);
        assert_eq!(definition.nodes, None);
        assert!(!definition.require_condition);
    }
}
