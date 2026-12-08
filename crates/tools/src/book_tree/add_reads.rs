//! 読みの比較から元データの追加候補と報告を作る。
use super::{
    add::{read_table, sort_rows},
    export::{
        Schema, files, nonnegative_integer, numbers,
        reads::{self, Groups, Reading},
    },
    master_table::{self, Row},
    register::{self, Node, NodeMove, Options},
    unpromotion::needless_unpromotions,
};
use crate::book_db::position_from_sfen;
use anyhow::{Context, Result, ensure};
use clap::Args;
use num_bigint::BigInt;
use num_rational::BigRational;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::PathBuf,
};

#[derive(Args, Debug)]
pub(super) struct AddReadsArgs {
    /// 元データの表
    #[arg(long)]
    master: PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 追加候補の表の出力先
    #[arg(long)]
    out: PathBuf,
    /// 追加候補の版のタグ
    #[arg(long)]
    since: String,
    /// 取り込む読みのノード数の下限
    #[arg(long, default_value="900000000", value_parser=nonnegative_integer)]
    min_nodes: BigInt,
    /// draw 未指定の読みを除く先頭評価値の絶対値の上限
    #[arg(long, default_value="3", value_parser=nonnegative_integer)]
    draw_pin: BigInt,
    /// 1 位との差がこの値未満なら alt にする
    #[arg(long, default_value_t = 40)]
    alt_gap: i32,
    /// JSONL ファイル、または再帰的に探すディレクトリ
    #[arg(required=true, num_args=1..)]
    logs: Vec<PathBuf>,
}
const REPORT_FIELDS: [&str; 15] = [
    "key",
    "reads",
    "shallow_dropped",
    "move",
    "role",
    "mean_gap",
    "firsts",
    "status",
    "reason",
    "existing_moves",
    "compared_reads",
    "multipv_lengths",
    "compare_n",
    "gaps",
    "reread",
];
struct Selection {
    rows: Vec<Row>,
    report: Vec<[String; 15]>,
}
fn score<'a>(reading: &'a Reading, mv: &str) -> Option<&'a BigRational> {
    reading.scores.iter().find(|(m, _)| m == mv).map(|(_, v)| v)
}
fn select(
    master: &[Row],
    groups: &Groups,
    since: &str,
    schema: &Schema,
    alt_gap: i32,
) -> Result<Selection> {
    let mut existing = BTreeMap::<&str, BTreeMap<&str, &Row>>::new();
    for row in master {
        existing.entry(row.get("key")).or_default().insert(row.get("move"), row);
    }
    let options = Options {
        since,
        note: "",
        alt_gap,
        bench_expanded: false,
        bench_single: true,
        source: "read",
        lineage: "",
        schema,
        replace_curated: false,
        revive_bench: false,
        kept: None,
    };
    let mut rows = Vec::new();
    let mut report = Vec::new();
    let twenty = BigRational::from_integer(20.into());
    let forty = BigRational::from_integer(40.into());
    for (key, all) in groups {
        let Some(ply) = all.iter().map(|r| &r.ply).min() else {
            continue;
        };
        let readings = reads::deep(all);
        if readings.is_empty() {
            continue;
        }
        let lengths: Vec<_> = readings.iter().map(|r| r.scores.len()).collect();
        let n = *lengths.iter().min().unwrap();
        let moves: BTreeSet<_> =
            readings.iter().flat_map(|r| r.scores.iter().map(|(m, _)| m.as_str())).collect();
        let worst_gaps: Vec<_> =
            readings.iter().map(|r| &r.scores[0].1 - &r.scores.last().unwrap().1).collect();
        let mut gaps = BTreeMap::new();
        let mut wins = BTreeMap::new();
        let mut differences = BTreeMap::new();
        let mut appearances = BTreeMap::new();
        for &mv in &moves {
            let diffs: Vec<_> =
                readings.iter().map(|r| score(r, mv).map(|v| &r.scores[0].1 - v)).collect();
            let gap = diffs
                .iter()
                .zip(&worst_gaps)
                .map(|(diff, worst)| diff.as_ref().unwrap_or(worst))
                .sum::<BigRational>()
                / BigInt::from(readings.len());
            gaps.insert(mv, gap);
            wins.insert(mv, readings.iter().filter(|r| r.scores[0].0 == mv).count());
            differences.insert(mv, diffs);
            appearances.insert(
                mv,
                readings.iter().filter(|r| r.scores[..n].iter().any(|(m, _)| m == mv)).count(),
            );
        }
        let pos = position_from_sfen(&format!("{key} 1"))?;
        let mut legal = MoveList::new();
        generate_legal_all(&pos, &mut legal);
        let needless = needless_unpromotions(&pos, &legal);
        let legal: BTreeSet<_> = legal.iter().map(|m| m.to_usi()).collect();
        let reason = if readings.len() == 1 {
            "single"
        } else if moves.iter().any(|m| {
            legal.contains(*m)
                && !needless.contains(*m)
                && appearances[m] == readings.len()
                && gaps[m] < twenty
                && differences[m].iter().all(|d| d.as_ref().is_some_and(|d| *d < forty))
        }) {
            "consensus"
        } else {
            "fallback"
        };
        let nodes = readings.iter().map(|r| &r.nodes).max().unwrap();
        let nodes_text = numbers::rounded_nodes(nodes)?;
        let empty = BTreeMap::new();
        let old = existing.get(key.as_str()).unwrap_or(&empty);
        let mut candidates = BTreeMap::new();
        let mut ranked = Vec::new();
        for &mv in &moves {
            if !legal.contains(mv)
                || needless.contains(mv)
                || old.get(mv).is_some_and(|r| {
                    master_table::is_unplayed(r.get("role")) || !schema.replaceable(r.get("source"))
                })
            {
                continue;
            }
            let evals = readings
                .iter()
                .filter_map(|r| score(r, mv))
                .map(|value| {
                    ensure!(value.is_integer(), "cp は整数にしてください: {key} | {mv}: {value}");
                    Ok(value.to_integer().to_string())
                })
                .collect::<Result<Vec<_>>>()?;
            let value_kind = if evals.len() == 1 {
                "single".to_owned()
            } else {
                format!("mean:{}", evals.len())
            };
            let evals = evals.join(",");
            let Some(value) = master_table::mean_eval(&evals)
                .with_context(|| format!("evals が不正です: {key} | {mv}: {evals}"))?
            else {
                continue;
            };
            ranked.push(NodeMove {
                app_human_ok: None,
                cond: "unknown".into(),
                mv: mv.into(),
                value,
                value_kind: "unknown".into(),
            });
            candidates.insert(
                mv,
                Row::from_fields(&[
                    ("key", key.clone()),
                    ("ply", ply.to_string()),
                    ("move", mv.into()),
                    ("source", options.source.into()),
                    ("tier", "wide".into()),
                    ("since", options.since.into()),
                    ("cond", "unknown".into()),
                    ("lineage", options.lineage.into()),
                    ("value_kind", value_kind),
                    ("evals", evals),
                    ("nodes", nodes_text.clone()),
                    (
                        "note",
                        format!(
                            "約 {} 億ノードの読み {} 回。1 位 {} 回、1 位からの差の平均 {}",
                            numbers::node_note(nodes)?,
                            readings.len(),
                            wins[mv],
                            numbers::display(&gaps[mv])?
                        ),
                    ),
                ]),
            );
        }
        let mut selected = BTreeMap::new();
        if !ranked.is_empty() {
            let main = old.values().find(|r| r.get("role") == "main");
            let main_move = main.map(|r| r.get("move"));
            ranked.sort_by(|a, b| {
                let rank = |m: &NodeMove| {
                    (
                        &gaps[m.mv.as_str()],
                        std::cmp::Reverse(differences[m.mv.as_str()].iter().flatten().count()),
                        Some(m.mv.as_str()) != main_move,
                        std::cmp::Reverse(wins[m.mv.as_str()]),
                    )
                };
                rank(a).cmp(&rank(b)).then_with(|| a.mv.cmp(&b.mv))
            });
            let read_best_value = ranked[0].value;
            let read_best_gap = &gaps[ranked[0].mv.as_str()];
            if let Some(row) = main
                && !candidates.contains_key(row.get("move"))
                && let Some(value) = master_table::mean_eval(row.get("evals"))?
            {
                let index = if value >= read_best_value {
                    0
                } else {
                    ranked.len()
                };
                ranked.insert(
                    index,
                    NodeMove {
                        app_human_ok: None,
                        cond: row.get("cond").into(),
                        mv: row.get("move").into(),
                        value,
                        value_kind: "unknown".into(),
                    },
                );
            }
            let node = Node {
                ply: ply.to_string(),
                remaining: 0,
                nodes: 0,
                moves: ranked,
                tree: 0,
            };
            // 役割は読みの点差で決め、evals には実際に読んだ値を残す。
            let (registered, _, _) = register::register_with_gap(
                old.values().map(|r| (*r).clone()).collect(),
                &BTreeMap::from([(key.clone(), node)]),
                &options,
                |best, other| {
                    let other_move = other.mv.as_str();
                    if candidates.contains_key(other_move) {
                        // 整数の閾値との比較には差の整数部で足りる。
                        let read_gap: i64 = (&gaps[other_move] - read_best_gap)
                            .to_integer()
                            .try_into()
                            .unwrap_or(i64::MAX);
                        let main_gap = i64::from(best.value) - i64::from(read_best_value);
                        read_gap.saturating_add(main_gap)
                    } else {
                        i64::from(best.value) - i64::from(other.value)
                    }
                },
            )?;
            for row in registered {
                let mv = row.get("move");
                if let Some((&mv, original)) = old.get_key_value(mv) {
                    let role_fields = ["role", "tier"];
                    let role_changed =
                        role_fields.iter().any(|field| original.get(field) != row.get(field));
                    let candidate = candidates.get(mv);
                    let value_changed = candidate.is_some_and(|candidate| {
                        let same_evals = original
                            .get("evals")
                            .split(',')
                            .map(str::parse::<i64>)
                            .eq(candidate.get("evals").split(',').map(str::parse::<i64>));
                        !same_evals
                            || original.get("nodes") != candidate.get("nodes")
                            || original.get("value_kind") != candidate.get("value_kind")
                    });
                    // 値が同じでも、読みの回数・差の平均が変われば note と出所を新しい読みに揃える。
                    let note_changed = candidate.is_some_and(|candidate| {
                        !original.get("note").ends_with(candidate.get("note"))
                    });
                    if !role_changed && !value_changed && !note_changed {
                        continue;
                    }
                    let mut update = (*original).clone();
                    if let Some(candidate) = candidate {
                        if value_changed || original.get("cond").is_empty() {
                            update.set("cond", candidate.get("cond").into());
                        }
                        let note = original.get("note");
                        let read_note = candidate.get("note");
                        if !note.ends_with(read_note) {
                            update.set("note", register::append(note, read_note.into()));
                        }
                        for field in ["evals", "nodes", "value_kind", "source", "lineage", "since"]
                        {
                            update.set(field, candidate.get(field).into());
                        }
                    }
                    for field in role_fields {
                        update.set(field, row.get(field).into());
                    }
                    selected.insert(mv, (update, "update"));
                } else if let Some((mv, mut candidate)) = candidates.remove_entry(mv) {
                    candidate.set("role", row.get("role").into());
                    candidate.set("tier", row.get("tier").into());
                    selected.insert(mv, (candidate, "add"));
                }
            }
        }
        for mv in moves {
            let (role, status) = if !legal.contains(mv) {
                ("", "illegal")
            } else if let Some((row, status)) = selected.get(mv) {
                (row.get("role"), *status)
            } else if old.contains_key(mv) {
                ("", "existing")
            } else {
                ("", "not_selected")
            };
            let reread = readings.len() == 1
                && readings[0].scores.len() > 1
                && &readings[0].scores[0].1 - &readings[0].scores[1].1
                    < BigRational::from_integer(10.into());
            report.push([
                key.clone(),
                readings.len().to_string(),
                (all.len() - readings.len()).to_string(),
                mv.into(),
                role.into(),
                numbers::display(&gaps[mv])?,
                wins[mv].to_string(),
                status.into(),
                reason.into(),
                old.keys().copied().collect::<Vec<_>>().join(","),
                appearances[mv].to_string(),
                lengths.iter().map(usize::to_string).collect::<Vec<_>>().join(","),
                n.to_string(),
                differences[mv]
                    .iter()
                    .map(|d| d.as_ref().map_or_else(|| Ok("NA".into()), numbers::display))
                    .collect::<Result<Vec<_>>>()?
                    .join(","),
                if reread { "True" } else { "False" }.into(),
            ]);
        }
        rows.extend(selected.into_values().map(|(row, _)| row));
    }
    sort_rows(&mut rows);
    Ok(Selection { rows, report })
}
fn report_bytes(report: &[[String; 15]]) -> Vec<u8> {
    let mut text = REPORT_FIELDS.join("\t");
    text.push('\n');
    for row in report {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                text.push('\t');
            }
            if cell.contains(['\t', '\r', '\n', '"']) {
                text.push('"');
                text.push_str(&cell.replace('"', "\"\""));
                text.push('"');
            } else {
                text.push_str(cell);
            }
        }
        text.push('\n');
    }
    text.into_bytes()
}
pub(super) fn run(args: AddReadsArgs) -> Result<()> {
    run_to(args, &mut std::io::stdout().lock())
}
fn run_to(args: AddReadsArgs, out: &mut impl Write) -> Result<()> {
    ensure!(args.alt_gap >= 0, "--alt-gap は 0 以上にしてください");
    ensure!(
        !args.since.trim().is_empty() && !args.since.contains(['\t', '\r', '\n']),
        "since must be nonempty and contain no tabs or newlines"
    );
    let schema = Schema::load(args.schema.as_deref())?;
    let logs = reads::expand(&args.logs)?;
    let mut report_path = args.out.as_os_str().to_owned();
    report_path.push(".report.tsv");
    let outputs = [args.out, PathBuf::from(report_path)];
    let mut inputs = vec![args.master.clone()];
    inputs.extend(logs.iter().cloned());
    if let Some(dir) = &args.schema {
        inputs.extend(super::schema::paths(dir));
    }
    files::guard(&outputs, &inputs, false)?;
    let (mut master, mut errors) = read_table(&args.master)?;
    errors.extend(schema.validate(master_table::format_master(&master))?);
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    let (groups, counts) = reads::load(&logs, args.min_nodes, args.draw_pin, None)?;
    let Selection { rows, report } = select(&master, &groups, &args.since, &schema, args.alt_gap)?;
    let mut changes = BTreeMap::<&str, BTreeMap<&str, &Row>>::new();
    for row in &rows {
        changes.entry(row.get("key")).or_default().insert(row.get("move"), row);
    }
    for original in &mut master {
        if let Some(row) = changes
            .get_mut(original.get("key"))
            .and_then(|moves| moves.remove(original.get("move")))
        {
            *original = row.clone();
        }
    }
    let before = master.len();
    master.extend(changes.into_values().flatten().map(|(_, row)| row.clone()));
    let added = master.len() - before;
    let errors = schema.validate(master_table::format_master(&master))?;
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    files::write(
        &outputs,
        &inputs,
        false,
        &[
            master_table::format_master(&rows).into_bytes(),
            report_bytes(&report),
        ],
    )?;
    writeln!(
        out,
        "reads: lines={}, used={}, malformed={}, below_min={}, below_min_positions={}, draw_pinned={}, draw_unset_used={}, duplicates={}, illegal_top={}, unsorted={}",
        counts.lines,
        counts.used,
        counts.malformed,
        counts.below_min,
        counts.below_min_positions,
        counts.draw_pinned,
        counts.draw_unset_used,
        counts.duplicates,
        counts.illegal_top,
        counts.unsorted
    )?;
    let dropped: Vec<_> = groups.values().map(|rs| rs.len() - reads::deep(rs).len()).collect();
    writeln!(
        out,
        "shallow_dropped={}, shallow_positions={}",
        dropped.iter().sum::<usize>(),
        dropped.iter().filter(|n| **n > 0).count()
    )?;
    writeln!(
        out,
        "target positions: {}; added moves: {added}; updated moves: {}",
        groups.len(),
        rows.len() - added
    )?;
    writeln!(
        out,
        "illegal position/moves: {}",
        report.iter().filter(|r| r[7] == "illegal").count()
    )?;
    for side in ["b", "w"] {
        for (low, high, label) in [
            (1, Some(20), "1-20"),
            (21, Some(40), "21-40"),
            (41, Some(60), "41-60"),
            (61, None, "61+"),
        ] {
            let selected: Vec<_> = rows
                .iter()
                .filter(|r| {
                    let ply: BigInt = r.get("ply").parse().expect("検査済みの手数");
                    r.get("key").split_whitespace().nth(1) == Some(side)
                        && ply >= BigInt::from(low)
                        && high.is_none_or(|hi| ply <= BigInt::from(hi))
                })
                .collect();
            writeln!(
                out,
                "added/updated {side} ply {label}: positions={}, moves={}",
                selected.iter().map(|r| r.get("key")).collect::<BTreeSet<_>>().len(),
                selected.len()
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
