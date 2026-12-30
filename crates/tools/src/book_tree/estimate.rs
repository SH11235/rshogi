//! 積む前の木の行を、エンジンを起動せず台帳の読みだけで組み立て、台帳から組める局面と
//! 次に読む局面を数える。
//!
//! 同じ局面に複数の条件の読みがあると、serve は読む台の条件の読みを優先するので、どの台に
//! 配られるかで木の形と新しく読む局面が変わる。`--fingerprint` で台の条件を指定すると serve と
//! 同じ選び方で組み、繰り返すと条件ごとに数える。省くと条件を問わずノード数の大きい読みを使う。
//! 読みの無い局面の先は読むまで形が決まらないので、次に読む局面は全体の量ではなく下限になる。

#[path = "estimate_reuse.rs"]
mod reuse;
use super::journal::{Journal, Reading, Readings};
use super::memo::Memo;
use super::model::{Skip, Tree};
use super::output::MainLine;
use super::service::configure_tree;
use super::targets::{Defaults, read_checked_lines};
use crate::common::io::write_atomic;
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Args, Debug)]
pub(super) struct EstimateArgs {
    /// 読む台帳 (lock を取らず、開いた時点で確定した行だけを読む)
    #[arg(long)]
    journal: PathBuf,
    /// 見積もるキューの行 (JSON Lines、enqueue と同じ形)
    #[arg(long)]
    from: PathBuf,
    /// 短い読みの上位 2 手の差がこの値以上なら本読みを省く (serve の --skip-gap と同じ)
    #[arg(long, value_parser = clap::value_parser!(i32).range(0..))]
    skip_gap: Option<i32>,
    /// 短い読みのノード数 (serve の --skip-nodes と同じ)
    #[arg(long, default_value_t = 1_000_000, value_parser = clap::value_parser!(u64).range(1..))]
    skip_nodes: u64,
    /// 読む台の本読みの条件の指紋 (台帳にある条件)。その条件の読みを優先して組む (serve と同じ)。
    /// 繰り返すと条件ごとに数える。省くと条件を問わずノード数の大きい読みを使う
    #[arg(long)]
    fingerprint: Vec<String>,
    /// 木の id から優先する本読みの指紋への対応を記した JSON ファイル。各木でその条件の読みを優先する
    #[arg(long, conflicts_with = "fingerprint")]
    fingerprints_by_tree: Option<PathBuf>,
    /// キューの行で opts.opp_n を省いたときの既定
    #[arg(long, default_value_t = 2)]
    opp_n: usize,
    /// キューの行で opts.stop を省いたときの既定
    #[arg(long, default_value_t = 300)]
    stop: i32,
    /// キューの行で opts.stop_run を省いたときの既定
    #[arg(long, default_value_t = 1)]
    stop_run: usize,
    /// キューの行で opts.rounds を省いたときの既定
    #[arg(long, default_value_t = 3)]
    rounds: usize,
    /// キューの行で opts.extend を省いたときの既定
    #[arg(long, default_value_t = 0)]
    extend: usize,
    /// キューの行で opts.extend_rounds を省いたときの既定
    #[arg(long, default_value_t = 1)]
    extend_rounds: usize,
    /// キューの行で opts.settle_rounds を省いたときの既定
    #[arg(long, default_value_t = 0)]
    settle_rounds: usize,
    /// キューの行で opts.draw を省いたときの既定
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    draw: i32,
    /// 1 木 1 行の JSON で出す
    #[arg(long)]
    json: bool,
    /// 組めた所までの木を `<DIR>/<id>/<own>/<指紋 (省いたときは any)>/` に、読み終わった木と同じ形
    /// (`d*.jsonl`・`node_moves.tsv`) で書き、根ごとの main を `snapshot.json` に書く。
    /// DIR はこの実行で作るので、無い dir を渡す
    #[arg(long, value_name = "DIR")]
    snapshot_root: Option<PathBuf>,
    /// 木ごとの判定を保存し、同じ入力の判定を再利用する (写しの外の専用 dir)
    #[arg(long, value_name = "DIR")]
    memo_dir: Option<PathBuf>,
    /// 写しに途中の登録可否と、読み込んだ台帳の範囲・SHA-256 を添える
    #[arg(long, requires = "snapshot_root")]
    partial_registration: bool,
    /// 台帳の先頭から読むバイト数 (改行の直後まで)
    #[arg(long, requires = "partial_registration")]
    journal_bytes: Option<u64>,
    /// 除外する行の先頭バイト位置を昇順に 1 行 1 件で書いたファイル
    #[arg(long, requires = "partial_registration")]
    exclude_offsets: Option<PathBuf>,
}

/// 木 1 本 (`bw` の行は手番ごとに 1 本) の見積もり。
#[derive(Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub(super) struct Estimate {
    pub id: String,
    pub own: String,
    /// 入力の行番号 (1 始まり)
    pub line: usize,
    /// 優先した読み条件の指紋 (省いたときは null)
    pub fingerprint: Option<String>,
    /// 止まった時点で台帳の読みで組めた局面 (短い読みで本読みを省いた局面を含み、唯一手の局面は除く)
    pub reused: usize,
    /// 組み立てが止まった所で読みの無い局面 (短い読みを待つ局面を含む)。同じ読みの選び方で組む
    /// 木が全体で読む量の下限
    pub next: usize,
    /// 台帳だけで最後まで組めた
    pub finished: bool,
    /// 止まった (または終えた) 伸ばし直しの回数
    pub round: usize,
    /// 止まった (または終えた) settle の回数。`settle_ignore_merged` の木では合流だけの回を除く
    pub settle_rounds_used: usize,
    /// 合流だけで終わった settle の回数
    pub settle_rounds_merged: usize,
}

/// `--snapshot-root` の木ごとの要約のファイル名。
const SNAPSHOT: &str = "snapshot.json";

/// `snapshot.json` の中身。見積もりの行と、根ごとの main。
#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(flatten)]
    estimate: &'a Estimate,
    mains: Vec<MainLine>,
}

/// 条件を指定しないときの台帳の引き方。本読みも短い読みも条件を問わず使う。
struct AnyCondition<'a> {
    journal: &'a Journal,
    skip_nodes: u64,
}

impl Readings for AnyCondition<'_> {
    fn get(&self, key: &str) -> Option<&Reading> {
        self.journal.get_preferred(key, None)
    }
    fn get_preferred(&self, key: &str, _: Option<&str>) -> Option<&Reading> {
        self.journal.get_preferred(key, None)
    }
    fn condition(&self, key: &str, _: Option<&str>) -> Option<&str> {
        self.journal.condition(key, None)
    }
    fn shallow(&self, key: &str, _: &str) -> Option<&Reading> {
        self.journal.any_shallow(key, self.skip_nodes)
    }
}

fn tree_conditions(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    use serde::de::{Deserializer, MapAccess, Visitor};
    struct Conditions;
    impl<'de> Visitor<'de> for Conditions {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("木の id と本読みの指紋の対応表")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((id, fp)) = entries.next_entry()? {
                if map.insert(id, fp).is_some() {
                    return Err(serde::de::Error::custom("木の id が重複しています"));
                }
            }
            Ok(map)
        }
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let map = de.deserialize_map(Conditions)?;
    de.end()?;
    Ok(map)
}

pub(super) fn run(args: EstimateArgs) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut cache = args
        .memo_dir
        .as_deref()
        .filter(|_| args.partial_registration)
        .map(super::journal::Validation::load);
    let journal = if args.partial_registration {
        use std::io::BufRead;
        let mut offsets = args
            .exclude_offsets
            .as_ref()
            .map(std::fs::File::open)
            .transpose()?
            .into_iter()
            .flat_map(|f| std::io::BufReader::new(f).lines())
            .map(|line| -> Result<u64> { Ok(line?.parse()?) });
        let mut next = offsets.next().transpose()?;
        let journal =
            Journal::snapshot_with(&args.journal, args.journal_bytes, cache.as_mut(), |line| {
                let start = bytes;
                hash.update(line);
                bytes += line.len() as u64;
                if next == Some(start) {
                    next = offsets.next().transpose()?;
                    return Ok(false);
                }
                ensure!(next.is_none_or(|n| n >= bytes), "除外位置が行頭ではないか順序が不正です");
                Ok(true)
            })?;
        ensure!(next.is_none(), "除外位置が台帳の範囲外です");
        journal
    } else {
        Journal::snapshot(&args.journal)?
    };
    // 木ごとに数秒〜数十秒かかるので、数え終えた木から出す。
    estimate(&journal, &args, |e| {
        if args.json {
            println!("{}", serde_json::to_string(&e)?);
        } else {
            println!("{}", describe(&e));
        }
        Ok(())
    })?;
    if let (Some(cache), Some(dir)) = (cache, args.memo_dir.as_deref())
        && let Err(err) = cache.save(dir)
    {
        eprintln!("台帳の検査結果を保存できません: {err:#}");
    }
    if args.partial_registration
        && let Some(root) = args.snapshot_root
    {
        let range = serde_json::json!({"bytes": bytes, "sha256": format!("{:x}",hash.finalize())});
        write_atomic(&root.join("journal.json"), &range.to_string())?;
    }
    Ok(())
}

fn estimate(
    journal: &Journal,
    args: &EstimateArgs,
    mut emit: impl FnMut(Estimate) -> Result<()>,
) -> Result<()> {
    let defaults = Defaults {
        skip: args.skip_gap.map(|gap| Skip {
            gap,
            nodes: args.skip_nodes,
        }),
        // 行の opts.multipv・opts.nodes は解決後も行の値のまま残り、ここの値は使わない。
        multipv: 1,
        nodes: 1,
        opp_n: args.opp_n,
        stop: args.stop,
        stop_run: args.stop_run,
        rounds: args.rounds,
        extend: args.extend,
        extend_rounds: args.extend_rounds,
        settle_rounds: args.settle_rounds,
        draw: args.draw,
    };
    defaults.check()?;
    if let Some(dir) = &args.memo_dir {
        std::fs::create_dir_all(dir)?;
    }
    if let Some(root) = &args.snapshot_root {
        // 前の回のファイル (深い段の d*.jsonl など) や他の実行の出力が混ざらないよう、無い dir を
        // この実行で作れたときだけ書く。
        if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(root).with_context(|| {
            format!("--snapshot-root には無い dir を渡します: {}", root.display())
        })?;
    }
    if let (Some(memo), Some(root)) = (&args.memo_dir, &args.snapshot_root) {
        // 覚えのファイルが写しに混ざると、写しが覚えの有無で変わる。別名も実体で比べる。
        let (memo, root) = (std::fs::canonicalize(memo)?, std::fs::canonicalize(root)?);
        ensure!(
            !memo.starts_with(&root) && !root.starts_with(&memo),
            "--memo-dir と --snapshot-root は互いに含まない dir にします"
        );
    }
    let by_tree = args
        .fingerprints_by_tree
        .as_ref()
        .map(|path| tree_conditions(&std::fs::read(path)?))
        .transpose()
        .context("木ごとの指紋を読めません")?;
    for fp in args.fingerprint.iter().chain(by_tree.iter().flat_map(|m| m.values())) {
        if journal.condition_settings(fp).is_none_or(|s| s.shallow) {
            bail!("本読みの指紋が台帳にありません: {fp}");
        }
    }
    let mut preferred: Vec<Option<&str>> = Vec::new();
    for fp in &args.fingerprint {
        if !preferred.contains(&Some(fp.as_str())) {
            preferred.push(Some(fp));
        }
    }
    if preferred.is_empty() {
        preferred.push(None);
    }
    // 写しの再利用は出力規則を含めて同じ実行ファイルのときに限る。
    let program =
        if args.partial_registration && args.snapshot_root.is_some() && args.memo_dir.is_some() {
            super::journal::program()
        } else {
            None
        };
    read_checked_lines(&args.from, |line, root, n| {
        let resolved = line.resolve(&root, &defaults)?;
        let selected;
        let preferred = if let Some(map) = &by_tree {
            let fp = map
                .get(&line.id)
                .with_context(|| format!("木の指紋がありません: {}", line.id))?;
            selected = [Some(fp.as_str())];
            selected.as_slice()
        } else {
            preferred.as_slice()
        };
        for (own, preferred) in line
            .sides()
            .into_iter()
            .flat_map(|own| preferred.iter().map(move |fp| (own.clone(), *fp)))
        {
            // 出力先には書かないので、行の id を置くだけでよい。
            let mut tree = resolved.build(&own, &PathBuf::from(&line.id))?;
            let mut reuse = None;
            let tracked = reuse::Tracked::new(journal);
            let settings = preferred.and_then(|fp| journal.condition_settings(fp));
            if let Some(settings) = settings {
                configure_tree(&mut tree, settings)?;
                if let (Some(root), Some(dir), Some(program), Some(fp)) =
                    (&args.snapshot_root, &args.memo_dir, program, preferred)
                {
                    let cache = reuse::Reuse::new(
                        dir.join(&line.id).join(&own).join(format!("{fp}.snapshot")),
                        &tree,
                        fp,
                        n,
                        program,
                    )?;
                    if let Some(found) =
                        cache.restore(&root.join(&line.id).join(&own).join(fp), journal)?
                    {
                        emit(found)?;
                        continue;
                    }
                    reuse = Some(cache);
                }
            }
            let mut memo = args.memo_dir.as_ref().map(|dir| {
                Memo::load(
                    dir.join(&line.id)
                        .join(&own)
                        .join(format!("{}.memo", preferred.unwrap_or("any"))),
                )
            });
            let missing = match settings {
                Some(_) if reuse.is_some() => {
                    advance_until_missing(&mut tree, &tracked, memo.as_mut())?
                }
                Some(_) => advance_until_missing(&mut tree, journal, memo.as_mut())?,
                None => {
                    // 短い読みは条件を問わず引くので、条件はどれでもよい。台帳が空なら省略を判定する
                    // 局面が無い。
                    if tree.def.skip.is_some()
                        && let Some(settings) = journal.any_condition()
                    {
                        tree.configure_skip(settings)?;
                    }
                    let cache = AnyCondition {
                        journal,
                        skip_nodes: args.skip_nodes,
                    };
                    advance_until_missing(&mut tree, &cache, memo.as_mut())?
                }
            };
            let estimate = Estimate {
                id: line.id.clone(),
                own,
                line: n,
                fingerprint: preferred.map(str::to_owned),
                reused: tree.reading_counts().0
                    + tree.nodes.values().filter(|node| node.skipped.is_some()).count(),
                next: missing.len(),
                finished: tree.finished,
                round: tree.round,
                settle_rounds_used: tree.settle_rounds_used,
                settle_rounds_merged: tree.settle_rounds_merged,
            };
            if let Some(root) = &args.snapshot_root {
                let dir = root
                    .join(&estimate.id)
                    .join(&estimate.own)
                    .join(estimate.fingerprint.as_deref().unwrap_or("any"));
                // 同じ id・手番・条件の行が 2 つあると、後の行が先の行の出力に重なる。
                ensure!(!dir.exists(), "同じ木の出力先が重なります: {}", dir.display());
                let mains = tree.write_snapshot(&dir, &missing, args.partial_registration)?;
                write_atomic(
                    &dir.join(SNAPSHOT),
                    &serde_json::to_string(&Snapshot {
                        estimate: &estimate,
                        mains,
                    })?,
                )?;
                if let Some(cache) = reuse
                    && let Err(err) = cache.save(&dir, tracked)
                {
                    eprintln!("写しを再利用するための保存に失敗しました: {err:#}");
                }
            }
            if let Some(memo) = memo {
                memo.save()?;
            }
            emit(estimate)?;
        }
        Ok(())
    })
}

/// 読みが足りなくなるか最後まで組めるまで進め、足りない局面を返す。
fn advance_until_missing(
    tree: &mut Tree,
    cache: &impl Readings,
    mut memo: Option<&mut Memo>,
) -> Result<BTreeSet<String>> {
    while !tree.finished && !tree.failed {
        let missing = tree.advance_with_memo(cache, memo.as_deref_mut())?;
        if !missing.is_empty() {
            return Ok(missing.into_iter().map(|(key, _)| key).collect());
        }
    }
    Ok(BTreeSet::new())
}

fn describe(e: &Estimate) -> String {
    let stage = if e.finished {
        format!(
            "台帳だけで最後まで組める (伸ばし直し {} 回・settle {} 回・合流だけの回 {})",
            e.round, e.settle_rounds_used, e.settle_rounds_merged
        )
    } else if e.settle_rounds_used > 0 {
        format!(
            "settle {} 回目で止まる (合流だけの回 {})",
            e.settle_rounds_used, e.settle_rounds_merged
        )
    } else if e.round > 0 {
        format!("伸ばし直し {} 回目で止まる", e.round)
    } else {
        "最初の展開で止まる".to_owned()
    };
    let condition =
        e.fingerprint.as_deref().map_or("条件を問わない", |fp| &fp[..fp.len().min(8)]);
    format!(
        "{}\t{}\t{}\t台帳から組める局面 {}\t次に読む局面 {}\t{}",
        e.id, e.own, condition, e.reused, e.next, stage
    )
}

#[cfg(test)]
mod tests {
    use super::super::journal::Settings;
    use super::super::model::child;
    use super::super::tests::{reading, settings};
    use super::*;
    use std::io::Write;

    const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";

    fn args(journal: PathBuf, from: PathBuf, fingerprint: Vec<String>) -> EstimateArgs {
        EstimateArgs {
            journal,
            from,
            skip_gap: None,
            skip_nodes: 1_000_000,
            fingerprint,
            fingerprints_by_tree: None,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            rounds: 0,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            draw: 0,
            json: false,
            snapshot_root: None,
            memo_dir: None,
            partial_registration: false,
            journal_bytes: None,
            exclude_offsets: None,
        }
    }

    fn collect(journal: &Journal, args: &EstimateArgs) -> Vec<Estimate> {
        let mut out = Vec::new();
        estimate(journal, args, |e| {
            out.push(e);
            Ok(())
        })
        .unwrap();
        out
    }

    fn write_journal(path: &std::path::Path, rows: &[(Reading, &Settings)]) {
        let mut journal = Journal::open(path, &rows[0].1.fingerprint).unwrap();
        for (r, s) in rows {
            journal.append(r.clone(), s, "fixture".into()).unwrap();
        }
    }

    #[test]
    fn validation_reuses_only_matching_rows_and_checks_conflicts_across_appends() {
        use super::super::journal::Validation;
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        write_journal(&path, &[(reading(ROOT, &[("5i4h", 10)], &s), &s)]);
        let first = std::fs::read(&path).unwrap();
        let other = dir.path().join("other");
        write_journal(&other, &[(reading(ROOT, &[("5i4h", 20)], &s), &s)]);
        let second = std::fs::read(other).unwrap();
        let read = |skip_first: bool| {
            let mut cache = Validation::load(dir.path());
            let mut skip = skip_first;
            let journal = Journal::snapshot_with(&path, None, Some(&mut cache), |_| {
                Ok(!std::mem::take(&mut skip))
            })
            .unwrap();
            let hits = cache.hits;
            cache.save(dir.path()).unwrap();
            (hits, journal)
        };
        assert_eq!(read(false).0, 0);
        std::fs::write(&path, [first.clone(), second.clone()].concat()).unwrap();
        let (hits, journal) = read(false);
        assert_eq!(hits, 1);
        assert_eq!(journal.get_exact(ROOT, &s.fingerprint).unwrap().multipv[0].cp, 10);
        assert_eq!(read(false).0, 2);
        let (hits, journal) = read(true);
        assert_eq!(hits, 0);
        assert_eq!(journal.get_exact(ROOT, &s.fingerprint).unwrap().multipv[0].cp, 20);
        assert_eq!(read(true).0, 1);
        assert_eq!(read(false).0, 0);
        std::fs::write(&path, first).unwrap();
        assert_eq!(read(false).0, 0);
        std::fs::write(&path, second).unwrap();
        assert_eq!(read(false).0, 0);
        std::fs::write(dir.path().join(".journal-validation"), "broken").unwrap();
        assert_eq!(read(false).0, 0);
    }

    #[test]
    fn counts_reused_and_missing_and_leaves_an_unfinished_tail_untouched() {
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows_path = dir.path().join("rows.jsonl");
        std::fs::write(
            &rows_path,
            format!("{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":1}}\n"),
        )
        .unwrap();
        let root = reading(ROOT, &[("5i4h", 10), ("5i5h", 0), ("5i6h", -10)], &s);
        let picked: Vec<String> = root.multipv.iter().take(2).map(|p| p.mv.clone()).collect();

        let partial = dir.path().join("partial.jsonl");
        write_journal(&partial, &[(root.clone(), &s)]);
        let e = &collect(
            &Journal::snapshot(&partial).unwrap(),
            &args(partial.clone(), rows_path.clone(), vec![]),
        )[0];
        assert_eq!((e.reused, e.next, e.finished), (1, picked.len(), false));

        let full = dir.path().join("full.jsonl");
        let mut rows = vec![(root.clone(), &s)];
        for mv in &picked {
            let c = child(ROOT, mv).unwrap();
            rows.push((reading(&c, &[], &s), &s));
        }
        write_journal(&full, &rows);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&full)
            .unwrap()
            .write_all(b"{")
            .unwrap();
        let before = std::fs::read(&full).unwrap();
        let e =
            &collect(&Journal::snapshot(&full).unwrap(), &args(full.clone(), rows_path, vec![]))[0];
        assert_eq!((e.reused, e.next, e.finished), (1 + picked.len(), 0, true));
        assert_eq!(std::fs::read(&full).unwrap(), before);
    }

    #[test]
    fn snapshot_reuse_tracks_roots_and_missing_readings() {
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows = dir.path().join("rows");
        let journal = dir.path().join("ledger");
        let memo = dir.path().join("memo");
        let cached = memo.join("t/b").join(format!("{}.snapshot", s.fingerprint));
        let inner = memo.join("t/b").join(format!("{}.memo", s.fingerprint));
        let snapshot = |name: &str, root: &str, use_cache: bool| {
            let prefix = if name.starts_with("shifted") {
                "\n"
            } else {
                ""
            };
            std::fs::write(
                &rows,
                format!(r#"{prefix}{{"id":"t","root":"sfen {root} 1","own":"b","depth":2}}"#),
            )
            .unwrap();
            let mut a = args(journal.clone(), rows.clone(), vec![s.fingerprint.clone()]);
            a.partial_registration = true;
            a.memo_dir = use_cache.then(|| memo.clone());
            let out = dir.path().join(name);
            a.snapshot_root = Some(out.clone());
            let result = collect(&Journal::snapshot(&journal).unwrap(), &a);
            (result, super::super::journal::digest(&out).unwrap())
        };
        let next = child(ROOT, "5i4h").unwrap();
        write_journal(&journal, &[(reading(ROOT, &[("5i4h", 10)], &s), &s)]);
        let initial = snapshot("initial", ROOT, true);
        assert!(cached.is_file());
        std::fs::remove_file(&inner).unwrap();
        assert_eq!(snapshot("repeat", ROOT, true), initial);
        assert_eq!(snapshot("shifted", ROOT, true), snapshot("shifted-clean", ROOT, false));
        assert!(!inner.exists());
        let changed = snapshot("changed", &next, true);
        assert_ne!(changed, initial);
        assert_eq!(changed, snapshot("clean", &next, false));
        assert_eq!(snapshot("back", ROOT, true), initial);
        write_journal(&journal, &[(reading(&next, &[], &s), &s)]);
        let appended = snapshot("appended", ROOT, true);
        assert_ne!(appended, initial);
        assert_eq!(appended, snapshot("rebuilt", ROOT, false));
        std::fs::write(cached, "broken").unwrap();
        assert_eq!(snapshot("repaired", ROOT, true), appended);
    }

    #[test]
    fn partial_registration_hashes_complete_lines_and_requires_a_valued_move() {
        use sha2::{Digest, Sha256};
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows = dir.path().join("rows");
        let journal = dir.path().join("journal");
        std::fs::write(
            &rows,
            format!("{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":1}}\n"),
        )
        .unwrap();
        for ready in [false, true] {
            if ready {
                write_journal(&journal, &[(reading(ROOT, &[("5i4h", 10), ("5i5h", 0)], &s), &s)]);
            } else {
                std::fs::write(&journal, "").unwrap();
            }
            let bytes = std::fs::read(&journal).unwrap();
            std::fs::OpenOptions::new()
                .append(true)
                .open(&journal)
                .unwrap()
                .write_all(b"{")
                .unwrap();
            let root = dir.path().join(ready.to_string());
            let mut a = args(journal.clone(), rows.clone(), vec![]);
            a.snapshot_root = Some(root.clone());
            a.partial_registration = true;
            if ready {
                a.journal_bytes = Some(bytes.len() as u64);
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&journal)
                    .unwrap()
                    .write_all(b"}\n")
                    .unwrap();
            }
            run(a).unwrap();
            let read = |file: &str| {
                serde_json::from_slice::<serde_json::Value>(
                    &std::fs::read(root.join(file)).unwrap(),
                )
                .unwrap()
            };
            let status = read("t/b/any/registration_status.json");
            assert_eq!(status["partial"], true);
            assert_eq!(status["ready"], ready);
            assert!(status["missing"].as_u64().unwrap() > 0);
            let positions = status["missing_positions"].as_array().unwrap();
            assert_eq!(positions.len() as u64, status["missing"].as_u64().unwrap());
            if !ready {
                assert!(positions.iter().any(|key| key.as_str() == Some(ROOT)));
            }
            assert!(status["unsettled"].is_number());
            assert!(!root.join("t/b/any/STATUS").exists());
            assert_eq!(
                read("journal.json"),
                serde_json::json!({"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes))})
            );
            std::fs::write(&journal, "").unwrap();
        }
    }

    #[test]
    fn snapshot_writes_the_partial_tree_and_its_main_in_sente_values() {
        use super::super::output::MainEnd;
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows_path = dir.path().join("rows.jsonl");
        std::fs::write(
            &rows_path,
            format!("{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":1}}\n"),
        )
        .unwrap();
        let root = reading(ROOT, &[("5i4h", 10), ("5i5h", 0), ("5i6h", -10)], &s);
        let main = |journal: &std::path::Path, name: &str| {
            let snapshot_dir = dir.path().join(name).join("t/b/any");
            let mut a = args(journal.to_owned(), rows_path.clone(), vec![]);
            a.snapshot_root = Some(dir.path().join(name));
            collect(&Journal::snapshot(journal).unwrap(), &a);
            for name in ["d0.jsonl", "node_moves.tsv"] {
                assert!(snapshot_dir.join(name).is_file(), "{name}");
            }
            assert!(!snapshot_dir.join("own_nodes.tsv").exists());
            assert!(!snapshot_dir.join("registration_status.json").exists());
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(snapshot_dir.join(SNAPSHOT)).unwrap())
                    .unwrap();
            assert_eq!(json["id"], "t");
            json["mains"][0].clone()
        };

        // 根だけ読んだ木は、根の 1 位の手の先が読み待ち。
        let partial = dir.path().join("partial.jsonl");
        write_journal(&partial, &[(root.clone(), &s)]);
        let m = main(&partial, "partial-snap");
        assert_eq!((m["value"].as_i64(), m["direct"].as_i64()), (Some(10), Some(10)));
        assert_eq!(m["moves"].as_array().unwrap().len(), 1);
        assert_eq!(m["moves"][0]["move"], "5i4h");
        assert!(m["moves"][0]["direct"].is_null());
        assert_eq!(m["end"], serde_json::to_value(MainEnd::Unread).unwrap());

        // 子を読むと、後手の手番の局面の値も先手が + の向きで出る (子の 1 位は後手から見て -600)。
        let full = dir.path().join("full.jsonl");
        let mut rows = vec![(root.clone(), &s)];
        for mv in ["5i4h", "5i5h"] {
            rows.push((reading(&child(ROOT, mv).unwrap(), &[], &s), &s));
        }
        write_journal(&full, &rows);
        let m = main(&full, "full-snap");
        assert_eq!(m["value"].as_i64(), Some(600));
        let moves = m["moves"].as_array().unwrap();
        assert_eq!(moves.len(), 2);
        assert_eq!(
            (moves[0]["value"].as_i64(), moves[0]["direct"].as_i64()),
            (Some(600), Some(600))
        );
        assert_eq!((moves[1]["value"].as_i64(), moves[1]["ply"].as_i64()), (Some(600), Some(2)));
        assert_eq!(m["end"], serde_json::to_value(MainEnd::Outside).unwrap());

        let memo = dir.path().join("memo");
        let snapshot = |name: &str, memo_dir| {
            let mut a = args(full.clone(), rows_path.clone(), vec![]);
            let root = dir.path().join(name);
            a.memo_dir = memo_dir;
            a.snapshot_root = Some(root.clone());
            a.rounds = 1;
            a.settle_rounds = 2;
            a.partial_registration = true;
            a.json = true;
            run(a).unwrap();
            super::super::journal::digest(&root).unwrap()
        };
        let expected = snapshot("plain", None);
        assert_eq!(snapshot("cold", Some(memo.clone())), expected);
        assert!(memo.join("t/b/any.memo").is_file());
        assert_eq!(snapshot("warm", Some(memo)), expected);

        // 前の回の出力が残る dir には書かない。
        let mut a = args(full.clone(), rows_path.clone(), vec![]);
        a.snapshot_root = Some(dir.path().join("full-snap"));
        assert!(estimate(&Journal::snapshot(&full).unwrap(), &a, |_| Ok(())).is_err());

        // 覚えの dir と写しの dir が互いに含むと、覚えのファイルが写しに混ざる。
        for (memo_dir, root) in [("nest", "nest/t"), ("snap-in/memo", "snap-in")] {
            let mut a = args(full.clone(), rows_path.clone(), vec![]);
            a.memo_dir = Some(dir.path().join(memo_dir));
            a.snapshot_root = Some(dir.path().join(root));
            a.partial_registration = true;
            assert!(estimate(&Journal::snapshot(&full).unwrap(), &a, |_| Ok(())).is_err());
        }
    }

    #[test]
    fn short_reading_skips_count_as_reused_with_and_without_a_condition() {
        let dir = tempfile::tempdir().unwrap();
        let (_, journal, s, _) = super::super::tests::skip_fixture(dir.path(), 0, -500);
        drop(journal);
        let path = dir.path().join("skip-journal.jsonl");
        let rows_path = dir.path().join("rows.jsonl");
        std::fs::write(
            &rows_path,
            format!(
                "{{\"id\":\"s\",\"root\":\"sfen {ROOT} 1\",\"own\":\"w\",\"depth\":1,\"opts\":{{\"opp_n\":1}}}}\n"
            ),
        )
        .unwrap();
        let snapshot = Journal::snapshot(&path).unwrap();
        // 同じ指紋を重ねても 1 回だけ数える。
        for fingerprint in [vec![], vec![s.fingerprint.clone(), s.fingerprint.clone()]] {
            let mut a = args(path.clone(), rows_path.clone(), fingerprint);
            a.skip_gap = Some(500);
            a.skip_nodes = 10;
            let out = collect(&snapshot, &a);
            assert_eq!(out.len(), 1);
            // 根の本読みと、短い読みで本読みを省いた子。省いた子の 1 位の先は読みが無い。
            assert_eq!((out[0].reused, out[0].next, out[0].finished), (2, 1, false));
        }
        let mut snapshot = snapshot;
        assert!(snapshot.stage_appends(dir.path()).is_err());
    }

    #[test]
    fn each_fingerprint_prefers_its_own_condition() {
        let first = settings();
        let second = first.with_overrides(first.multipv, first.nodes + 1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let rows_path = dir.path().join("rows.jsonl");
        // 相手の手番の局面から 1 段。条件ごとに 1 位の手が違い、読みは first の手の先にだけある。
        let key = child(ROOT, "5i4h").unwrap();
        std::fs::write(
            &rows_path,
            format!(
                "{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1 moves 5i4h\",\"own\":\"b\",\"depth\":2,\"opts\":{{\"opp_n\":1}}}}\n"
            )
            .replace(&format!("sfen {ROOT} 1 moves 5i4h"), &format!("sfen {key} 2")),
        )
        .unwrap();
        let mine = reading(&key, &[("5a4b", 10)], &first);
        let theirs = reading(&key, &[("5a6b", 10)], &second);
        let after = child(&key, "5a4b").unwrap();
        let path = dir.path().join("j.jsonl");
        write_journal(
            &path,
            &[
                (mine, &first),
                (theirs, &second),
                (reading(&after, &[], &first), &first),
            ],
        );
        let journal = Journal::snapshot(&path).unwrap();
        let out = collect(
            &journal,
            &args(
                path.clone(),
                rows_path.clone(),
                vec![first.fingerprint.clone(), second.fingerprint.clone()],
            ),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].fingerprint.as_deref(), Some(first.fingerprint.as_str()));
        assert!(out[0].reused > out[1].reused);
        assert!(out[1].next > 0);
        assert!(tree_conditions(br#"{"t":"a","t":"b"}"#).is_err());
        let map = dir.path().join("conditions.json");
        let mut per_tree = args(path.clone(), rows_path.clone(), vec![]);
        per_tree.fingerprints_by_tree = Some(map.clone());
        let row = std::fs::read_to_string(&rows_path).unwrap();
        std::fs::write(&rows_path, format!("{row}{}", row.replace(r#""t""#, r#""u""#))).unwrap();
        std::fs::write(
            &map,
            serde_json::json!({"t":second.fingerprint,"u":first.fingerprint}).to_string(),
        )
        .unwrap();
        let chosen = collect(&journal, &per_tree);
        assert_eq!(chosen.len(), 2);
        assert_eq!((chosen[0].reused, chosen[1].reused), (out[1].reused, out[0].reused));
        std::fs::write(&map, "{}").unwrap();
        assert!(estimate(&journal, &per_tree, |_| Ok(())).is_err());
        let err = estimate(&journal, &args(path, rows_path, vec!["0".repeat(64)]), |_| Ok(()))
            .unwrap_err();
        assert!(err.to_string().contains("指紋が台帳にありません"));
    }
}
