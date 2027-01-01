use super::{Position, Report};
use crate::book_tree::{
    journal::{self, Reading, Settings, Stop},
    model,
};
use anyhow::Result;
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Export {
    pub format: String,
    pub version: u32,
    pub exported_at: String,
    pub app: App,
    pub study: Study,
    #[serde(deserialize_with = "Option::deserialize")]
    pub book_slice_sha256: Option<String>,
    pub start_sfen: String,
    pub options: Options,
    pub nodes: Vec<Node>,
    pub readings: Vec<Entry>,
    pub human_ok: Vec<String>,
    pub tree_requests: Vec<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Study {
    id: String,
    title: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct App {
    pub name: String,
    pub version: String,
    platform: Platform,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Web,
    Desktop,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    exclude_pass_lines: bool,
    min_nodes: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Node {
    pub id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub parent: Option<String>,
    #[serde(rename = "move", deserialize_with = "Option::deserialize")]
    pub mv: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub imported: Option<Imported>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub imported_score: Option<Score>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub comment: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Imported {
    Book,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Score {
    Cp(i32),
    Mate(std::num::NonZeroI32),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub node: String,
    read_at: String,
    pub condition: Condition,
    result: Search,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Condition {
    engine: Engine,
    #[serde(deserialize_with = "Option::deserialize")]
    eval_sha256: Option<String>,
    usi_options: BTreeMap<String, String>,
    stop: Stop,
    #[serde(deserialize_with = "Option::deserialize")]
    nodes_limit: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    time_limit_ms: Option<u64>,
    multipv: usize,
    threads: usize,
    hash_mb: u32,
    draw_value_black: i32,
    draw_value_white: i32,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Engine {
    kind: String,
    name: String,
    version: String,
    sha256: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Search {
    completion: Completion,
    nodes: u64,
    time_ms: u64,
    depth: u32,
    seldepth: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    bestmove: Option<String>,
    multipv: Vec<Variation>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Completion {
    Completed,
    Aborted,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Variation {
    #[serde(rename = "move")]
    mv: String,
    score: Score,
    depth: u32,
    pv: Vec<String>,
}

pub(super) fn parse(bytes: &[u8], report: &mut Report) -> Result<Export> {
    match serde_json::from_slice(bytes) {
        Ok(export) => Ok(export),
        Err(error) => {
            let mut json: Value =
                serde_json::from_slice(bytes).context("書き出しが JSON ではありません")?;
            let mut errors = Vec::new();
            for field in ["nodes", "readings"] {
                if let Some(entries) = json.get_mut(field).and_then(Value::as_array_mut) {
                    let mut index = 0;
                    entries.retain(|entry| {
                        index += 1;
                        let check = if field == "nodes" {
                            Node::deserialize(entry).map(|_| ())
                        } else {
                            Entry::deserialize(entry).map(|_| ())
                        };
                        if let Err(e) = check {
                            errors.push(format!("{field} の {index} 件目の形式が不正です: {e}"));
                            false
                        } else {
                            true
                        }
                    });
                }
            }
            if errors.is_empty() {
                return Err(error).context("研究ノートの書き出しの形式が不正です");
            }
            report.errors.extend(errors);
            Ok(serde_json::from_value(json).context("研究ノートの書き出しの形式が不正です")?)
        }
    }
}

pub(super) fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(super) fn utc(s: &str) -> Result<()> {
    ensure!(
        chrono::DateTime::parse_from_rfc3339(s)?.offset().local_minus_utc() == 0,
        "時刻には UTC を指定してください"
    );
    Ok(())
}
impl Condition {
    fn settings(&self) -> Result<Settings> {
        ensure!(
            matches!(self.engine.kind.as_str(), "wasm" | "native" | "external"),
            "エンジンの種別が不正です"
        );
        ensure!(
            hash(&self.engine.sha256) && self.eval_sha256.as_deref().is_none_or(hash),
            "SHA-256 が不正です"
        );
        ensure!(
            self.multipv > 0 && self.hash_mb > 0 && self.threads > 0,
            "探索条件は正数が必要です"
        );
        match self.stop {
            Stop::Time => ensure!(
                self.nodes_limit.is_none() && self.time_limit_ms != Some(0),
                "時間の条件と上限が矛盾しています"
            ),
            Stop::Nodes => ensure!(
                self.nodes_limit.is_some_and(|n| n > 0) && self.time_limit_ms.is_none(),
                "ノード数の条件と上限が矛盾しています"
            ),
        }
        ensure!(
            [self.draw_value_black, self.draw_value_white]
                .iter()
                .all(|v| (-30000..=30000).contains(v)),
            "引き分け値は -30000 から 30000 の範囲で指定してください"
        );
        let mut options = self.usi_options.clone();
        for (name, value) in [
            ("Threads", self.threads.to_string()),
            ("USI_Hash", self.hash_mb.to_string()),
            ("MultiPV", self.multipv.to_string()),
            ("DrawValueBlack", self.draw_value_black.to_string()),
            ("DrawValueWhite", self.draw_value_white.to_string()),
        ] {
            ensure!(
                options.insert(name.into(), value.clone()).is_none_or(|v| v == value),
                "USI option {name} と条件が矛盾しています"
            );
        }
        let mut names = std::collections::BTreeSet::new();
        for (key, value) in &options {
            ensure!(
                !key.trim().is_empty()
                    && !key.contains(['\r', '\n'])
                    && !value.contains(['\r', '\n'])
                    && names.insert(key.to_ascii_lowercase()),
                "重複または不正な USI option です: {key}"
            );
        }
        let mut settings = Settings {
            version: journal::VERSION.into(),
            fingerprint: String::new(),
            engine_sha256: self.engine.sha256.to_ascii_lowercase(),
            engine_version: Some(self.engine.version.clone()),
            content_sha256: self
                .eval_sha256
                .iter()
                .map(|v| ("EvalFile".into(), v.to_ascii_lowercase()))
                .collect(),
            options,
            stop: self.stop,
            nodes: self.nodes_limit.unwrap_or_default(),
            multipv: self.multipv,
            hash: self.hash_mb,
            shallow: false,
        };
        settings.fingerprint = settings.computed_fingerprint()?;
        Ok(settings)
    }
    pub fn condition_row(&self, settings: &Settings, app: &App) -> Result<(String, String)> {
        let name = format!("app-{}-{}", self.engine.kind, &settings.fingerprint[..8]);
        let stop = match self.stop {
            Stop::Time => "time",
            Stop::Nodes => "nodes",
        };
        let note = format!("{} {}", app.name, app.version);
        ensure!(!note.contains(['\r', '\n', '\t']), "アプリ名または版が TSV に書けません");
        let fields = [
            name.clone(),
            settings.fingerprint.clone(),
            stop.into(),
            self.nodes_limit.map(|n| n.to_string()).unwrap_or_default(),
            self.threads.to_string(),
            self.hash_mb.to_string(),
            self.multipv.to_string(),
            self.draw_value_black.to_string(),
            self.draw_value_white.to_string(),
            settings.engine_sha256.clone(),
            self.eval_sha256.clone().unwrap_or_default(),
            String::new(),
            note,
        ];
        Ok((name, fields.join("\t")))
    }
}

impl Entry {
    pub fn aborted(&self) -> bool {
        matches!(self.result.completion, Completion::Aborted)
    }

    pub fn reading(&self, pos: &Position) -> Result<(Reading, Settings)> {
        utc(&self.read_at)?;
        let s = self.condition.settings()?;
        let res = &self.result;
        // 反復・スレッドごとの停止判定で上限を超えるため、10% + 1024 × スレッド数を経験的な余裕とする（厳密な根拠はない）。
        if let Some(n) = self.condition.nodes_limit {
            ensure!(
                res.nodes
                    <= n.saturating_add(n / 10)
                        .saturating_add(1024u64.saturating_mul(self.condition.threads as u64)),
                "実測ノード数が上限を大きく超えています"
            );
        }
        let mut lines = Vec::new();
        for pv in &res.multipv {
            ensure!(pv.pv.first() == Some(&pv.mv), "読み筋の先頭と候補手が違います");
            let mut key = pos.key.clone();
            for mv in &pv.pv {
                if mv == "win" && pv.pv.len() == 1 {
                    break;
                }
                key = model::child(&key, mv)?;
            }
            let black = match pv.score {
                Score::Cp(cp) => cp,
                Score::Mate(n) => {
                    let n = n.get();
                    let distance = n.checked_abs().context("詰み手数が範囲外です")?;
                    ensure!(distance <= 30000, "詰み手数が範囲外です");
                    (30000 - distance) * if n > 0 { 1 } else { -1 }
                }
            };
            let cp = if model::side(&pos.key) == "w" {
                black.checked_neg().context("評価値が範囲外です")?
            } else {
                black
            };
            ensure!(cp.unsigned_abs() <= i32::MAX as u32 / 2, "評価値が伝播の範囲外です");
            lines.push(journal::Pv {
                mv: pv.mv.clone(),
                cp,
                depth: pv.depth,
            });
        }
        ensure!(res.bestmove.as_deref() != Some(""), "bestmove が空文字列です");
        let bestmove = res
            .bestmove
            .clone()
            .or_else(|| lines.first().map(|p| p.mv.clone()))
            .unwrap_or_default();
        let r = Reading {
            skipped: None,
            forced_move: None,
            tag: format!("app:{:x}", Sha256::digest(serde_json::to_vec(&(&s.fingerprint, res))?)),
            key: pos.key.clone(),
            ply: pos.ply,
            nodes_limit: self.condition.nodes_limit,
            time_limit_ms: self.condition.time_limit_ms.and_then(std::num::NonZeroU64::new),
            nodes: Some(res.nodes),
            sec: res.time_ms as f64 / 1000.0,
            threads: self.condition.threads,
            hash: s.hash,
            draw: s.draw().into(),
            multipv: lines,
            bestmove,
            milestones: Default::default(),
        };
        r.validate(&s)?;
        Ok((r, s))
    }
}
