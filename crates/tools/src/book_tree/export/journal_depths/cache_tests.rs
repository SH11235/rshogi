use super::*;
use crate::book_tree::reply_graph::HIRATE_KEY;
use std::fs;

struct Trial {
    dir: tempfile::TempDir,
    pool: rayon::ThreadPool,
}

impl Trial {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("journals")).unwrap();
        Self {
            dir,
            pool: rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap(),
        }
    }

    fn journal(&self, name: &str) -> PathBuf {
        self.dir.path().join("journals").join(format!("{name}.jsonl"))
    }

    fn cache(&self) -> Cache {
        Cache::new(self.dir.path().join("cache"), "test executable".into())
    }

    fn compare(
        &self,
        keys: BTreeSet<&str>,
        limits: &[(&Path, u64)],
        writes: usize,
    ) -> (Result<Depths, String>, Vec<String>) {
        let paths = super::super::reads::expand(&[self.dir.path().join("journals")]).unwrap();
        let run = |cache| {
            let limits: BTreeMap<_, _> = limits
                .iter()
                .map(|(path, limit)| (path.canonicalize().unwrap(), *limit))
                .collect();
            let mut report = Vec::new();
            let result =
                load_reported(&paths, &limits, &keys, &self.pool, cache, |line| report.push(line))
                    .map_err(|e| format!("{e:#}"));
            (result, report)
        };
        let mut cache = self.cache();
        let expected = run(None);
        let cached = run(Some(&mut cache));
        assert_eq!(cached, expected);
        if cached.0.is_ok() {
            assert_eq!(cache.pending_count(), writes);
            let stats = cache.publish(&paths);
            assert_eq!((stats.saved, stats.failed), (writes, 0));
            assert_eq!(stats.hits + stats.misses, paths.len());
        }
        cached
    }

    fn hit(&self, path: &Path) -> Option<cache::Hit> {
        let path = path.canonicalize().unwrap();
        let mut source = journal::RecordFile::open(&path, None).unwrap();
        self.cache().lookup(&path, &mut source).unwrap()
    }
}

fn record(depth: u32) -> serde_json::Value {
    super::super::tests::journal_record(depth)
}

#[test]
fn journal_cache_growth_order_and_key_changes() {
    let trial = Trial::new();
    let empty = trial.journal("a");
    let live = trial.journal("b");
    let non_tree = trial.journal("c");
    let unfinished = trial.journal("d");
    let mut first = record(30);
    first["reading"]["multipv"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"move": "2g2f", "cp": 5, "depth": 25}));
    let mut invalid = first.clone();
    invalid["reading"]["nodes_limit"] = serde_json::json!(11);
    let mut imported = first.clone();
    imported["provenance"] = serde_json::json!("app:test");
    let mut other = first.clone();
    other["provenance"] = serde_json::json!("elsewhere");
    let mut shallow = first.clone();
    shallow["reading"]["tag"] = serde_json::json!("serve:shallow");
    shallow["settings"]["shallow"] = serde_json::json!(true);
    let settings: journal::Settings = serde_json::from_value(shallow["settings"].clone()).unwrap();
    shallow["settings"]["fingerprint"] =
        serde_json::json!(settings.computed_fingerprint().unwrap());

    let mut no_result = imported.clone();
    no_result["reading"]["tag"] = serde_json::json!("app:test");
    no_result["reading"]["multipv"] = serde_json::json!([]);
    no_result["reading"]["bestmove"] = serde_json::json!("");
    let prefix = format!("{first}\n{invalid}\n{imported}\n{other}\n{shallow}\n{no_result}\n");
    let next = record(40);
    fs::write(&live, format!("{prefix}{next}")).unwrap();
    fs::write(&empty, "").unwrap();
    fs::write(&non_tree, "{\"kind\":\"parent\"}\n{invalid}\n").unwrap();
    fs::write(&unfinished, next.to_string()).unwrap();

    let (depths, report) = trial.compare(BTreeSet::new(), &[], 2);
    let depths = depths.unwrap();
    assert_eq!(depths.fingerprints.len(), 1);
    assert!(depths.readings.is_empty());
    assert_eq!(
        report.last().unwrap(),
        "journal: engine=3, imported=2, other=1, used=0, duplicates=0, invalid=1, conflicting=0, ignored-tail=1, skipped-files=3, errors=0"
    );
    assert_eq!(trial.hit(&live).unwrap().prefix.len, prefix.len() as u64);
    assert!(!trial.hit(&non_tree).unwrap().tree());
    assert!(trial.hit(&empty).is_none());
    assert!(trial.hit(&unfinished).is_none());

    let keys = BTreeSet::from([HIRATE_KEY]);
    let (depths, _) = trial.compare(keys.clone(), &[], 0);
    let depths = depths.unwrap();
    let (reading, _) = depths.readings.values().next().unwrap();
    assert_eq!(
        reading.multipv.iter().map(|pv| (pv.mv.as_str(), pv.depth)).collect::<Vec<_>>(),
        [("7g7f", 30), ("2g2f", 25)]
    );

    fs::write(&empty, format!("{}\n", record(20))).unwrap();
    fs::write(&unfinished, format!("{next}\n")).unwrap();
    fs::write(&live, format!("{prefix}{next}\n{invalid}\n{first}\n")).unwrap();
    fs::write(trial.journal("00-new"), format!("{}\n", record(10))).unwrap();
    let (depths, _) = trial.compare(keys, &[], 4);
    let depths = depths.unwrap();
    let (reading, _) = depths.readings.values().next().unwrap();
    assert_eq!(reading.multipv[0].depth, 10);

    fs::write(&non_tree, format!("{next}\n")).unwrap();
    assert!(trial.hit(&non_tree).is_none());
    assert!(trial.compare(BTreeSet::from([HIRATE_KEY]), &[], 1).0.is_ok());
    assert!(trial.hit(&non_tree).unwrap().tree());
}

#[test]
fn journal_cache_limits_rewrites_and_corruption() {
    let trial = Trial::new();
    let path = trial.journal("one");
    let first = format!("{}\n", record(30));
    let second = format!("{}\n", record(40));
    let full = format!("{first}{second}");
    let keys = BTreeSet::from([HIRATE_KEY]);

    fs::write(&path, &full).unwrap();
    let (depths, _) = trial.compare(keys.clone(), &[(&path, 0)], 0);
    assert!(depths.unwrap().fingerprints.is_empty());
    assert!(trial.hit(&path).is_none());
    assert!(trial.compare(keys.clone(), &[(&path, full.len() as u64)], 1).0.is_ok());
    assert!(trial.compare(keys.clone(), &[(&path, 0)], 0).0.unwrap().fingerprints.is_empty());
    assert_eq!(trial.hit(&path).unwrap().prefix.len, full.len() as u64);
    assert!(trial.compare(keys.clone(), &[(&path, first.len() as u64)], 1).0.is_ok());
    assert_eq!(trial.hit(&path).unwrap().prefix.len, first.len() as u64);
    assert!(trial.compare(keys.clone(), &[], 1).0.is_ok());

    let rewritten = format!("{}\n{second}", record(50));
    assert_eq!(rewritten.len(), full.len());
    fs::write(&path, &rewritten).unwrap();
    assert!(trial.hit(&path).is_none());
    let (depths, _) = trial.compare(keys.clone(), &[], 1);
    assert_eq!(depths.unwrap().readings.values().next().unwrap().0.multipv[0].depth, 50);

    let cache_path = fs::read_dir(trial.dir.path().join("cache"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let good = fs::read(&cache_path).unwrap();
    let mut corrupt = good.clone();
    corrupt[0] ^= 1;
    for bytes in [&good[..good.len() / 2], corrupt.as_slice()] {
        fs::write(&cache_path, bytes).unwrap();
        assert!(trial.hit(&path).is_none());
        assert!(trial.compare(keys.clone(), &[], 1).0.is_ok());
        assert_eq!(fs::read(&cache_path).unwrap(), good);
    }
    assert!(trial.compare(keys, &[], 0).0.is_ok());
}

#[test]
fn journal_cache_keeps_first_error_and_partial_counts() {
    let trial = Trial::new();
    let skipped = trial.journal("a");
    let live = trial.journal("b");
    let later = trial.journal("c");
    let first = record(30);
    let mut invalid = first.clone();
    invalid["reading"]["nodes_limit"] = serde_json::json!(0);
    let prefix = format!("{first}\n{invalid}\n");
    fs::write(&skipped, "{\"kind\":\"parent\"}\n").unwrap();
    fs::write(&live, &prefix).unwrap();
    fs::write(&later, format!("{first}\n")).unwrap();
    let keys = BTreeSet::from([HIRATE_KEY]);
    assert!(trial.compare(keys.clone(), &[], 3).0.is_ok());

    fs::write(&live, format!("{prefix}{first}\n{{invalid}}\n{first}\n")).unwrap();
    let limits = [
        (skipped.as_path(), fs::metadata(&skipped).unwrap().len()),
        (live.as_path(), fs::metadata(&live).unwrap().len()),
        (later.as_path(), fs::metadata(&later).unwrap().len() + 1),
    ];
    for limits in [&[][..], limits.as_slice()] {
        let (err, report) = trial.compare(keys.clone(), limits, 0);
        assert!(err.unwrap_err().contains("tree 台帳の形式が不正です"));
        assert_eq!(trial.hit(&live).unwrap().prefix.len, prefix.len() as u64);
        assert_eq!(report.len(), 2);
        assert!(report[0].starts_with("journal: skipped (not a tree journal): "));
        assert_eq!(
            report[1],
            "journal: engine=3, imported=0, other=0, used=1, duplicates=1, invalid=1, conflicting=0, ignored-tail=0, skipped-files=1, errors=1"
        );
    }
}

#[test]
fn journal_cache_truncated_after_check_stops_replay() {
    let trial = Trial::new();
    let live = trial.journal("a");
    fs::write(&live, format!("{}\n{}\n", record(30), record(40))).unwrap();
    let (depths, _) = trial.compare(BTreeSet::from([HIRATE_KEY]), &[], 1);
    depths.unwrap();
    let mut hit = trial.hit(&live).unwrap();
    // 検査の後、読み直す前に本体を 1 行目の後で切り詰める。
    let cached = fs::read_dir(trial.dir.path().join("cache"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "cache"))
        .unwrap();
    let bytes = fs::read(&cached).unwrap();
    let first_line = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
    fs::OpenOptions::new()
        .write(true)
        .open(&cached)
        .unwrap()
        .set_len(first_line as u64)
        .unwrap();
    let mut visited = 0;
    let error = hit.replay(&mut None, &mut |_| visited += 1).unwrap_err();
    assert!(format!("{error:#}").contains("読み込みの途中で変わりました"), "{error:#}");
    assert_eq!(visited, 1);
}

#[test]
fn journal_cache_publication_failure_does_not_fail_export() {
    let trial = Trial::new();
    let path = trial.journal("a");
    fs::write(&path, format!("{}\n", record(30))).unwrap();
    let paths = [path.canonicalize().unwrap()];
    let mut cache = trial.cache();
    fs::write(trial.dir.path().join("cache"), b"not a directory").unwrap();
    let result = load(
        &paths,
        &BTreeMap::new(),
        &BTreeSet::from([HIRATE_KEY]),
        &trial.pool,
        Some(&mut cache),
    )
    .unwrap();
    assert_eq!(result.readings.len(), 1);
    let stats = cache.publish(&paths);
    assert_eq!((stats.hits, stats.misses, stats.saved, stats.failed), (0, 1, 0, 1));
    assert!(stats.first_error.is_some());
}
