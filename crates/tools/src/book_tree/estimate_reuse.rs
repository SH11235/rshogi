//! 読みが見つからなかった局面も記録する。そこへの追記で木の先が変わる。
use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, path::Path};

pub(super) struct Tracked<'a> {
    journal: &'a Journal,
    keys: RefCell<BTreeSet<String>>,
}

impl<'a> Tracked<'a> {
    pub(super) fn new(journal: &'a Journal) -> Self {
        Self {
            journal,
            keys: RefCell::default(),
        }
    }
    fn lookup(&self, key: &str) -> &Journal {
        let mut keys = self.keys.borrow_mut();
        if !keys.contains(key) {
            keys.insert(key.to_owned());
        }
        self.journal
    }
}

impl Readings for Tracked<'_> {
    fn get(&self, key: &str) -> Option<&Reading> {
        self.lookup(key).get(key)
    }
    fn get_preferred(&self, key: &str, preferred: Option<&str>) -> Option<&Reading> {
        self.lookup(key).get_preferred(key, preferred)
    }
    fn condition(&self, key: &str, preferred: Option<&str>) -> Option<&str> {
        self.lookup(key).condition(key, preferred)
    }
    fn shallow(&self, key: &str, fp: &str) -> Option<&Reading> {
        self.lookup(key).shallow(key, fp)
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    inputs: String,
    keys: BTreeSet<String>,
    readings: String,
    files: BTreeMap<String, String>,
}

pub(super) struct Reuse {
    line: usize,
    path: PathBuf,
    inputs: String,
}

impl Reuse {
    pub(super) fn new(
        path: PathBuf,
        tree: &Tree,
        fp: &str,
        line: usize,
        program: &str,
    ) -> Result<Self> {
        let data = serde_json::to_vec(&(
            program,
            &tree.def,
            &tree.roots,
            &tree.root_order,
            &tree.game,
            &tree.game_lines,
            &tree.skip_condition,
            fp,
        ))?;
        Ok(Self {
            line,
            path,
            inputs: format!("{:x}", Sha256::digest(data)),
        })
    }

    fn read(&self, journal: &Journal) -> Option<(Estimate, Saved)> {
        let data = std::fs::read_to_string(&self.path).ok()?;
        let (checksum, body) = data.split_once('\n')?;
        if checksum != format!("{:x}", Sha256::digest(body)) {
            return None;
        }
        let mut saved: Saved = serde_json::from_str(body).ok()?;
        if saved.inputs != self.inputs
            || saved.files.keys().any(|k| !valid_name(k))
            || journal.signature(&saved.keys).ok()? != saved.readings
        {
            return None;
        }
        #[derive(Deserialize)]
        struct Summary {
            #[serde(flatten)]
            estimate: Estimate,
            mains: Vec<MainLine>,
        }
        let summary = saved.files.get_mut(SNAPSHOT)?;
        let Summary {
            mut estimate,
            mains,
        } = serde_json::from_str(summary).ok()?;
        if estimate.line != self.line {
            estimate.line = self.line;
            *summary = serde_json::to_string(&Snapshot {
                estimate: &estimate,
                mains,
            })
            .ok()?;
        }
        Some((estimate, saved))
    }

    pub(super) fn restore(&self, dir: &Path, journal: &Journal) -> Result<Option<Estimate>> {
        let Some((estimate, saved)) = self.read(journal) else {
            return Ok(None);
        };
        ensure!(!dir.exists(), "同じ木の出力先が重なります: {}", dir.display());
        std::fs::create_dir_all(dir)?;
        for (name, data) in saved.files {
            write_atomic(&dir.join(name), &data)?;
        }
        Ok(Some(estimate))
    }

    pub(super) fn save(&self, dir: &Path, tracked: Tracked<'_>) -> Result<()> {
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("写しの名前が不正です"))?;
            ensure!(valid_name(&name) && entry.file_type()?.is_file(), "写しの形式が違います");
            files.insert(name, std::fs::read_to_string(entry.path())?);
        }
        let keys = tracked.keys.into_inner();
        let readings = tracked.journal.signature(&keys)?;
        let body = serde_json::to_string(&Saved {
            inputs: self.inputs.clone(),
            keys,
            readings,
            files,
        })?;
        write_atomic(&self.path, &format!("{:x}\n{body}", Sha256::digest(&body)))
    }
}

fn valid_name(name: &str) -> bool {
    matches!(name, SNAPSHOT | "node_moves.tsv" | "registration_status.json")
        || name
            .strip_prefix('d')
            .and_then(|s| s.strip_suffix(".jsonl"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
