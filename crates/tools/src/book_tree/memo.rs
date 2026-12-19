use super::model::{NEGAMAX_EXACT_CALLS, Tree};
use crate::common::io::write_atomic;
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

// 伝播・停止・判定の意味や参照する入力が変わるときも版を上げる。
const VERSION: u32 = 1;

#[derive(Serialize)]
pub(super) enum Decision {
    Rejected,
    Unresolved,
    Unsettled,
}

fn key(tree: &Tree, decision: Decision) -> Result<String> {
    let def = &tree.def;
    // 台帳用の ReadingRecord への変換を避け、宣言勝ちと構造上の接続も区別する。
    let readings: Vec<_> = tree
        .nodes
        .iter()
        .map(|(key, r)| (key, &r.bestmove, &r.multipv, &r.forced_move, &r.skipped))
        .collect();
    let input = (
        VERSION,
        decision,
        NEGAMAX_EXACT_CALLS,
        (
            def.draw,
            def.draw_black,
            def.draw_white,
            def.depth,
            def.extend,
            &def.own,
            def.stop,
            def.stop_run,
        ),
        readings,
        &tree.edge,
        &tree.level,
        &tree.parents,
        &tree.roots,
        &tree.candidates,
        &tree.game_lines,
    );
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&input)?)))
}

type Entries = BTreeMap<String, String>;

pub(super) struct Memo {
    path: PathBuf,
    previous: Entries,
    used: Entries,
    #[cfg(test)]
    hits: usize,
}

fn decode(data: &str) -> Option<Entries> {
    let (checksum, payload) = data.split_once('\n')?;
    if checksum != format!("{:x}", Sha256::digest(payload)) {
        return None;
    }
    let (version, entries): (u32, Entries) = serde_json::from_str(payload).ok()?;
    (version == VERSION).then_some(entries)
}

impl Memo {
    pub(super) fn load(path: PathBuf) -> Self {
        let previous = std::fs::read_to_string(&path)
            .ok()
            .and_then(|data| decode(&data))
            .unwrap_or_default();
        Self {
            path,
            previous,
            used: Entries::new(),
            #[cfg(test)]
            hits: 0,
        }
    }

    pub(super) fn save(&self) -> Result<()> {
        let payload = serde_json::to_string(&(VERSION, &self.used))?;
        write_atomic(&self.path, &format!("{:x}\n{payload}", Sha256::digest(&payload)))
    }
}

pub(super) fn decide<T: Serialize + DeserializeOwned>(
    memo: Option<&mut Memo>,
    tree: &Tree,
    decision: Decision,
    compute: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let Some(memo) = memo else { return compute() };
    let key = key(tree, decision)?;
    if let Some(data) = memo.used.get(&key).or_else(|| memo.previous.get(&key))
        && let Ok(result) = serde_json::from_str(data)
    {
        #[cfg(test)]
        {
            memo.hits += 1;
        }
        if let Some(data) = memo.previous.remove(&key) {
            memo.used.insert(key, data);
        }
        return Ok(result);
    }
    let result = compute()?;
    memo.previous.remove(&key);
    memo.used.insert(key, serde_json::to_string(&result)?);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::super::journal::{Readings, digest};
    use super::super::model::{
        child,
        prefetch_tests::{extended_fixture, settle_fixture},
    };
    use super::super::tests::{reading, skip_fixture};
    use super::*;

    fn compare<R: Readings>(mut fixture: impl FnMut(&std::path::Path) -> (Tree, R)) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tree.memo");
        let mut baseline = None;
        for pass in 0..3 {
            let out = dir.path().join(pass.to_string());
            std::fs::create_dir(&out).unwrap();
            let (mut tree, cache) = fixture(&out);
            let missing = if pass == 0 {
                tree.advance(&cache).unwrap()
            } else {
                let mut memo = Memo::load(path.clone());
                let missing = tree.advance_with_memo(&cache, Some(&mut memo)).unwrap();
                assert!(!memo.used.is_empty());
                if pass == 2 {
                    assert_eq!(memo.hits, memo.used.len());
                }
                memo.save().unwrap();
                missing
            };
            let snapshot = out.join("snapshot");
            let mains = tree
                .write_snapshot(&snapshot, &missing.iter().map(|(k, _)| k.clone()).collect(), true)
                .unwrap();
            let result = (
                missing,
                tree.round,
                tree.settle_rounds_used,
                tree.finished,
                tree.normal_unresolved,
                digest(&snapshot).unwrap(),
                serde_json::to_vec(&mains).unwrap(),
            );
            if let Some(expected) = &baseline {
                assert_eq!(&result, expected);
            } else {
                baseline = Some(result);
            }
        }
    }

    #[test]
    fn replay_matches_skip_rounds_and_settle() {
        compare(|dir| {
            let (tree, mut journal, settings, key) = skip_fixture(dir, 0, -500);
            let next = child(&key, "5a4a").unwrap();
            journal
                .append(reading(&next, &[("4i3i", 501)], &settings), &settings, "engine".into())
                .unwrap();
            (tree, journal)
        });
        compare(|_| {
            let (mut tree, cache, _) = extended_fixture(10);
            tree.def.extra.clear();
            (tree, cache)
        });
        for complete in [false, true] {
            compare(|_| {
                let (tree, mut cache, keys) = settle_fixture(3);
                if complete {
                    let next = child(&keys[1], "5a6a").unwrap();
                    let mut node = cache[&keys[2]].clone();
                    node.key.clone_from(&next);
                    node.multipv[0].cp = -300;
                    cache.insert(next, node);
                }
                (tree, cache)
            });
        }
    }

    #[test]
    fn key_tracks_decision_readings_and_game_path() {
        let (mut tree, cache, keys) = settle_fixture(3);
        tree.advance(&cache).unwrap();
        let original = key(&tree, Decision::Unsettled).unwrap();
        assert_ne!(original, key(&tree, Decision::Unresolved).unwrap());
        tree.nodes.get_mut(&keys[1]).unwrap().multipv[1].cp += 1;
        assert_ne!(original, key(&tree, Decision::Unsettled).unwrap());
        tree.nodes.get_mut(&keys[1]).unwrap().multipv[1].cp -= 1;
        tree.game_lines[0].2.pop();
        assert_ne!(original, key(&tree, Decision::Unsettled).unwrap());
    }

    #[test]
    fn corrupt_or_obsolete_entries_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tree.memo");
        let (tree, _, _) = settle_fixture(3);
        let mut memo = Memo::load(path.clone());
        decide(Some(&mut memo), &tree, Decision::Rejected, || Ok(vec!["old".to_string()])).unwrap();
        memo.save().unwrap();
        let data = std::fs::read_to_string(&path).unwrap();
        let obsolete = serde_json::to_string(&(VERSION - 1, &memo.used)).unwrap();
        for bad in [
            data.replace("old", "bad"),
            format!("{:x}\n{obsolete}", Sha256::digest(&obsolete)),
            "{".into(),
        ] {
            std::fs::write(&path, bad).unwrap();
            let mut memo = Memo::load(path.clone());
            assert!(memo.previous.is_empty());
            decide(Some(&mut memo), &tree, Decision::Unresolved, || {
                Ok(super::super::model::Pending::new())
            })
            .unwrap();
            memo.save().unwrap();
            assert_eq!(Memo::load(path.clone()).previous, memo.used);
        }
    }
}
