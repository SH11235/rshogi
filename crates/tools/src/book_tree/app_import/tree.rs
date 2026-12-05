use super::{Report, Study};
use crate::book_tree::{journal::Reading, model};
use crate::book_tree::{output::NODE_MOVES_HEADER, register};
use anyhow::{Context, Result};
use serde_json::json;
use std::io::Write;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub(super) fn write(
    dir: &Path,
    study: &Study,
    reads: &BTreeMap<String, Reading>,
    approved: &BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let tree = dir.join("tree");
    fs::create_dir(&tree)?;
    let keys = reads.keys().cloned().collect();
    let plies = study.positions.values().fold(BTreeMap::<&str, u32>::new(), |mut m, p| {
        m.entry(&p.key).and_modify(|v| *v = (*v).min(p.ply)).or_insert(p.ply);
        m
    });
    let start = plies.values().min().copied().unwrap_or(1);
    let mut levels = BTreeMap::<u32, Vec<&Reading>>::new();
    levels.entry(0).or_default();
    for (key, r) in reads {
        levels.entry(plies[key.as_str()] - start).or_default().push(r);
    }
    for (level, readings) in levels {
        let mut file =
            std::io::BufWriter::new(fs::File::create(tree.join(format!("d{level}.jsonl")))?);
        for r in readings {
            serde_json::to_writer(&mut file, r)?;
            writeln!(file)?;
        }
        file.flush()?;
    }
    let mut groups = BTreeMap::<[i32; 2], Vec<(&String, &String, String)>>::new();
    for (key, moves) in &study.edges {
        for mv in moves {
            let child = model::child(key, mv)?;
            let Some(r) = reads.get(&child).or_else(|| reads.get(key)) else {
                report.unvalued.push(json!({"key":key,"move":mv}));
                continue;
            };
            let draw = [
                r.draw["DrawValueBlack"].parse()?,
                r.draw["DrawValueWhite"].parse()?,
            ];
            groups.entry(draw).or_default().push((key, mv, child));
        }
    }
    let mut rows = BTreeMap::<&String, Vec<(&String, i32, bool, bool)>>::new();
    for (draw, edges) in groups {
        let propagation = model::Propagation::new(reads, &study.edges, &keys, draw)?;
        let mut eval = propagation.evaluator(model::NEGAMAX_EXACT_CALLS);
        for (key, mv, child) in edges {
            let expanded = reads.contains_key(&child);
            let (value, human) = if expanded {
                let mut path = BTreeSet::from([key.clone()]);
                let mut next = child;
                let mut value = None;
                let mut human = false;
                while !path.contains(&next) {
                    let p = eval.position(&next, &mut path).context("伝播先の読みがありません")?;
                    value.get_or_insert(-p.value);
                    path.insert(next.clone());
                    let Some(best) = p.best else {
                        human = approved.contains(&next);
                        break;
                    };
                    let dest = model::child(&next, &best)?;
                    if !reads.contains_key(&dest) {
                        human = approved.contains(&next);
                        break;
                    }
                    next = dest;
                }
                (value.unwrap_or(draw[usize::from(model::side(key) == "w")]), human)
            } else if let Some(pv) =
                reads.get(key).and_then(|r| r.lines().iter().find(|p| &p.mv == mv))
            {
                (pv.cp, approved.contains(key))
            } else {
                report.unvalued.push(json!({"key":key,"move":mv}));
                continue;
            };
            rows.entry(key).or_default().push((mv, value, expanded, human));
        }
    }
    let mut text = format!("{NODE_MOVES_HEADER}\n");
    let mut origins = BTreeMap::new();
    for (key, mut moves) in rows {
        let ply = plies[key.as_str()];
        let reading = reads.get(key);
        let rank = |mv: &str| {
            reading
                .and_then(|r| r.lines().iter().position(|p| p.mv == mv))
                .unwrap_or(usize::MAX)
        };
        moves.sort_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| rank(a.0).cmp(&rank(b.0))).then_with(|| a.0.cmp(b.0))
        });
        let mut meta = BTreeMap::new();
        for (i, (mv, value, expanded, human)) in moves.into_iter().enumerate() {
            text.push_str(&format!(
                "{key}\t{ply}\t{}\t{}\t{}\t{mv}\t{value}\t{}\t{}\n",
                ply - start,
                study.remaining[key],
                reading.map_or(0, Reading::effective_nodes),
                u8::from(expanded),
                i + 1
            ));
            meta.insert(mv, human);
        }
        origins.insert(key, meta);
    }
    let mut parsed = register::parse_node_moves(&text, 0, Some(&keys))?;
    register::app_value_kinds(&mut parsed, &keys)?;
    for (key, node) in parsed {
        for mv in node.moves {
            report
                .moves
                .push(json!({"key":key,"move":mv.mv,"value":mv.value,"value_kind":mv.value_kind}));
        }
    }
    fs::write(tree.join("node_moves.tsv"), text)?;
    fs::write(tree.join("app_moves.json"), serde_json::to_vec(&origins)?)?;
    fs::write(tree.join("registration_status.json"), "{\"ready\":true,\"unresolved\":{}}\n")?;
    fs::File::create(tree.join("tree.lock"))?;
    Ok(())
}
