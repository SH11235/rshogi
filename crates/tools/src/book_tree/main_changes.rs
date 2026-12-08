//! 元データ間の main の変更と、その到達経路・応手の継続を報告する。
use super::{
    master_index::MasterIndex,
    master_table::{self, Row},
    schema::Schema,
    walk,
};
use crate::{book_db::position_from_sfen, common::io::write_atomic};
use anyhow::{Context, Result, ensure};
use clap::Args;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

#[derive(Args, Debug)]
pub(super) struct MainChangesArgs {
    /// 比較元の moves.tsv
    #[arg(long)]
    before: PathBuf,
    /// 比較先の moves.tsv
    #[arg(long)]
    master: PathBuf,
    /// 変更一覧 TSV
    #[arg(long)]
    out: PathBuf,
    /// 相手の手の頻度 (キー順のテキスト .db)
    #[arg(long)]
    opp_freq: Option<PathBuf>,
    /// master walk の表。指定時は重みと最初に通った経路をこの表から取得する
    #[arg(long)]
    walk: Option<PathBuf>,
    /// master cycles の適用表
    #[arg(long)]
    cycles: Option<PathBuf>,
    /// master audit の適用時の表
    #[arg(long)]
    audit: Option<PathBuf>,
    /// master hold-early の適用時の表
    #[arg(long)]
    hold_early: Option<PathBuf>,
    /// 頻度による辿りの手数上限 (補完探索は 20 手以内)
    #[arg(long, default_value_t = 80)]
    max_ply: usize,
    /// 頻度で辿る手の局数の下限
    #[arg(long, default_value_t = 3)]
    min_games: u64,
    /// 頻度で辿る重みの下限
    #[arg(long, default_value_t = 1e-5)]
    weight_floor: f64,
    /// 変更局面数・頻度の進行回数の上限。補完探索は訪問局面数が上限に達すると打ち切る
    #[arg(long, default_value_t = 100_000)]
    max_positions: usize,
}

fn table(
    path: &Path,
    required: &[&str],
    mut visit: impl FnMut(&BTreeMap<String, String>) -> Result<()>,
) -> Result<()> {
    let mut lines = BufReader::new(File::open(path)?).lines();
    let header = lines.next().transpose()?.context("表に見出しがありません")?;
    let columns: Vec<_> = header.split('\t').collect();
    ensure!(
        columns.iter().collect::<BTreeSet<_>>().len() == columns.len(),
        "表の列名が重複しています"
    );
    ensure!(
        required.iter().all(|c| columns.contains(c)),
        "表の必須列がありません: {}",
        path.display()
    );
    for (i, line) in lines.enumerate() {
        let line = line?;
        let cells: Vec<_> = line.split('\t').collect();
        ensure!(cells.len() == columns.len(), "表の列数が違います: {}:{}", path.display(), i + 2);
        visit(&columns.iter().zip(cells).map(|(k, v)| (k.to_string(), v.to_string())).collect())?;
    }
    Ok(())
}

struct Change {
    old: Row,
    new: Row,
    weight: f64,
    path: Option<Vec<String>>,
    reason: &'static str,
}

fn main_row(index: &mut MasterIndex, key: &str) -> Result<Option<Row>> {
    let rows = index.rows(key)?;
    let mut mains = rows.into_iter().filter(|r| r.get("role") == "main");
    let main = mains.next();
    ensure!(mains.next().is_none(), "main が重複しています: {key}");
    Ok(main)
}

fn label(key: &str, usi: &str) -> Result<String> {
    let pos = position_from_sfen(&format!("{key} 1"))?;
    let mv = super::kif_tree::checked_move(&pos, usi)?;
    let text = crate::kif::move_text(&pos, mv, None)?;
    Ok(format!(
        "{}{}",
        if walk::black_to_move(key) {
            "▲"
        } else {
            "△"
        },
        text.split('(').next().unwrap_or_default()
    ))
}

fn path_text(path: &[String]) -> Result<String> {
    let mut key = super::reply_graph::HIRATE_KEY.to_owned();
    let mut labels = Vec::new();
    for mv in path {
        labels.push(label(&key, mv)?);
        key = walk::advance(&key, mv)?;
    }
    Ok(labels.join(" "))
}

fn value(row: &Row) -> Result<String> {
    Ok(master_table::mean_eval(row.get("evals"))?
        .map(|v| {
            let v = i64::from(v)
                * if walk::black_to_move(row.get("key")) {
                    1
                } else {
                    -1
                };
            format!("{v:+}")
        })
        .unwrap_or_default())
}

struct WalkBudget {
    remaining: usize,
}
impl walk::Tagger for WalkBudget {
    fn start(&mut self, _: &str) -> Result<u32> {
        Ok(0)
    }
    fn step(&mut self, _: u32, _: &str, _: &str, _: &str) -> Result<u32> {
        ensure!(self.remaining > 0, "頻度の辿りが --max-positions を超えました");
        self.remaining -= 1;
        Ok(0)
    }
    fn coarsen(&mut self, _: u32) -> u32 {
        0
    }
}

fn add_walk(changes: &mut BTreeMap<String, Change>, moves: &[String], weight: f64) -> Result<()> {
    ensure!(weight.is_finite() && weight >= 0.0, "辿りの重みが不正です");
    let mut key = super::reply_graph::HIRATE_KEY.to_owned();
    let mut seen = BTreeSet::new();
    for (i, mv) in moves.iter().enumerate() {
        if seen.insert(key.clone())
            && let Some(c) = changes.get_mut(&key)
        {
            c.path.get_or_insert_with(|| moves[..i].to_vec());
            c.weight += weight;
            ensure!(c.weight.is_finite(), "辿りの重みの合計が大きすぎます");
        }
        key = walk::advance(&key, mv)?;
    }
    Ok(())
}

fn early(row: &Row) -> bool {
    row.get("ply").parse::<u64>().is_ok_and(|ply| ply < 20)
}

fn routes(
    index: &mut MasterIndex,
    changes: &mut BTreeMap<String, Change>,
    args: &MainChangesArgs,
) -> Result<()> {
    let start = super::reply_graph::HIRATE_KEY.to_owned();
    let mut parents = BTreeMap::from([(start.clone(), None::<(String, String)>)]);
    let mut queue = VecDeque::from([(start, 0usize)]);
    let mut pending = changes.values().filter(|c| c.path.is_none() && early(&c.new)).count();
    while pending > 0
        && let Some((key, depth)) = queue.pop_front()
    {
        if let Some(c) = changes.get_mut(&key).filter(|c| c.path.is_none() && early(&c.new)) {
            let mut at = key.as_str();
            let mut path = Vec::new();
            while let Some(Some((parent, mv))) = parents.get(at) {
                path.push(mv.clone());
                at = parent;
            }
            path.reverse();
            c.path = Some(path);
            pending -= 1;
        }
        if pending == 0 {
            break;
        }
        if depth >= 20 || parents.len() >= args.max_positions {
            continue;
        }
        for row in index.rows(&key)? {
            if !matches!(row.get("role"), "main" | "alt") || !early(&row) {
                continue;
            }
            let child = walk::advance(&key, row.get("move"))?;
            if !parents.contains_key(&child) {
                if parents.len() >= args.max_positions {
                    break;
                }
                parents.insert(child.clone(), Some((key.clone(), row.get("move").to_owned())));
                queue.push_back((child, depth + 1));
            }
        }
    }
    Ok(())
}

fn classify(changes: &mut BTreeMap<String, Change>, args: &MainChangesArgs) -> Result<()> {
    if let Some(path) = &args.audit {
        table(path, &["key", "main", "best"], |r| {
            if let Some(c) = changes.get_mut(&r["key"])
                && r["main"] != r["best"]
                && r["best"] == c.new.get("move")
            {
                c.reason = "audit";
            }
            Ok(())
        })?;
    }
    if let Some(path) = &args.hold_early {
        table(path, &["key", "old_main", "new_main", "class"], |r| {
            if let Some(c) = changes.get_mut(&r["key"]) {
                if r["class"] == "hold" && r["old_main"] == c.new.get("move") {
                    c.reason = "hold";
                }
                if r["class"] == "replace" && r["new_main"] == c.new.get("move") {
                    c.reason = "early-replace";
                }
            }
            Ok(())
        })?;
    }
    if let Some(path) = &args.cycles {
        table(path, &["key", "role", "new_main"], |r| {
            if let Some(c) = changes.get_mut(&r["key"])
                && r["role"] == "main"
                && r["new_main"] == c.new.get("move")
            {
                c.reason = "cycle";
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn coverage(
    key: &str,
    mv: &str,
    freq: &rshogi_book::Book,
    index: &mut MasterIndex,
) -> Result<(u64, u64, String)> {
    let child = walk::advance(key, mv)?;
    // 継続率は直接キーだけを照合し、辿りの反転検索とは分ける。
    let mut counts = BTreeMap::<String, u64>::new();
    for entry in freq.entry_moves(&format!("{child} 1"))? {
        let n = counts.entry(entry.move_usi).or_default();
        *n = n.checked_add(entry.move_count).context("応手の局数が大きすぎます")?;
    }
    let mut total = 0u64;
    let mut covered = 0u64;
    let mut replies = Vec::new();
    for (mv, count) in counts {
        let next = walk::advance(&child, &mv)?;
        let has_main = main_row(index, &next)?.is_some();
        total = total.checked_add(count).context("応手の局数が大きすぎます")?;
        if has_main {
            covered = covered.checked_add(count).context("応手の局数が大きすぎます")?;
        }
        replies.push((
            count,
            mv.clone(),
            format!(
                "{} {} 局（{}）",
                label(&child, &mv)?,
                count,
                if has_main { "継続" } else { "出口" }
            ),
        ));
    }
    replies.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    Ok((
        covered,
        total,
        replies.into_iter().take(3).map(|r| r.2).collect::<Vec<_>>().join("、"),
    ))
}

/// 元データ間の変更を TSV に書き出す。
pub(super) fn run(args: MainChangesArgs) -> Result<()> {
    ensure!(
        args.max_positions > 0 && args.weight_floor.is_finite() && args.weight_floor > 0.0,
        "上限と重み下限は正にしてください"
    );
    let mut inputs = vec![
        ("before", args.before.as_path()),
        ("master", args.master.as_path()),
    ];
    for path in [
        &args.opp_freq,
        &args.walk,
        &args.cycles,
        &args.audit,
        &args.hold_early,
    ]
    .into_iter()
    .flatten()
    {
        inputs.push(("input", path));
    }
    super::audit::reject_same_file(&args.out, &inputs)?;
    let schema = Schema::load(None)?;
    let mut old = MasterIndex::open(&args.before, &schema)?;
    let mut new = MasterIndex::open(&args.master, &schema)?;
    let mut changes = BTreeMap::new();
    for row in master_table::read_rows(BufReader::new(File::open(&args.master)?))? {
        let (_, row) = row?;
        ensure!(
            row.get("ply").bytes().all(|b| b.is_ascii_digit()),
            "ply は空欄か非負整数にしてください"
        );
        if row.get("role") != "main" {
            continue;
        }
        if let Some(previous) = main_row(&mut old, row.get("key"))?
            && previous.get("move") != row.get("move")
        {
            ensure!(
                changes.len() < args.max_positions,
                "変更局面数が --max-positions を超えました"
            );
            main_row(&mut new, row.get("key"))?;
            label(row.get("key"), previous.get("move"))?;
            label(row.get("key"), row.get("move"))?;
            changes.insert(
                row.get("key").to_owned(),
                Change {
                    old: previous,
                    new: row,
                    weight: 0.0,
                    path: None,
                    reason: "registration-propagation",
                },
            );
        }
    }
    let frequency = args.opp_freq.as_deref().map(walk::open_freq).transpose()?;
    if let Some(path) = &args.walk {
        table(path, &["moves", "weight"], |r| {
            add_walk(
                &mut changes,
                &r["moves"].split_whitespace().map(str::to_owned).collect::<Vec<_>>(),
                r["weight"].parse()?,
            )
        })?;
    } else if !changes.is_empty()
        && let Some(freq) = &frequency
    {
        let mut src = walk::Sources {
            freq: Some(walk::book_probe(freq)),
            book: None,
        };
        let from = walk::WalkFrom {
            start: super::reply_graph::HIRATE_KEY,
            start_moves: &[],
            overrides: &HashMap::new(),
        };
        let options = walk::WalkOptions {
            max_ply: args.max_ply,
            floor: args.weight_floor,
            cont_max: 0,
            opp: walk::OppOptions {
                min_games: args.min_games,
                book_diff: 30,
                book_best: 0.9,
                book_first: false,
            },
        };
        for side in ["b", "w"] {
            let rows = walk::walk_using(
                &mut |key| Ok(main_row(&mut new, key)?.map(|r| r.get("move").to_owned())),
                &mut src,
                side,
                &from,
                &mut WalkBudget {
                    remaining: args.max_positions,
                },
                options,
            )?;
            for row in rows {
                add_walk(&mut changes, &row.moves, row.weight)?;
            }
        }
    }
    routes(&mut old, &mut changes, &args)?;
    classify(&mut changes, &args)?;
    let mut ordered: Vec<_> = changes.iter().collect();
    ordered.sort_by(|(ka, a), (kb, b)| {
        let pa = a.new.get("ply").trim_start_matches('0');
        let pb = b.new.get("ply").trim_start_matches('0');
        b.weight
            .total_cmp(&a.weight)
            .then(pa.len().cmp(&pb.len()))
            .then(pa.cmp(pb))
            .then(ka.cmp(kb))
    });
    let mut out = String::from(
        "key\tply\tside\told_main\tnew_main\told\tnew\told_evals\tnew_evals\told_value_black\tnew_value_black\told_value_kind\tnew_value_kind\told_source\tnew_source\tnew_since\torigin\tweight\tpath_status\tmoves\tpath\tcovered_games\treply_games\tcontinuation_rate\ttop_replies\n",
    );
    for (key, c) in ordered {
        let cov = frequency
            .as_ref()
            .map(|freq| coverage(key, c.new.get("move"), freq, &mut new))
            .transpose()?;
        let (covered, total, rate, top) = match cov {
            Some((n, d, top)) => (
                n.to_string(),
                d.to_string(),
                if d > 0 {
                    format!("{:.8}", n as f64 / d as f64)
                } else {
                    String::new()
                },
                top,
            ),
            None => Default::default(),
        };
        let cells = vec![
            key.clone(),
            c.new.get("ply").into(),
            if walk::black_to_move(key) {
                "先手"
            } else {
                "後手"
            }
            .into(),
            c.old.get("move").into(),
            c.new.get("move").into(),
            label(key, c.old.get("move"))?,
            label(key, c.new.get("move"))?,
            c.old.get("evals").into(),
            c.new.get("evals").into(),
            value(&c.old)?,
            value(&c.new)?,
            c.old.get("value_kind").into(),
            c.new.get("value_kind").into(),
            c.old.get("source").into(),
            c.new.get("source").into(),
            c.new.get("since").into(),
            c.reason.into(),
            format!("{:.8}", c.weight),
            if c.path.is_some() {
                "found"
            } else {
                "unreached"
            }
            .into(),
            c.path.as_ref().map(|p| p.join(" ")).unwrap_or_default(),
            c.path.as_ref().map(|p| path_text(p)).transpose()?.unwrap_or_default(),
            covered,
            total,
            rate,
            top,
        ];
        out.push_str(&cells.join("\t"));
        out.push('\n');
    }
    write_atomic(&args.out, &out)
}

#[cfg(test)]
mod tests {
    use super::super::reply_graph::HIRATE_KEY;
    use super::*;

    fn row(key: &str, mv: &str, role: &str, evals: &str, ply: &str) -> Row {
        master_table::test_row(&[
            ("key", key.into()),
            ("move", mv.into()),
            ("role", role.into()),
            ("evals", evals.into()),
            ("ply", ply.into()),
            ("tier", "wide".into()),
            ("since", "test".into()),
            ("source", "test".into()),
        ])
    }
    fn args(dir: &Path) -> MainChangesArgs {
        MainChangesArgs {
            before: dir.join("before.tsv"),
            master: dir.join("moves.tsv"),
            out: dir.join("changes.tsv"),
            opp_freq: None,
            walk: None,
            cycles: None,
            audit: None,
            hold_early: None,
            max_ply: 80,
            min_games: 3,
            weight_floor: 1e-5,
            max_positions: 1000,
        }
    }
    #[test]
    fn changes_use_before_values_routes_and_weighted_reply_coverage() {
        let d = tempfile::tempdir().unwrap();
        let a = args(d.path());
        let child = walk::advance(HIRATE_KEY, "2g2f").unwrap();
        let continued = walk::advance(&child, "8c8d").unwrap();
        let before = vec![
            row(HIRATE_KEY, "7g7f", "main", "10,11", "1"),
            row(HIRATE_KEY, "2g2f", "alt", "0", "1"),
            row(&child, "8c8d", "main", "-11,-12", "2"),
        ];
        let after = vec![
            row(HIRATE_KEY, "7g7f", "alt", "999", "1"),
            row(HIRATE_KEY, "2g2f", "main", "30", "1"),
            row(&child, "3c3d", "main", "-20", "2"),
            row(&continued, "2f2e", "main", "30", "3"),
        ];
        std::fs::write(&a.before, master_table::format_master(&before)).unwrap();
        std::fs::write(&a.master, master_table::format_master(&after)).unwrap();
        let freq = d.path().join("freq.db");
        std::fs::write(&freq,format!("#YANEURAOU-DB2016 1.00\nsfen {child} 1\n8c8d none 0 0 2\n3c3d none 0 0 1\n8c8d none 0 0 1\n")).unwrap();
        let walk = d.path().join("walk.tsv");
        std::fs::write(&walk, "weight\tmoves\n0.25\t2g2f 8c8d\n0.50\t2g2f 3c3d\n").unwrap();
        let mut a = a;
        a.opp_freq = Some(freq);
        a.walk = Some(walk);
        run(a).unwrap();
        let mut records = Vec::new();
        table(&d.path().join("changes.tsv"), &["key"], |r| {
            records.push(r.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(records.len(), 2);
        let r = records.iter().find(|r| r["key"] == HIRATE_KEY).unwrap();
        assert_eq!(r["old_value_black"], "+10");
        assert_eq!(r["new_value_black"], "+30");
        assert_eq!(r["old"], "▲７六歩");
        assert_eq!(r["covered_games"], "3");
        assert_eq!(r["reply_games"], "4");
        assert_eq!(r["continuation_rate"], "0.75000000");
        assert_eq!(r["weight"], "0.75000000");
        assert_eq!(r["path_status"], "found");
        let r = records.iter().find(|r| r["key"] == child).unwrap();
        assert_eq!(r["old_value_black"], "+12");
        assert_eq!(r["new_value_black"], "+20");
        assert_eq!(r["path"], "▲２六歩");
        assert_eq!(r["reply_games"], "0");
        let mut a = args(d.path());
        a.opp_freq = Some(d.path().join("freq.db"));
        run(a).unwrap();
        let first = std::fs::read(d.path().join("changes.tsv")).unwrap();
        let mut a = args(d.path());
        a.opp_freq = Some(d.path().join("freq.db"));
        run(a).unwrap();
        assert_eq!(first, std::fs::read(d.path().join("changes.tsv")).unwrap());
        let mut a = args(d.path());
        a.out = a.before.clone();
        assert!(run(a).is_err());
        let mut a = args(d.path());
        a.max_positions = 1;
        assert!(run(a).is_err());
    }
    #[test]
    fn routes_limit_and_early_scope_leave_unreached_rows() {
        let d = tempfile::tempdir().unwrap();
        let child = walk::advance(HIRATE_KEY, "2g2f").unwrap();
        for (limit, parent_ply, child_ply, expected) in [
            (1, "1", "2", "unreached"),
            (10, "1", "2", "found"),
            (10, "20", "2", "unreached"),
            (10, "1", "20", "unreached"),
        ] {
            let mut a = args(d.path());
            a.max_positions = limit;
            std::fs::write(
                &a.before,
                master_table::format_master(&[
                    row(HIRATE_KEY, "2g2f", "main", "0", parent_ply),
                    row(&child, "8c8d", "main", "0", child_ply),
                ]),
            )
            .unwrap();
            std::fs::write(
                &a.master,
                master_table::format_master(&[row(&child, "3c3d", "main", "0", child_ply)]),
            )
            .unwrap();
            run(a).unwrap();
            table(&d.path().join("changes.tsv"), &["path_status"], |r| {
                assert_eq!(r["path_status"], expected);
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn walk_keeps_first_route_outside_before_main_alt() {
        let d = tempfile::tempdir().unwrap();
        let mut a = args(d.path());
        let child = walk::advance(HIRATE_KEY, "2g2f").unwrap();
        std::fs::write(
            &a.before,
            master_table::format_master(&[
                row(HIRATE_KEY, "7g7f", "main", "0", "1"),
                row(&child, "8c8d", "main", "0", "71"),
            ]),
        )
        .unwrap();
        std::fs::write(
            &a.master,
            master_table::format_master(&[row(&child, "3c3d", "main", "0", "71")]),
        )
        .unwrap();
        let path = d.path().join("walk.tsv");
        std::fs::write(
            &path,
            "weight	moves
0.25	5i4h 5a4b 4h5i 4b5a 2g2f 8c8d
0.50	2g2f 3c3d
",
        )
        .unwrap();
        a.walk = Some(path);
        a.max_positions = 1;
        run(a).unwrap();
        table(&d.path().join("changes.tsv"), &["moves"], |r| {
            assert_eq!(r["moves"], "5i4h 5a4b 4h5i 4b5a 2g2f");
            assert_eq!(r["weight"], "0.75000000");
            assert_eq!(r["path_status"], "found");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn repeated_position_is_counted_once_per_walk_row() {
        let mut changes = BTreeMap::from([(
            HIRATE_KEY.into(),
            Change {
                old: row(HIRATE_KEY, "7g7f", "main", "", "1"),
                new: row(HIRATE_KEY, "2g2f", "main", "", "1"),
                weight: 0.0,
                path: None,
                reason: "registration-propagation",
            },
        )]);
        let moves = ["5i4h", "5a4b", "4h5i", "4b5a", "7g7f"].map(str::to_owned);
        add_walk(&mut changes, &moves, 0.25).unwrap();
        assert_eq!(changes[HIRATE_KEY].weight, 0.25);
        assert!(add_walk(&mut changes, &moves, f64::NAN).is_err());
        assert_eq!(value(&changes[HIRATE_KEY].old).unwrap(), "");
    }

    #[test]
    fn reason_evidence_must_match_final_main() {
        let d = tempfile::tempdir().unwrap();
        let mut a = args(d.path());
        let mut changes = BTreeMap::from([(
            HIRATE_KEY.into(),
            Change {
                old: row(HIRATE_KEY, "7g7f", "main", "0", "1"),
                new: row(HIRATE_KEY, "2g2f", "main", "10", "1"),
                weight: 0.0,
                path: None,
                reason: "registration-propagation",
            },
        )]);
        let audit = d.path().join("audit.tsv");
        std::fs::write(&audit, format!("key\tmain\tbest\n{HIRATE_KEY}\t7g7f\t2g2f\n")).unwrap();
        a.audit = Some(audit);
        classify(&mut changes, &a).unwrap();
        assert_eq!(changes[HIRATE_KEY].reason, "audit");
        let hold = d.path().join("hold.tsv");
        std::fs::write(
            &hold,
            format!("key\told_main\tnew_main\tclass\n{HIRATE_KEY}\t2g2f\t7g7f\thold\n"),
        )
        .unwrap();
        a.hold_early = Some(hold);
        classify(&mut changes, &a).unwrap();
        assert_eq!(changes[HIRATE_KEY].reason, "hold");
        let cycles = d.path().join("cycles.tsv");
        std::fs::write(&cycles, format!("key\trole\tnew_main\n{HIRATE_KEY}\tmain\t2g2f\n"))
            .unwrap();
        a.cycles = Some(cycles);
        classify(&mut changes, &a).unwrap();
        assert_eq!(changes[HIRATE_KEY].reason, "cycle");
        std::fs::write(
            a.cycles.as_ref().unwrap(),
            format!("key\trole\tnew_main\n{HIRATE_KEY}\tmain\t5g5f\n"),
        )
        .unwrap();
        classify(&mut changes, &a).unwrap();
        assert_eq!(changes[HIRATE_KEY].reason, "hold");
        std::fs::write(
            a.hold_early.as_ref().unwrap(),
            format!("key\told_main\tnew_main\tclass\n{HIRATE_KEY}\t7g7f\t2g2f\treplace\n"),
        )
        .unwrap();
        classify(&mut changes, &a).unwrap();
        assert_eq!(changes[HIRATE_KEY].reason, "early-replace");
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn main_changes_cli() {
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            master: crate::book_tree::MasterArgs,
        }
        let cli = Cli::try_parse_from([
            "master",
            "main-changes",
            "--before",
            "before.tsv",
            "--master",
            "moves.tsv",
            "--out",
            "changes.tsv",
            "--opp-freq",
            "freq.db",
            "--cycles",
            "cycles.tsv",
            "--audit",
            "audit.tsv",
            "--hold-early",
            "held.tsv",
            "--walk",
            "walk.tsv",
        ])
        .unwrap();
        let crate::book_tree::MasterCommand::MainChanges(a) = cli.master.command else {
            panic!("main-changes")
        };
        assert_eq!(a.max_ply, 80);
        assert_eq!(a.opp_freq, Some(PathBuf::from("freq.db")));
        assert_eq!(a.walk, Some(PathBuf::from("walk.tsv")));
    }
}
