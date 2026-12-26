use super::numbers;
use crate::book_db::{position_from_sfen, strip_ply};
use anyhow::{Context, Result, ensure};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::Signed;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::book_tree) struct Reading {
    pub nodes: BigRational,
    pub ply: BigInt,
    pub scores: Vec<(String, BigRational)>,
}
pub(in crate::book_tree) type Groups = BTreeMap<String, Vec<Reading>>;
#[derive(Default, Debug, PartialEq, Eq)]
pub(in crate::book_tree) struct Counts {
    pub lines: usize,
    pub malformed: usize,
    pub below_min: usize,
    pub below_min_positions: usize,
    pub unsorted: usize,
    pub illegal_top: usize,
    pub draw_pinned: usize,
    pub duplicates: usize,
    pub used: usize,
    pub draw_unset_used: usize,
}
pub(in crate::book_tree) fn expand(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = BTreeSet::new();
    for path in paths {
        ensure!(path.exists(), "log input does not exist: {}", path.display());
        if path.is_dir() {
            for item in walkdir::WalkDir::new(path) {
                let item = item.with_context(|| format!("読めません: {}", path.display()))?;
                if item.path().extension().is_some_and(|s| s == "jsonl") {
                    files.insert(
                        item.path()
                            .canonicalize()
                            .with_context(|| format!("読めません: {}", item.path().display()))?,
                    );
                }
            }
        } else {
            files.insert(
                path.canonicalize().with_context(|| format!("読めません: {}", path.display()))?,
            );
        }
    }
    ensure!(!files.is_empty(), "no JSONL inputs found");
    Ok(files.into_iter().collect())
}
fn canonical_key(key: &str) -> Result<String> {
    let parts: Vec<_> = key.split_whitespace().collect();
    ensure!(
        parts.len() == 3
            && parts[0].matches('K').count() == 1
            && parts[0].matches('k').count() == 1,
        "invalid SFEN key"
    );
    Ok(strip_ply(&position_from_sfen(&format!("{} 1", parts.join(" ")))?.to_sfen()).into())
}
type RawObject = BTreeMap<String, Box<RawValue>>;

// 先に型付きフィールドへ読むと、重複キーの最後の値を選ぶ前に型エラーになる。
struct ReadEvent {
    nodes: Box<RawValue>,
    ply: Box<RawValue>,
    multipv: Vec<RawObject>,
    draw: Option<RawObject>,
}

fn take_raw(object: &mut RawObject, field: &str) -> Result<Box<RawValue>> {
    object.remove(field).with_context(|| format!("missing {field}"))
}

fn take_field<T: serde::de::DeserializeOwned>(object: &mut RawObject, field: &str) -> Result<T> {
    Ok(serde_json::from_str(take_raw(object, field)?.get())?)
}

impl TryFrom<RawObject> for ReadEvent {
    type Error = anyhow::Error;

    fn try_from(mut fields: RawObject) -> Result<Self> {
        Ok(Self {
            nodes: take_raw(&mut fields, "nodes")?,
            ply: take_raw(&mut fields, "ply")?,
            multipv: take_field(&mut fields, "multipv")?,
            draw: fields
                .remove("draw")
                .map(|v| serde_json::from_str(v.get()))
                .transpose()?
                .flatten(),
        })
    }
}

fn parse_selected(
    line: &str,
    retain_keys: Option<&BTreeSet<&str>>,
) -> Result<Option<(String, Reading, bool)>> {
    let mut fields: RawObject = serde_json::from_str(line)?;
    let key = canonical_key(&take_field::<String>(&mut fields, "key")?)?;
    if retain_keys.is_some_and(|keys| !keys.contains(key.as_str())) {
        return Ok(None);
    }
    let event = ReadEvent::try_from(fields)?;
    let draw = event.draw.is_some_and(|o| !o.is_empty());
    let nodes = numbers::number(&event.nodes)?;
    let ply = event.ply.get();
    ensure!(!ply.contains(['.', 'e', 'E']), "invalid ply");
    let ply: BigInt = ply.parse()?;
    ensure!(ply >= BigInt::from(1), "invalid ply");
    ensure!(!event.multipv.is_empty(), "empty multipv");
    let mut seen = BTreeSet::new();
    let mut scores = Vec::new();
    for mut entry in event.multipv {
        let mv: String = take_field(&mut entry, "move")?;
        ensure!(seen.insert(mv.clone()), "duplicate move");
        scores.push((mv, numbers::number(&take_raw(&mut entry, "cp")?)?));
    }
    Ok(Some((key, Reading { nodes, ply, scores }, draw)))
}
fn remember(seen: &mut BTreeMap<Reading, bool>, key: Reading, draw: bool, counts: &mut Counts) {
    match seen.entry(key) {
        std::collections::btree_map::Entry::Occupied(mut entry) => {
            counts.duplicates += 1;
            if draw && !*entry.get() {
                entry.insert(true);
                counts.draw_unset_used -= 1;
            }
        }
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(draw);
            counts.used += 1;
            if !draw {
                counts.draw_unset_used += 1;
            }
        }
    }
}

/// `None` なら全局面の読みと件数を、`Some` なら指定局面の読みを返す。
/// 件数の全項目が有効なのは `None` の場合だけ。
pub(in crate::book_tree) fn load(
    paths: &[PathBuf],
    min_nodes: impl Into<BigInt>,
    draw_pin: impl Into<BigInt>,
    retain_keys: Option<&BTreeSet<&str>>,
) -> Result<(Groups, Counts)> {
    load_limited(paths, min_nodes, draw_pin, retain_keys, &BTreeMap::new())
}

/// 指定したファイルは先頭から指定バイト数だけ読む。
pub(in crate::book_tree) fn load_limited(
    paths: &[PathBuf],
    min_nodes: impl Into<BigInt>,
    draw_pin: impl Into<BigInt>,
    retain_keys: Option<&BTreeSet<&str>>,
    limits: &BTreeMap<PathBuf, u64>,
) -> Result<(Groups, Counts)> {
    let minimum = BigRational::from_integer(min_nodes.into());
    let pin = BigRational::from_integer(draw_pin.into());
    ensure!(!minimum.is_negative() && !pin.is_negative(), "thresholds must be nonnegative");
    let mut seen: BTreeMap<String, BTreeMap<Reading, bool>> = BTreeMap::new();
    let mut below = BTreeSet::new();
    let mut counts = Counts::default();
    for path in paths {
        load_file(path, limits.get(path).copied(), &mut |line| {
            counts.lines += 1;
            let (key, reading, draw) = match parse_selected(line, retain_keys) {
                Ok(Some(parsed)) => parsed,
                Ok(None) => return Ok(()),
                Err(_) => {
                    counts.malformed += 1;
                    return Ok(());
                }
            };
            if reading.nodes < minimum {
                counts.below_min += 1;
                if retain_keys.is_none() {
                    below.insert(key);
                }
                return Ok(());
            }
            if reading.scores.windows(2).any(|s| s[0].1 < s[1].1) {
                counts.unsorted += 1;
                return Ok(());
            }
            let pos = position_from_sfen(&format!("{key} 1"))?;
            let mut legal = MoveList::new();
            generate_legal_all(&pos, &mut legal);
            if !legal.iter().any(|m| m.to_usi() == reading.scores[0].0) {
                counts.illegal_top += 1;
                return Ok(());
            }
            if !draw && reading.scores[0].1.abs() <= pin {
                counts.draw_pinned += 1;
                return Ok(());
            }
            remember(seen.entry(key).or_default(), reading, draw, &mut counts);
            Ok(())
        })?;
    }
    counts.below_min_positions = below.len();
    let groups = seen
        .into_iter()
        .map(|(key, readings)| (key, readings.into_keys().collect()))
        .collect();
    Ok((groups, counts))
}
fn load_file(
    path: &Path,
    limit: Option<u64>,
    process: &mut impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    for (i, line) in BufReader::new(
        std::fs::File::open(path)
            .with_context(|| format!("開けません: {}", path.display()))?
            .take(limit.unwrap_or(u64::MAX)),
    )
    .lines()
    .enumerate()
    {
        let line = line.with_context(|| format!("読めません: {}", path.display()))?;
        let line = if i == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(&line)
        } else {
            &line
        };
        if !line.trim().is_empty() {
            process(line)?;
        }
    }
    Ok(())
}
pub(in crate::book_tree) fn deep(reads: &[Reading]) -> Vec<&Reading> {
    let Some(max) = reads.iter().map(|r| &r.nodes).max() else {
        return vec![];
    };
    let mut kept: Vec<_> = reads.iter().filter(|r| &r.nodes * BigInt::from(3) > *max).collect();
    kept.sort();
    kept
}

#[cfg(test)]
mod tests {
    use super::super::super::reply_graph::HIRATE_KEY;
    use super::*;
    fn event(nodes: &str, ply: &str, cp: &str, mv: &str, draw: &str) -> String {
        format!(
            r#"{{"key":"{HIRATE_KEY}","nodes":{nodes},"ply":{ply},"multipv":[{{"move":"{mv}","cp":{cp}}}],"draw":{draw}}}"#
        )
    }
    #[test]
    fn exclusions_duplicates_draw_and_depth_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reads.jsonl");
        let good = event("900000000", "1", "12", "7g7f", "null");
        let lines = vec![
            "not json".into(),
            event("true", "1", "12", "7g7f", "null"),
            event("900000000", "true", "12", "7g7f", "null"),
            event("900000000", "1.0", "12", "7g7f", "null"),
            event("900000000", "0", "12", "7g7f", "null"),
            event("900000000", "1", "true", "7g7f", "null"),
            event("900000000", "1", "12", "7g7f", "true"),
            event("899999999.9", "1", "12", "7g7f", "null"),
            event("900000000", "1", "12", "9i9a", "null"),
            event("900000000", "1", "3", "7g7f", "{}"),
            good.clone(),
            good,
            event("900000000", "1", "12", "7g7f", r#"{"b":0}"#),
            event("2700000000", "1", "20", "2g2f", "null"),
            event("900000000.1", "1", "13", "7g7f", "null"),
        ];
        std::fs::write(&path, format!("\u{feff}{}\n\n", lines.join("\n"))).unwrap();
        let (groups, c) = load(std::slice::from_ref(&path), 900_000_000, 3, None).unwrap();
        for keys in [BTreeSet::new(), BTreeSet::from([HIRATE_KEY])] {
            let (selected, _) =
                load(std::slice::from_ref(&path), 900_000_000, 3, Some(&keys)).unwrap();
            if keys.is_empty() {
                assert!(selected.is_empty());
            } else {
                assert_eq!(selected, groups);
            }
        }
        assert_eq!(
            (
                c.lines,
                c.malformed,
                c.below_min,
                c.below_min_positions,
                c.illegal_top,
                c.draw_pinned,
                c.used,
                c.duplicates,
                c.draw_unset_used
            ),
            (15, 7, 1, 1, 1, 1, 3, 2, 2)
        );
        let kept = deep(&groups[HIRATE_KEY]);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].nodes, numbers::decimal("900000000.1").unwrap());
    }
}
