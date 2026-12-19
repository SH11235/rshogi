//! 積む前の木の行を、エンジンを起動せず台帳の読みだけで組み立て、台帳から組める局面と
//! 次に読む局面を数える。
//!
//! 同じ局面に複数の条件の読みがあると、serve は読む台の条件の読みを優先するので、どの台に
//! 配られるかで木の形と新しく読む局面が変わる。`--fingerprint` で台の条件を指定すると serve と
//! 同じ選び方で組み、繰り返すと条件ごとに数える。省くと条件を問わずノード数の大きい読みを使う。
//! 読みの無い局面の先は読むまで形が決まらないので、次に読む局面は全体の量ではなく下限になる。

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
use std::collections::BTreeSet;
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
#[derive(Debug, Serialize, PartialEq, Eq)]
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
    /// 止まった (または終えた) settle の回数
    pub settle_rounds_used: usize,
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

pub(super) fn run(args: EstimateArgs) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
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
        let journal = Journal::snapshot_with(&args.journal, args.journal_bytes, |line| {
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
    for fp in &args.fingerprint {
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
    read_checked_lines(&args.from, |line, root, n| {
        let resolved = line.resolve(&root, &defaults)?;
        for (own, preferred) in line
            .sides()
            .into_iter()
            .flat_map(|own| preferred.iter().map(move |fp| (own.clone(), *fp)))
        {
            // 出力先には書かないので、行の id を置くだけでよい。
            let mut tree = resolved.build(&own, &PathBuf::from(&line.id))?;
            let mut memo = args.memo_dir.as_ref().map(|dir| {
                Memo::load(
                    dir.join(&line.id)
                        .join(&own)
                        .join(format!("{}.memo", preferred.unwrap_or("any"))),
                )
            });
            let missing = match preferred.and_then(|fp| journal.condition_settings(fp)) {
                // serve と同じく、台の条件に行の MultiPV・ノード数を重ねた条件を木の条件にする。
                Some(settings) => {
                    configure_tree(&mut tree, settings)?;
                    advance_until_missing(&mut tree, journal, memo.as_mut())?
                }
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
            "台帳だけで最後まで組める (伸ばし直し {} 回・settle {} 回)",
            e.round, e.settle_rounds_used
        )
    } else if e.settle_rounds_used > 0 {
        format!("settle {} 回目で止まる", e.settle_rounds_used)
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
    fn partial_registration_uses_the_preferred_reading_in_a_frozen_copy() {
        use super::super::{master_table, register};
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            args: register::RegisterArgs,
        }
        let s = settings();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let rows = dir.join("rows");
        std::fs::write(
            &rows,
            format!("{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":2}}\n"),
        )
        .unwrap();
        let journal = dir.join("journal");
        write_journal(&journal, &[(reading(ROOT, &[("5i4h", 130), ("5i5h", 0)], &s), &s)]);
        let mut a = args(journal, rows, vec![s.fingerprint.clone()]);
        a.snapshot_root = Some(dir.join("snap"));
        a.partial_registration = true;
        run(a).unwrap();
        let tree = dir.join("snap/t/b").join(&s.fingerprint);
        let status: serde_json::Value =
            serde_json::from_slice(&std::fs::read(tree.join("registration_status.json")).unwrap())
                .unwrap();
        assert_eq!(status["fingerprint"], s.fingerprint);
        let master = dir.join("moves.tsv");
        std::fs::write(&master, master_table::format_master(&[])).unwrap();
        let register = || {
            let cli = Cli::try_parse_from([
                "register",
                "--master",
                master.to_str().unwrap(),
                "--since",
                "test",
                "--conflicts",
                dir.join("conflicts").to_str().unwrap(),
                "--apply",
                tree.to_str().unwrap(),
            ])
            .unwrap();
            register::run(cli.args)
        };
        assert!(register().is_err());
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        register().unwrap();
        let rows = master_table::parse_master(&std::fs::read_to_string(master).unwrap()).unwrap();
        assert!(rows.iter().any(|row| row.get("key") == ROOT
            && row.get("move") == "5i4h"
            && row.get("evals") == "130"));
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
    fn snapshot_refuses_rows_that_write_to_the_same_place() {
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows_path = dir.path().join("rows.jsonl");
        let row =
            format!("{{\"id\":\"t\",\"root\":\"sfen {ROOT} 1\",\"own\":\"b\",\"depth\":1}}\n");
        std::fs::write(&rows_path, format!("{row}{row}")).unwrap();
        let path = dir.path().join("j.jsonl");
        write_journal(&path, &[(reading(ROOT, &[], &s), &s)]);
        let mut a = args(path.clone(), rows_path, vec![]);
        a.snapshot_root = Some(dir.path().join("snap"));
        let err = estimate(&Journal::snapshot(&path).unwrap(), &a, |_| Ok(())).unwrap_err();
        assert!(format!("{err:#}").contains("重なります"), "{err:#}");
    }

    #[test]
    fn snapshot_main_passes_a_single_legal_position_before_its_child_is_read() {
        use super::super::output::MainEnd;
        use super::super::tests::SINGLE_LEGAL;
        let s = settings();
        let dir = tempfile::tempdir().unwrap();
        let rows_path = dir.path().join("rows.jsonl");
        std::fs::write(
            &rows_path,
            format!(
                "{{\"id\":\"s\",\"root\":\"sfen {SINGLE_LEGAL} 2\",\"own\":\"w\",\"depth\":1}}\n"
            ),
        )
        .unwrap();
        // 台帳には木と関係の無い局面の読みだけを置く。
        let path = dir.path().join("j.jsonl");
        write_journal(&path, &[(reading(ROOT, &[], &s), &s)]);
        let mut a = args(path.clone(), rows_path, vec![]);
        a.snapshot_root = Some(dir.path().join("snap"));
        let e = &collect(&Journal::snapshot(&path).unwrap(), &a)[0];
        assert_eq!(e.next, 1);
        let json: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("snap/s/w/any").join(SNAPSHOT)).unwrap(),
        )
        .unwrap();
        let m = &json["mains"][0];
        assert_eq!(m["moves"][0]["move"], "1a1b");
        assert!(m["moves"][0]["value"].is_null());
        assert_eq!(m["end"], serde_json::to_value(MainEnd::Unread).unwrap());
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
    fn short_reading_only_journal_still_skips_without_a_condition() {
        use super::super::tests::SINGLE_LEGAL;
        let s = settings();
        let short = s.for_shallow(10).unwrap();
        let dir = tempfile::tempdir().unwrap();
        // 根は唯一手なので本読みが要らず、子は短い読みだけで本読みを省ける。
        let next = child(SINGLE_LEGAL, "1a1b").unwrap();
        let mut probe = reading(&next, &[], &short);
        probe.multipv[0].cp = 0;
        probe.multipv[1].cp = -500;
        probe.multipv.truncate(2);
        probe.bestmove = probe.multipv[0].mv.clone();
        probe.tag = "serve:shallow".into();
        let path = dir.path().join("j.jsonl");
        write_journal(&path, &[(probe, &short)]);
        let rows_path = dir.path().join("rows.jsonl");
        std::fs::write(
            &rows_path,
            format!(
                "{{\"id\":\"s\",\"root\":\"sfen {SINGLE_LEGAL} 2\",\"own\":\"w\",\"depth\":1}}\n"
            ),
        )
        .unwrap();
        let mut a = args(path.clone(), rows_path, vec![]);
        a.skip_gap = Some(500);
        a.skip_nodes = 10;
        let out = collect(&Journal::snapshot(&path).unwrap(), &a);
        assert_eq!((out[0].reused, out[0].next), (1, 1));
        let offsets = dir.path().join("offsets");
        std::fs::write(&offsets, "0\n").unwrap();
        a.partial_registration = true;
        a.exclude_offsets = Some(offsets);
        let root = dir.path().join("snap");
        a.snapshot_root = Some(root.clone());
        run(a).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("s/w/any/snapshot.json")).unwrap())
                .unwrap();
        assert_eq!(snapshot["reused"], 0);
        assert_eq!(
            std::fs::metadata(path).unwrap().len(),
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(root.join("journal.json")).unwrap()
            )
            .unwrap()["bytes"]
                .as_u64()
                .unwrap()
        );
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
        let err = estimate(&journal, &args(path, rows_path, vec!["0".repeat(64)]), |_| Ok(()))
            .unwrap_err();
        assert!(err.to_string().contains("指紋が台帳にありません"));
    }
}
