//! 研究ノートに残した読みと手順を台帳と登録用の木へ移す。
mod input;
#[cfg(test)]
mod tests;
mod tree;

use super::{
    journal::{self, Reading, Settings, Stop},
    master_index::MasterIndex,
    model, paths,
    schema::{self, Schema},
    slice, targets,
};
use anyhow::{Context, Result, ensure};
use input::Export;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, clap::Args)]
pub(super) struct Args {
    /// 記録つきの研究ノート JSON
    #[arg(long)]
    export: PathBuf,
    /// 定跡の元データ moves.tsv
    #[arg(long)]
    master: PathBuf,
    /// 条件・出所・来歴の表を置いたディレクトリ
    #[arg(long)]
    schema: PathBuf,
    /// 研究ノートの基になった切り出し JSON
    #[arg(long)]
    slice: Option<PathBuf>,
    /// アプリの読みを追記する専用の台帳
    #[arg(long)]
    app_journal: PathBuf,
    /// 登録用の木と報告の出力先
    #[arg(long)]
    out: PathBuf,
    /// 既存の出力を置き換える
    #[arg(long)]
    force: bool,
    /// 読みを採用する有効ノード数の下限
    #[arg(long, default_value_t = 100_000_000)]
    min_nodes: u64,
    /// 人の承認がない下限未満の局面の読みを除く
    #[arg(long)]
    exclude_short: bool,
    /// 触った局面の版のずれ・比較不能を承認する
    #[arg(long)]
    accept_drift: bool,
    /// 木で読む側（受付行がある場合に必須）
    #[arg(long, value_parser = ["b", "w", "bw"])]
    tree_own: Option<String>,
}

#[derive(Default, Serialize)]
struct Report {
    export: Option<Value>,
    tree_request_depth: Option<String>,
    errors: Vec<String>,
    drift: Vec<Value>,
    short: Vec<Value>,
    passes: Vec<Value>,
    appended: usize,
    aborted_nodes: usize,
    empty_readings: usize,
    duplicates: usize,
    moves: Vec<Value>,
    unvalued: Vec<Value>,
    comments: Vec<Value>,
    book_moves: usize,
    book_scores: Vec<Value>,
}
impl Report {
    fn write(&self, dir: &Path) -> Result<()> {
        let data = serde_json::to_value(self)?;
        fs::write(dir.join("report.json"), serde_json::to_vec_pretty(&data)?)?;
        let mut md = format!(
            "# 研究ノートの取込結果\n\n追記 {} 件、重複 {} 件、中断で除外したノード条件の読み {} 件、値の無い読み {} 件、定跡から取り込んだ手 {} 件。\n",
            self.appended,
            self.duplicates,
            self.aborted_nodes,
            self.empty_readings,
            self.book_moves
        );
        if let Some(note) = &self.tree_request_depth {
            md.push_str(&format!("\n{note}\n"));
        }
        for (field, title) in [
            ("errors", "検査エラー"),
            ("drift", "版の照合"),
            ("short", "下限未満の局面"),
            ("passes", "パス"),
            ("moves", "登録に回す手"),
            ("unvalued", "値の無い手"),
            ("comments", "コメント"),
            ("book_scores", "定跡から取り込んだ値"),
        ] {
            if let Some(entries) = data[field].as_array().filter(|v| !v.is_empty()) {
                md.push_str(&format!("\n## {title}\n\n"));
                for item in entries {
                    let line = match item {
                        Value::String(message) => message.clone(),
                        Value::Object(fields) => fields
                            .iter()
                            .map(|(k, v)| {
                                format!(
                                    "{k} = {}",
                                    v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(" / "),
                        value => value.to_string(),
                    };
                    md.push_str(&format!("- {line}\n"));
                }
            }
        }
        fs::write(dir.join("report.md"), md)?;
        Ok(())
    }
}

struct Position {
    key: String,
    ply: u32,
}
#[derive(Default)]
struct Study {
    positions: BTreeMap<String, Position>,
    edges: model::Edges,
    remaining: BTreeMap<String, u32>,
    touched: BTreeSet<String>,
    approved: BTreeSet<String>,
    requests: Vec<Value>,
}

fn study(export: &Export, args: &Args, sha: &str, report: &mut Report) -> Result<Study> {
    ensure!(
        export.format == "ramu-study-book-export" && export.version == 1,
        "書き出しの形式または版が違います"
    );
    input::utc(&export.exported_at)?;
    ensure!(export.start_sfen.starts_with("sfen "), "開始局面は手数付き SFEN が必要です");
    let root = targets::parse_root(&export.start_sfen)?;
    let mut study = Study::default();
    let mut ids = BTreeSet::new();
    let mut roots = 0;
    for (i, n) in export.nodes.iter().enumerate() {
        if !ids.insert(&n.id) {
            report.errors.push(format!("node id が重複しています: {}", n.id));
            continue;
        }
        if n.mv.as_deref() == Some("pass") {
            report.passes.push(json!({"node":n.id,"parent":n.parent}));
        }
        let pos = (|| -> Result<Position> {
            match (&n.parent, &n.mv) {
                (None, None) => {
                    roots += 1;
                    ensure!(i == 0, "根は先頭に置いてください");
                    Ok(Position {
                        key: root.key.clone(),
                        ply: root.ply,
                    })
                }
                (Some(parent), Some(mv)) => {
                    let p = study.positions.get(parent).context("有効な親が先にありません")?;
                    ensure!(mv != "pass", "パスは登録できません");
                    let key = model::child(&p.key, mv)?;
                    study.edges.entry(p.key.clone()).or_default().insert(mv.clone());
                    if n.imported.is_none() {
                        study.touched.insert(p.key.clone());
                    }
                    if n.imported.is_some() {
                        report.book_moves += 1;
                        report
                            .book_scores
                            .push(json!({"key":p.key,"move":mv,"score":n.imported_score}));
                    }
                    Ok(Position {
                        key,
                        ply: p.ply.checked_add(1).context("手数が範囲外です")?,
                    })
                }
                _ => anyhow::bail!("親と手が対応していません"),
            }
        })();
        match pos {
            Ok(p) => {
                if let Some(c) = &n.comment {
                    let key = n
                        .parent
                        .as_ref()
                        .and_then(|id| study.positions.get(id))
                        .map_or(&p.key, |p| &p.key);
                    report.comments.push(json!({"key":key,"move":n.mv,"comment":c}));
                }
                study.positions.insert(n.id.clone(), p);
            }
            Err(e) => report.errors.push(format!("node {} ({:?}): {e:#}", n.id, n.mv)),
        }
    }
    let mut depths = BTreeMap::<&str, u32>::new();
    for n in export.nodes.iter().rev() {
        if let Some(p) = study.positions.get(&n.id) {
            let depth = depths.get(n.id.as_str()).copied().unwrap_or_default();
            let remaining = study.remaining.entry(p.key.clone()).or_default();
            *remaining = (*remaining).max(depth);
            if let Some(parent) = &n.parent {
                let parent_depth = depths.entry(parent).or_default();
                *parent_depth = (*parent_depth).max(depth.saturating_add(1));
            }
        }
    }
    if roots != 1 {
        report.errors.push(format!("根が {roots} 個あります"));
    }
    for id in &export.human_ok {
        if let Some(p) = study.positions.get(id) {
            study.approved.insert(p.key.clone());
        } else {
            report.errors.push(format!("human_ok の局面がありません: {id}"));
        }
    }
    let mut requested = BTreeSet::new();
    for id in &export.tree_requests {
        let Some(pos) = study.positions.get(id) else {
            report.errors.push(format!("tree_requests の局面がありません: {id}"));
            continue;
        };
        if !requested.insert(&pos.key) {
            continue;
        }
        let Some(own) = &args.tree_own else {
            report.errors.push("--tree-own が必要です".into());
            break;
        };
        let request = json!({"id":format!("app-{}-{}",&sha[..8],requested.len()),"root":format!("sfen {} {}", pos.key, pos.ply),"own":own,"depth":0});
        serde_json::from_value::<targets::Line>(request.clone())?.check()?;
        study.requests.push(request);
    }
    Ok(study)
}

fn drift(
    args: &Args,
    export: &Export,
    keys: &BTreeSet<String>,
    schema: &Schema,
    report: &mut Report,
) -> Result<()> {
    let base = args
        .slice
        .as_ref()
        .map(|p| -> Result<Value> { Ok(serde_json::from_slice(&fs::read(p)?)?) })
        .transpose()?;
    if let Some(base) = &base {
        ensure!(
            base["content_sha256"].as_str().is_some_and(input::hash)
                && base["content_sha256"].as_str() == export.book_slice_sha256.as_deref(),
            "切り出しの content_sha256 が一致しません"
        );
    }
    if let Some(fp) = &export.book_slice_sha256 {
        ensure!(input::hash(fp), "book_slice_sha256 が不正です");
    }
    let mut master = MasterIndex::open(&args.master, schema)?;
    for key in keys {
        let status = if let Some(base) = &base {
            let positions =
                base["positions"].as_object().context("切り出しに positions がありません")?;
            if let Some(pos) = positions.get(key) {
                let old = pos.get("rows_sha256").context("切り出しに rows_sha256 がありません")?;
                let now = slice::rows_sha256(&master.rows(key)?);
                if old == &json!(now) {
                    if now.is_some() {
                        continue;
                    }
                    "当時から無かった"
                } else {
                    "変わった"
                }
            } else {
                "切り出しに入っていない"
            }
        } else {
            "基の切り出しが無く比べられない"
        };
        report.drift.push(json!({"key":key,"status":status}));
        if !args.accept_drift && matches!(status, "変わった" | "基の切り出しが無く比べられない")
        {
            report.errors.push(format!("{key}: {status}"));
        }
    }
    Ok(())
}

fn prepare(args: &Args, dir: &Path, report: &mut Report) -> Result<Option<journal::Journal>> {
    let bytes = fs::read(&args.export)?;
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let export = input::parse(&bytes, report)?;
    report.export = Some(
        json!({"sha256":sha,"app":export.app,"study":export.study,"options":export.options,"exported_at":export.exported_at}),
    );
    let mut study = study(&export, args, &sha, report)?;
    if !study.requests.is_empty() {
        report.tree_request_depth = Some(
            "受付行の depth は既定で 0（印の局面を読む）。その先の深さは計画で決める値です。"
                .into(),
        );
    }
    let schema = Schema::load(Some(&args.schema))?;
    ensure!(
        schema.sources.iter().any(|(name, _)| name == "app"),
        "sources.tsv に app がありません"
    );
    ensure!(
        export.human_ok.is_empty() || schema.lineage_kinds.iter().any(|kind| kind == "app"),
        "lineage_kinds.tsv に app がありません"
    );
    let mut all: Vec<(Reading, Arc<Settings>)> = Vec::new();
    let mut selected = BTreeMap::<String, usize>::new();
    let mut missing = BTreeMap::new();
    for (i, entry) in export.readings.iter().enumerate() {
        let Some(p) = study.positions.get(&entry.node) else {
            report.errors.push(format!("読み {} の局面がありません: {}", i + 1, entry.node));
            continue;
        };
        let result = (|| -> Result<()> {
            let (r, s) = entry.reading(p)?;
            if s.stop == Stop::Nodes && entry.aborted() {
                report.aborted_nodes += 1;
                return Ok(());
            }
            if !r.has_result() {
                report.empty_readings += 1;
                return Ok(());
            }
            study.touched.insert(p.key.clone());
            let (name, row) = entry.condition.condition_row(&s, &export.app)?;
            if schema.condition(&s.fingerprint).is_err() {
                ensure!(schema.fingerprint_for(&name).is_none(), "条件名が重複しています: {name}");
                missing.insert(s.fingerprint.clone(), row);
            }
            let index = selected.entry(p.key.clone()).or_insert(all.len());
            if let Some((old, condition)) = all.get(*index)
                && journal::compare_readings(&r, &s.fingerprint, old, &condition.fingerprint)
                    .is_gt()
            {
                *index = all.len();
            }
            all.push((r, Arc::new(s)));
            Ok(())
        })();
        if let Err(e) = result {
            report.errors.push(format!("読み {} ({}): {e:#}", i + 1, entry.node));
        }
    }
    drift(args, &export, &study.touched, &schema, report)?;
    let mut excluded = BTreeSet::new();
    let mut human = BTreeSet::new();
    selected.retain(|key, i| {
        let n = all[*i].0.effective_nodes();
        if n >= args.min_nodes {
            return true;
        }
        let ok = study.approved.contains(key);
        report.short.push(json!({"key":key,"nodes":n,"human_ok":ok}));
        if ok {
            human.insert(key.clone());
            return true;
        }
        if !args.exclude_short {
            report.errors.push(format!("{key}: ノード数が下限未満です"));
        }
        excluded.insert(key.clone());
        false
    });
    if !report.errors.is_empty() {
        return Ok(None);
    }
    let retained: BTreeSet<_> = all
        .iter()
        .filter(|(r, _)| !excluded.contains(&r.key))
        .map(|(_, s)| s.fingerprint.as_str())
        .collect();
    missing.retain(|fp, _| retained.contains(fp.as_str()));
    if !missing.is_empty() {
        fs::write(
            dir.join("conditions_add.tsv"),
            format!(
                "{}\n{}\n",
                schema::CONDITIONS,
                missing.into_values().collect::<Vec<_>>().join("\n")
            ),
        )?;
        anyhow::bail!("conditions_add.tsv の行を conditions.tsv に追加してください");
    }
    let mut requests = String::new();
    for row in &study.requests {
        requests.push_str(&row.to_string());
        requests.push('\n');
    }
    fs::write(dir.join("tree_requests.jsonl"), requests)?;
    let mut journal = journal::Journal::open_app(&args.app_journal)?;
    journal.stage_appends(paths::parent_dir(dir))?;
    let source = format!("app:sha256={sha}");
    for (reading, settings) in &all {
        if excluded.contains(&reading.key) {
            continue;
        }
        if journal.existing(reading, settings).is_some() {
            report.duplicates += 1;
        } else {
            journal.append_marked(reading.clone(), settings, source.clone(), false)?;
            report.appended += 1;
        }
    }
    let mut reads = BTreeMap::new();
    for (key, index) in selected {
        let reading = journal
            .best_exact(&key, &all[index].1.fingerprint)
            .context("台帳に選択した条件の読みがありません")?;
        reads.insert(key, reading.clone());
    }
    tree::write(dir, &study, &reads, &human, report)?;
    report.write(dir)?;
    Ok(Some(journal))
}

pub(super) fn lock_path(out: &Path) -> Result<PathBuf> {
    let mut name = out.file_name().context("出力にはディレクトリ名が必要です")?.to_owned();
    name.push(".app-import.lock");
    Ok(out.with_file_name(name))
}

pub(super) fn run(args: Args) -> Result<()> {
    let mut inputs = vec![
        args.master.clone(),
        args.export.clone(),
        args.schema.clone(),
    ];
    inputs.extend(args.slice.iter().cloned());
    inputs.extend(schema::paths(&args.schema));
    for p in &inputs {
        if args.app_journal.exists() && p.is_file() {
            ensure!(!same_file::is_same_file(p, &args.app_journal)?, "台帳と入力が同じです");
        }
    }
    let mut protected = inputs.iter().map(|p| paths::normalized(p)).collect::<Result<Vec<_>>>()?;
    paths::reject_protected(&args.app_journal, &protected)?;
    protected.push(paths::normalized(&args.app_journal)?);
    paths::reject_protected(&args.out, &protected)?;
    let parent = paths::parent_dir(&args.out);
    fs::create_dir_all(parent)?;
    let lock_path = lock_path(&args.out)?;
    paths::reject_protected(&lock_path, &protected)?;
    let _lock = journal::LockedFile::open(&lock_path)?;
    ensure!(
        !args.out.try_exists()? || (args.force && args.out.is_dir()),
        "出力先が既にあります: {}",
        args.out.display()
    );
    let tmp = tempfile::tempdir_in(parent)?;
    let output = tmp.path().join("output");
    fs::create_dir(&output)?;
    let mut report = Report::default();
    let journal = match prepare(&args, &output, &mut report) {
        Ok(journal) => journal,
        Err(e) => {
            report.errors.push(format!("{e:#}"));
            None
        }
    };
    if !report.errors.is_empty() {
        for name in ["tree", "tree_requests.jsonl"] {
            let path = output.join(name);
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else if path.exists() {
                fs::remove_file(path)?;
            }
        }
        report.write(&output)?;
    }
    let old = tmp.path().join("previous");
    if args.force && args.out.exists() {
        fs::rename(&args.out, &old)?;
    }
    if let Err(e) = fs::rename(&output, &args.out) {
        if old.exists() {
            fs::rename(old, &args.out)?;
        }
        return Err(e.into());
    }
    ensure!(
        report.errors.is_empty(),
        "取込を停止しました。{} を確認してください",
        args.out.join("report.md").display()
    );
    let mut journal = journal.context("取込用の台帳がありません")?;
    if let Err(e) = journal.commit_appends() {
        fs::rename(&args.out, &output)?;
        if old.exists() {
            fs::rename(&old, &args.out)?;
        }
        return Err(e);
    }
    crate::common::io::write_atomic_durable(&args.out.join("tree/STATUS"), "DONE\n")?;
    println!(
        "book_mine tree register --master \"{}\" --schema \"{}\" --journal \"{}\" --since 研究ノート --conflicts \"{}\" --switch-rule propagated \"{}\"",
        args.master.display(),
        args.schema.display(),
        args.app_journal.display(),
        args.out.join("conflicts.tsv").display(),
        args.out.join("tree").display()
    );
    Ok(())
}
