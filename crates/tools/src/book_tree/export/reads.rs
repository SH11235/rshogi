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
    fn parse(line: &str) -> Result<(String, Reading, bool)> {
        Ok(parse_selected(line, None)?.unwrap())
    }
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
    #[test]
    fn multipv_order_duplicate_and_illegal_lower_move() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reads.jsonl");
        let prefix = format!(r#"{{"key":"{HIRATE_KEY}","nodes":100,"ply":1,"multipv":"#);
        let lines = [
            r#"[]}"#,
            r#"[{"move":"7g7f","cp":10},{"move":"7g7f","cp":9}]}"#,
            r#"[{"move":"7g7f","cp":10},{"move":"2g2f","cp":11}]}"#,
            r#"[{"move":"7g7f","cp":10},{"move":"bad","cp":9}]}"#,
        ];
        std::fs::write(&path, lines.map(|l| format!("{prefix}{l}\n")).concat()).unwrap();
        let (groups, c) = load(&[path], 0, 0, None).unwrap();
        assert_eq!((c.malformed, c.unsorted, c.used), (2, 1, 1));
        assert_eq!(groups[HIRATE_KEY][0].scores[1].0, "bad");
    }
    #[test]
    fn raw_fields_preserve_numbers_and_last_duplicate_values() {
        let line = format!(
            r#"{{"key":null,"key":"{HIRATE_KEY}","nodes":false,"nodes":9007199254740993,
            "ply":[],"ply":184467440737095516160,"draw":false,"draw":{{"b":1e400}},
            "multipv":null,"multipv":[{{"move":false,"move":"7g7f","cp":null,
            "cp":1.00000000000000011102230246251565404236316680908203126}}]}}"#
        );
        let (key, reading, draw) = parse(&line).unwrap();
        assert_eq!(key, HIRATE_KEY);
        assert!(draw);
        assert_eq!(reading.nodes, numbers::decimal("9007199254740993").unwrap());
        assert_eq!(reading.ply.to_string(), "184467440737095516160");
        assert_eq!(reading.scores[0].1, numbers::decimal("1.0000000000000002").unwrap());
        let good = event("100", "1", "12", "7g7f", "null");
        for (field, value) in [
            ("key", "null"),
            ("nodes", "false"),
            ("ply", "1.0"),
            ("draw", "[]"),
            ("multipv", "{}"),
        ] {
            let line = format!(r#"{},"{field}":{value}}}"#, &good[..good.len() - 1]);
            assert!(parse(&line).is_err(), "{line}");
        }
        let line = good.replace(r#""cp":12"#, r#""cp":12,"cp":false"#);
        assert!(parse(&line).is_err());
    }

    #[test]
    fn missing_wrong_types_and_nonfinite_fields_are_malformed() {
        let good = event("100", "1", "12", "7g7f", "null");
        let mut lines = Vec::new();
        for field in ["key", "nodes", "ply", "multipv"] {
            let mut object: RawObject = serde_json::from_str(&good).unwrap();
            object.remove(field);
            lines.push(serde_json::to_string(&object).unwrap());
        }
        for value in [
            r#""12""#,
            "true",
            "false",
            "null",
            "[]",
            "{}",
            "NaN",
            "Infinity",
            "-Infinity",
            "1e400",
        ] {
            lines.push(event(value, "1", "12", "7g7f", "null"));
            lines.push(event("100", value, "12", "7g7f", "null"));
            lines.push(event("100", "1", value, "7g7f", "null"));
        }
        for value in [r#""draw""#, "true", "false", "[]", "1"] {
            lines.push(event("100", "1", "12", "7g7f", value));
        }
        for value in ["null", "true", "[]", r#""event""#] {
            lines.push(value.into());
        }
        for value in [
            "null",
            "{}",
            "[null]",
            "[{}]",
            r#"[{"move":"7g7f"}]"#,
            r#"[{"cp":12}]"#,
            r#"[{"move":12,"cp":12}]"#,
        ] {
            let mut object: RawObject = serde_json::from_str(&good).unwrap();
            object.insert("multipv".into(), serde_json::from_str(value).unwrap());
            lines.push(serde_json::to_string(&object).unwrap());
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reads.jsonl");
        std::fs::write(&path, lines.join("\n")).unwrap();
        let (groups, counts) = load(&[path], 0, 0, None).unwrap();
        assert!(groups.is_empty());
        assert_eq!(counts.lines, lines.len());
        assert_eq!(counts.malformed, lines.len());
        for draw in ["null", "{}"] {
            assert!(!parse(&event("100", "1", "12", "7g7f", draw)).unwrap().2);
        }
        assert!(!parse(&good.replace(r#","draw":null"#, "")).unwrap().2);
    }

    #[test]
    fn excluded_keys_skip_reading_validation_after_normalization() {
        let keys = BTreeSet::from([HIRATE_KEY]);
        let excluded = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let invalid = format!(r#"{{"key":"  {excluded}  ","multipv":false}}"#);
        assert!(parse_selected(&invalid, Some(&keys)).unwrap().is_none());
        assert!(parse_selected(&invalid, None).is_err());
        let normalized = event("100", "1", "12", "7g7f", "null")
            .replace(HIRATE_KEY, &format!("  {HIRATE_KEY}  "));
        assert_eq!(parse_selected(&normalized, Some(&keys)).unwrap().unwrap().0, HIRATE_KEY);
    }

    #[test]
    fn recursive_sorted_paths_and_missing_inputs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let a = dir.path().join("a.jsonl");
        let b = dir.path().join("sub/b.jsonl");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        // expand は正規化したパスを返す (Windows では `\\?\` の接頭辞が付く)。
        let expected = [a.canonicalize().unwrap(), b.canonicalize().unwrap()];
        assert_eq!(expand(&[dir.path().into(), a]).unwrap(), expected);
        assert!(expand(&[dir.path().join("missing")]).is_err());
        assert!(expand(&[]).is_err());
    }
}
