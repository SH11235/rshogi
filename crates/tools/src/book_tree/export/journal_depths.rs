use super::{Schema, master_table::Row};
use crate::book_db::{position_from_sfen, strip_ply};
use crate::book_tree::journal;
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Depths {
    fingerprints: BTreeSet<String>,
    readings: BTreeMap<(String, String), (journal::Reading, bool)>,
}

impl Depths {
    pub(super) fn depths(&self, schema: &Schema, row: &Row) -> Result<Option<Vec<u32>>> {
        let cond = row.get("cond");
        let fingerprint = if let Some(fp) = schema.fingerprint_for(cond) {
            fp
        } else if !schema.is_explicit()
            && cond.len() == 8
            && cond.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let prefix = cond.to_ascii_lowercase();
            let mut matches = self.fingerprints.iter().filter(|fp| fp.starts_with(&prefix));
            let Some(fp) = matches.next() else {
                return Ok(None);
            };
            ensure!(matches.next().is_none(), "条件の指紋の先頭が衝突しています: {cond}");
            fp
        } else {
            return Ok(None);
        };
        let mut depths: Vec<_> = self
            .readings
            .get(&(fingerprint.to_owned(), row.get("key").to_owned()))
            .into_iter()
            .filter_map(|(reading, _)| reading.multipv.iter().find(|pv| pv.mv == row.get("move")))
            .map(|pv| pv.depth)
            .collect();
        depths.sort_unstable();
        Ok(Some(depths))
    }
}

struct ValidatedReading {
    fingerprint: String,
    reading: journal::Reading,
    engine: bool,
}

fn validate_record(rec: journal::Record) -> Result<ValidatedReading> {
    ensure!(
        rec.settings.computed_fingerprint()? == rec.settings.fingerprint,
        "台帳の指紋と条件が一致しません"
    );
    let mut reading = rec.reading;
    reading.key =
        strip_ply(&position_from_sfen(&format!("{} 1", strip_ply(&reading.key)))?.to_sfen())
            .to_owned();
    reading.validate(&rec.settings)?;
    Ok(ValidatedReading {
        fingerprint: rec.settings.fingerprint,
        reading,
        engine: rec.provenance == "engine",
    })
}

struct ReadingCandidate {
    engine: bool,
    reading: Option<ValidatedReading>,
}

fn parse_line(bytes: &[u8]) -> Result<Option<ReadingCandidate>> {
    let rec = journal::parse_record(bytes)?;
    let engine = rec.provenance == "engine";
    if engine || rec.provenance.starts_with("journal:") || rec.provenance.starts_with("app:") {
        Ok(Some(ReadingCandidate {
            engine,
            reading: validate_record(rec).ok(),
        }))
    } else {
        Ok(None)
    }
}

fn visit_file(
    path: &Path,
    limit: Option<u64>,
    pool: &rayon::ThreadPool,
    visit: impl FnMut(Option<ReadingCandidate>),
) -> Result<Option<bool>> {
    visit_batched(
        path,
        pool,
        |visit_line| journal::visit_record_lines(path, limit, visit_line),
        visit,
    )
}

fn visit_batched(
    path: &Path,
    pool: &rayon::ThreadPool,
    scan: impl FnOnce(&mut dyn FnMut(&[u8]) -> Result<()>) -> Result<Option<bool>>,
    mut visit: impl FnMut(Option<ReadingCandidate>),
) -> Result<Option<bool>> {
    const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024;
    const MAX_BATCH_LINES: usize = 1024;

    if pool.current_num_threads() == 1 {
        return scan(&mut |line| {
            visit(parse_line(line)?);
            Ok(())
        });
    }

    let mut bytes = Vec::new();
    let mut ends = Vec::new();
    let drain = |bytes: &mut Vec<u8>,
                 ends: &mut Vec<usize>,
                 visit: &mut dyn FnMut(Option<ReadingCandidate>)|
     -> Result<()> {
        let parsed: Vec<_> = pool.install(|| {
            ends.par_iter()
                .enumerate()
                .with_min_len(16)
                .map(|(index, &end)| {
                    let start = if index == 0 { 0 } else { ends[index - 1] };
                    parse_line(&bytes[start..end])
                })
                .collect()
        });
        bytes.clear();
        ends.clear();
        // 同じ局面の採否は台帳の行順に依存する。
        for record in parsed {
            visit(record?);
        }
        Ok(())
    };
    let scanned = scan(&mut |line| {
        if !ends.is_empty() && line.len() > MAX_BATCH_BYTES - bytes.len() {
            drain(&mut bytes, &mut ends, &mut visit)?;
        }
        if line.len() > MAX_BATCH_BYTES {
            visit(parse_line(line)?);
            return Ok(());
        }
        bytes.extend_from_slice(line);
        ends.push(bytes.len());
        if ends.len() == MAX_BATCH_LINES {
            drain(&mut bytes, &mut ends, &mut visit)?;
        }
        Ok(())
    });
    // 読み込みが失敗しても、読み込み済みの行のエラーを先に返す。
    if !ends.is_empty() {
        drain(&mut bytes, &mut ends, &mut visit)
            .with_context(|| format!("台帳: {}", path.display()))?;
    }
    scanned
}

pub(super) fn load(
    paths: &[PathBuf],
    limits: &BTreeMap<PathBuf, u64>,
    keys: &BTreeSet<&str>,
    pool: &rayon::ThreadPool,
) -> Result<Depths> {
    let mut result = Depths::default();
    let mut engine = 0;
    let mut imported = 0;
    let mut other = 0;
    let mut duplicates = 0;
    let mut used = 0;
    let mut invalid = 0;
    let mut conflicting = 0;
    let mut tails = 0;
    let mut skipped = 0;
    let mut visit_record = |rec: ValidatedReading| {
        let fp = rec.fingerprint;
        let reading = rec.reading;
        if reading.is_shallow() || !reading.has_result() {
            return;
        }
        let key = reading.key.clone();
        result.fingerprints.insert(fp.clone());
        if !keys.contains(key.as_str()) {
            return;
        }
        match result.readings.entry((fp, key)) {
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let (previous, previous_is_engine) = entry.get();
                let replace = if reading.nodes_limit.is_none()
                    || (reading.app_node() && previous.app_node())
                {
                    journal::compare_readings(&reading, "", previous, "").is_gt()
                } else if reading.app_node() != previous.app_node() {
                    !reading.app_node()
                } else {
                    rec.engine && !previous_is_engine
                };
                if previous.same_values(&reading) {
                    duplicates += 1;
                } else {
                    conflicting += 1;
                }
                if replace {
                    entry.insert((reading, rec.engine));
                }
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((reading, rec.engine));
                used += 1;
            }
        }
    };
    let scan = paths.iter().try_for_each(|path| -> Result<()> {
        let scanned = visit_file(path, limits.get(path).copied(), pool, |status| match status {
            Some(ReadingCandidate {
                engine: is_engine,
                reading,
            }) => {
                engine += usize::from(is_engine);
                imported += usize::from(!is_engine);
                if let Some(reading) = reading {
                    visit_record(reading);
                } else {
                    invalid += 1;
                }
            }
            None => other += 1,
        })?;
        if let Some(ignored_tail) = scanned {
            tails += usize::from(ignored_tail);
        } else {
            skipped += 1;
            eprintln!("journal: skipped (not a tree journal): {}", path.display());
        }
        Ok(())
    });
    eprintln!(
        "journal: engine={engine}, imported={imported}, other={other}, used={used}, duplicates={duplicates}, invalid={invalid}, conflicting={conflicting}, ignored-tail={tails}, skipped-files={skipped}, errors={}",
        usize::from(scan.is_err())
    );
    scan?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_parse_error_precedes_later_read_error() {
        let record = super::super::tests::journal_record(30).to_string();
        for bad_line in [None, Some(b"{invalid}\n".as_slice())] {
            let scan = |visit_line: &mut dyn FnMut(&[u8]) -> Result<()>| -> Result<Option<bool>> {
                visit_line(record.as_bytes())?;
                if let Some(line) = bad_line {
                    visit_line(line)?;
                }
                Err(std::io::Error::other("台帳の読み込みに失敗しました").into())
            };
            let run = |threads| {
                let path = Path::new("journal.jsonl");
                let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
                let mut visited = 0;
                let err = visit_batched(
                    path,
                    &pool,
                    |visit_line| scan(visit_line).context("台帳: journal.jsonl"),
                    |_| visited += 1,
                )
                .unwrap_err();
                assert_eq!(visited, 1);
                format!("{err:#}")
            };
            let expected = run(1);
            let message = if bad_line.is_some() {
                "tree 台帳の形式が不正です"
            } else {
                "台帳の読み込みに失敗しました"
            };
            assert!(expected.contains(message), "{expected}");
            assert_eq!(run(2), expected);
        }
    }

    #[test]
    fn prefix_collision_requires_schema_and_empty_schema_fingerprint_has_no_depths() {
        let depths = Depths {
            fingerprints: BTreeSet::from(["a".repeat(64), format!("aaaaaaaa{}", "b".repeat(56))]),
            ..Depths::default()
        };
        let row = crate::book_tree::master_table::test_row(&[("cond", "aaaaaaaa".into())]);
        let error = depths.depths(&Schema::default(), &row).unwrap_err();
        assert!(error.to_string().contains("衝突"));

        let dir = tempfile::tempdir().unwrap();
        crate::book_tree::schema::test_schema(dir.path());
        std::fs::write(dir.path().join("sources.tsv"), "source\tdescription\treplaceable\n")
            .unwrap();
        let path = dir.path().join("conditions.tsv");
        let mut table = std::fs::read_to_string(&path).unwrap();
        table.push_str(&format!("aaaaaaaa{}\n", "\t".repeat(12)));
        std::fs::write(path, table).unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        assert_eq!(depths.depths(&schema, &row).unwrap(), None);
    }
}
