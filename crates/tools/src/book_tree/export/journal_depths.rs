mod cache;
#[cfg(test)]
mod cache_tests;

use super::{Schema, master_table::Row};
use crate::book_db::{position_from_sfen, strip_ply};
use crate::book_tree::journal;
use anyhow::{Context, Result, ensure};
pub(super) use cache::Cache;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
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

#[derive(Deserialize, Serialize)]
struct ValidatedReading {
    fingerprint: String,
    key: String,
    tag: String,
    nodes_limit: Option<u64>,
    nodes: Option<u64>,
    bestmove: String,
    multipv: Vec<journal::Pv>,
    engine: bool,
}

impl ValidatedReading {
    fn into_entry(self) -> ((String, String), journal::Reading, bool) {
        let key = (self.fingerprint, self.key.clone());
        let reading = journal::Reading {
            skipped: None,
            forced_move: None,
            tag: self.tag,
            ply: 0,
            key: self.key,
            nodes_limit: self.nodes_limit,
            time_limit_ms: None,
            nodes: self.nodes,
            sec: 0.0,
            threads: 0,
            hash: 0,
            draw: BTreeMap::new(),
            multipv: self.multipv,
            bestmove: self.bestmove,
        };
        (key, reading, self.engine)
    }
}

fn validate_record(rec: journal::Record) -> Result<(String, journal::Reading)> {
    ensure!(
        rec.settings.computed_fingerprint()? == rec.settings.fingerprint,
        "台帳の指紋と条件が一致しません"
    );
    let mut reading = rec.reading;
    reading.key =
        strip_ply(&position_from_sfen(&format!("{} 1", strip_ply(&reading.key)))?.to_sfen())
            .to_owned();
    reading.validate(&rec.settings)?;
    Ok((rec.settings.fingerprint, reading))
}

struct ReadingCandidate {
    engine: bool,
    invalid: bool,
    reading: Option<ValidatedReading>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Counts {
    engine: usize,
    imported: usize,
    other: usize,
    invalid: usize,
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.engine += other.engine;
        self.imported += other.imported;
        self.other += other.other;
        self.invalid += other.invalid;
    }

    fn count(&mut self, candidate: Option<&ReadingCandidate>) {
        if let Some(candidate) = candidate {
            self.engine += usize::from(candidate.engine);
            self.imported += usize::from(!candidate.engine);
            self.invalid += usize::from(candidate.invalid);
        } else {
            self.other += 1;
        }
    }
}

const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_BATCH_LINES: usize = 1024;

fn parse_line(bytes: &[u8]) -> Result<Option<ReadingCandidate>> {
    let rec = journal::parse_record(bytes)?;
    let engine = rec.provenance == "engine";
    if engine || rec.provenance.starts_with("journal:") || rec.provenance.starts_with("app:") {
        let validated = validate_record(rec);
        let invalid = validated.is_err();
        let reading = validated.ok().and_then(|(fingerprint, reading)| {
            (!reading.is_shallow() && reading.has_result()).then_some(ValidatedReading {
                fingerprint,
                key: reading.key,
                tag: reading.tag,
                nodes_limit: reading.nodes_limit,
                nodes: reading.nodes,
                bestmove: reading.bestmove,
                multipv: reading.multipv,
                engine,
            })
        });
        Ok(Some(ReadingCandidate {
            engine,
            invalid,
            reading,
        }))
    } else {
        Ok(None)
    }
}

fn visit_batched(
    mut reader: &mut dyn BufRead,
    mut line: Vec<u8>,
    pool: &rayon::ThreadPool,
    mut complete_line: impl FnMut(&[u8]),
    mut visit: impl FnMut(Option<ReadingCandidate>),
) -> Result<bool> {
    let serial = pool.current_num_threads() == 1;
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
    let scanned = (|| loop {
        if line.is_empty() || !line.ends_with(b"\n") {
            return Ok(!line.is_empty());
        }
        complete_line(&line);
        if serial || line.len() > MAX_BATCH_BYTES {
            visit(parse_line(&line)?);
        } else {
            bytes.extend_from_slice(&line);
            ends.push(bytes.len());
            if ends.len() == MAX_BATCH_LINES {
                drain(&mut bytes, &mut ends, &mut visit)?;
            }
        }

        line.clear();
        if ends.is_empty() {
            reader.read_until(b'\n', &mut line)?;
        } else {
            let remaining = MAX_BATCH_BYTES - bytes.len();
            (&mut reader).take((remaining + 1) as u64).read_until(b'\n', &mut line)?;
            if line.len() > remaining {
                // 次の行の続きを読む前に、既読の行のエラーを確定する。
                drain(&mut bytes, &mut ends, &mut visit)?;
                if !line.ends_with(b"\n") {
                    reader.read_until(b'\n', &mut line)?;
                }
            }
        }
    })();
    // 読み込みが失敗しても、読み込み済みの行のエラーを先に返す。
    if !ends.is_empty() {
        drain(&mut bytes, &mut ends, &mut visit)?;
    }
    scanned
}

fn visit_file(
    path: &Path,
    source: journal::RecordFile,
    hit: Option<cache::Hit>,
    pool: &rayon::ThreadPool,
    mut cache: Option<&mut Cache>,
    total: &mut Counts,
    mut visit: impl FnMut(ValidatedReading),
) -> Result<Option<bool>> {
    let mut prefix = cache::Prefix::default();
    let mut counts = Counts::default();
    if let Some(cache) = cache.as_deref_mut() {
        cache.note_lookup(hit.is_some());
    }
    let previous_len = hit.as_ref().map(|hit| hit.prefix.len);
    let mut reader = BufReader::new(source.file.take(source.limit - previous_len.unwrap_or(0)));
    let (first, tree, tail_read) = if let Some(hit) = &hit {
        let tree = hit.tree();
        let mut first = Vec::new();
        let tail_read = if tree {
            reader.read_until(b'\n', &mut first)
        } else {
            Ok(0)
        };
        (first, tree, tail_read)
    } else {
        let (first, tree) = journal::first_record(&mut reader)?;
        (first, tree, Ok(0))
    };
    let mut staged = if cache.is_some() && first.ends_with(b"\n") {
        Some(cache::StagedBody::new().map_err(anyhow::Error::from))
    } else {
        None
    };
    let scanned = (|| {
        if let Some(mut hit) = hit {
            counts = hit.counts();
            hit.replay(&mut staged, &mut visit)?;
            prefix = hit.prefix;
        }
        // 追記が未完了なら書き直さず、読み取りエラーも先頭部分の集計の後に返す。
        tail_read?;
        if !tree {
            if staged.is_some() {
                prefix.extend(&first);
            }
            return Ok(None);
        }
        visit_batched(
            &mut reader,
            first,
            pool,
            |bytes| {
                if cache.is_some() {
                    prefix.extend(bytes);
                }
            },
            |candidate| {
                counts.count(candidate.as_ref());
                if let Some(reading) = candidate.and_then(|candidate| candidate.reading) {
                    cache::record(&mut staged, &reading);
                    visit(reading);
                }
            },
        )
        .map(Some)
    })();
    total.add(counts);
    let scanned = scanned.with_context(|| format!("台帳: {}", path.display()))?;
    if let (Some(cache), Some(staged)) = (cache, staged)
        && prefix.len > 0
        && previous_len != Some(prefix.len)
    {
        cache.stage(path, &prefix, tree, counts, staged);
    }
    Ok(scanned)
}

/// 先読みで同時に開く台帳の本数 (最大 32)。台帳とキャッシュで 1 本につき 2 つの記述子を使うので、
/// 記述子の上限の 1/16 までに抑え、上限が小さいときは先読みしない (1 を返す)。
fn prefetch_width() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit は渡した rlimit 構造体に書き込むだけ。
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return 1;
        }
        usize::try_from(limit.rlim_cur / 16).unwrap_or(usize::MAX).clamp(1, 32)
    }
    #[cfg(not(unix))]
    {
        32
    }
}

fn open_file(
    path: &Path,
    limit: Option<u64>,
    cache: Option<&Cache>,
) -> Result<(journal::RecordFile, Option<cache::Hit>)> {
    let mut source = journal::RecordFile::open(path, limit)?;
    let hit = cache
        .map(|cache| cache.lookup(path, &mut source))
        .transpose()
        .with_context(|| format!("台帳: {}", path.display()))?
        .flatten();
    Ok((source, hit))
}

pub(super) fn load(
    paths: &[PathBuf],
    limits: &BTreeMap<PathBuf, u64>,
    keys: &BTreeSet<&str>,
    pool: &rayon::ThreadPool,
    cache: Option<&mut Cache>,
) -> Result<Depths> {
    load_reported(paths, limits, keys, pool, cache, |line| eprintln!("{line}"))
}

fn load_reported(
    paths: &[PathBuf],
    limits: &BTreeMap<PathBuf, u64>,
    keys: &BTreeSet<&str>,
    pool: &rayon::ThreadPool,
    mut cache: Option<&mut Cache>,
    mut report: impl FnMut(String),
) -> Result<Depths> {
    let mut result = Depths::default();
    let mut counts = Counts::default();
    let mut duplicates = 0;
    let mut used = 0;
    let mut conflicting = 0;
    let mut tails = 0;
    let mut skipped = 0;
    let mut visit_record = |rec: ValidatedReading| {
        result.fingerprints.insert(rec.fingerprint.clone());
        if !keys.contains(rec.key.as_str()) {
            return;
        }
        let (key, reading, engine) = rec.into_entry();
        match result.readings.entry(key) {
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let (previous, previous_is_engine) = entry.get();
                let replace = if reading.nodes_limit.is_none()
                    || (reading.app_node() && previous.app_node())
                {
                    journal::compare_readings(&reading, "", previous, "").is_gt()
                } else if reading.app_node() != previous.app_node() {
                    !reading.app_node()
                } else {
                    engine && !previous_is_engine
                };
                if previous.same_values(&reading) {
                    duplicates += 1;
                } else {
                    conflicting += 1;
                }
                if replace {
                    entry.insert((reading, engine));
                }
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((reading, engine));
                used += 1;
            }
        }
    };
    let mut scan_file = |path: &Path, (source, hit), cache: Option<&mut Cache>| -> Result<()> {
        let scanned = visit_file(path, source, hit, pool, cache, &mut counts, &mut visit_record)?;
        if let Some(ignored_tail) = scanned {
            tails += usize::from(ignored_tail);
        } else {
            skipped += 1;
            report(format!("journal: skipped (not a tree journal): {}", path.display()));
        }
        Ok(())
    };
    let scan = (|| -> Result<()> {
        // 長さ指定のない台帳は、先読みで読取長を早く確定させない。
        let width = prefetch_width();
        if cache.is_some()
            && width > 1
            && pool.current_num_threads() > 1
            && paths.iter().all(|path| limits.contains_key(path))
        {
            // 照合済みのファイルは走査まで開いたままにする。
            for batch in paths.chunks(width) {
                let opened: Vec<_> = pool.install(|| {
                    batch
                        .par_iter()
                        .map(|path| open_file(path, limits.get(path).copied(), cache.as_deref()))
                        .collect()
                });
                for (path, file) in batch.iter().zip(opened) {
                    scan_file(path, file?, cache.as_deref_mut())?;
                }
            }
        } else {
            for path in paths {
                let file = open_file(path, limits.get(path).copied(), cache.as_deref())?;
                scan_file(path, file, cache.as_deref_mut())?;
            }
        }
        Ok(())
    })();
    let Counts {
        engine,
        imported,
        other,
        invalid,
    } = counts;
    report(format!(
        "journal: engine={engine}, imported={imported}, other={other}, used={used}, duplicates={duplicates}, invalid={invalid}, conflicting={conflicting}, ignored-tail={tails}, skipped-files={skipped}, errors={}",
        usize::from(scan.is_err())
    ));
    scan?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, BufReader, Cursor};

    #[test]
    fn buffered_parse_error_precedes_later_read_error() {
        struct FailingReader;

        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("台帳の読み込みに失敗しました"))
            }
        }

        let first = format!("{}\n", super::super::tests::journal_record(30)).into_bytes();
        for tail in [b"".as_slice(), b"{invalid}\n"] {
            let run = |threads| {
                let mut reader = BufReader::new(tail.chain(FailingReader));
                let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
                let mut visited = 0;
                let err =
                    visit_batched(&mut reader, first.clone(), &pool, |_| {}, |_| visited += 1)
                        .unwrap_err();
                assert_eq!(visited, 1);
                format!("{err:#}")
            };
            let expected = run(1);
            let message = if tail.is_empty() {
                "台帳の読み込みに失敗しました"
            } else {
                "tree 台帳の形式が不正です"
            };
            assert!(expected.contains(message), "{expected}");
            assert_eq!(run(2), expected);
        }
    }

    #[test]
    fn buffered_parse_error_precedes_reading_the_rest_of_an_oversized_line() {
        let record = super::super::tests::journal_record(30);
        let prefix = format!("{record}\n{{invalid}}\n");
        let long_line_bytes = 3 * MAX_BATCH_BYTES;
        let contents = format!("{prefix}{record}{}\n", " ".repeat(long_line_bytes));
        let run = |threads| {
            let mut reader = BufReader::new(Cursor::new(contents.as_bytes()));
            let mut first = Vec::new();
            reader.read_until(b'\n', &mut first).unwrap();
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let mut visited = 0;
            let err = visit_batched(
                &mut reader,
                first,
                &pool,
                |_| {},
                |candidate| {
                    assert!(candidate.unwrap().reading.is_some());
                    visited += 1;
                },
            )
            .unwrap_err();
            assert_eq!(visited, 1);
            // 先読みの分を除いた消費位置が、束の上限を 1 バイト超えた所で止まっている。
            let consumed = reader.get_ref().position() - reader.buffer().len() as u64;
            assert!(consumed <= (prefix.len() + MAX_BATCH_BYTES + 1) as u64, "{consumed}");
            format!("{err:#}")
        };
        let expected = run(1);
        assert!(expected.contains("tree 台帳の形式が不正です"), "{expected}");
        assert_eq!(run(2), expected);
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
