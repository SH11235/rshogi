use super::{Journal, Validity, parse_stored_record};
use crate::common::io::write_atomic;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(in crate::book_tree) fn program() -> Option<&'static str> {
    static PROGRAM: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROGRAM
        .get_or_init(|| std::env::current_exe().ok().and_then(|p| super::digest(&p).ok()))
        .as_deref()
}
const BLOCK: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize, PartialEq)]
struct Decisions {
    digest: String,
    flags: String,
}

#[derive(Default)]
pub(in crate::book_tree) struct Validation {
    previous: Vec<Decisions>,
    current: Vec<Decisions>,
    bytes: Vec<u8>,
    ends: Vec<(usize, bool)>,
    #[cfg(test)]
    pub(in crate::book_tree) hits: usize,
}

impl Validation {
    pub(in crate::book_tree) fn load(dir: &Path) -> Self {
        let read = || {
            let text = std::fs::read_to_string(dir.join(".journal-validation")).ok()?;
            let (hash, data) = text.split_once('\n')?;
            if format!("{:x}", Sha256::digest(data)) != hash {
                return None;
            }
            let (version, blocks): (String, Vec<Decisions>) = serde_json::from_str(data).ok()?;
            (version == program()?).then_some(blocks)
        };
        Self {
            previous: read().unwrap_or_default(),
            ..Self::default()
        }
    }

    pub(in crate::book_tree) fn save(&self, dir: &Path) -> Result<()> {
        if self.previous != self.current
            && let Some(program) = program()
        {
            let text = serde_json::to_string(&(program, &self.current))?;
            write_atomic(
                &dir.join(".journal-validation"),
                &format!("{:x}\n{text}", Sha256::digest(&text)),
            )?;
        }
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        line: &[u8],
        include: bool,
        journal: &mut Journal,
        validity: &mut Validity,
    ) -> Result<()> {
        self.bytes.extend_from_slice(line);
        self.ends.push((self.bytes.len(), include));
        if self.bytes.len() >= BLOCK {
            self.flush(journal, validity)?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, journal: &mut Journal, validity: &mut Validity) -> Result<()> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        let previous = self.previous.get(self.current.len());
        let cached = previous.filter(|block| {
            let n = block.flags.len();
            n > 0
                && n <= self.ends.len()
                && block.flags.bytes().zip(&self.ends).all(|(flag, &(_, included))| {
                    if included {
                        matches!(flag, b'0' | b'1')
                    } else {
                        flag == b'-'
                    }
                })
                && block.digest
                    == format!("{:x}", Sha256::digest(&self.bytes[..self.ends[n - 1].0]))
        });
        let mut flags = String::with_capacity(self.ends.len());
        let mut start = 0;
        for (i, &(end, include)) in self.ends.iter().enumerate() {
            if include {
                let record = parse_stored_record(&self.bytes[start..end])?;
                let valid =
                    if let Some(flag) = cached.and_then(|block| block.flags.as_bytes().get(i)) {
                        #[cfg(test)]
                        {
                            self.hits += 1;
                        }
                        *flag == b'1'
                    } else {
                        validity.valid(&record)?
                    };
                journal.ingest_validated(record, valid);
                flags.push(if valid { '1' } else { '0' });
            } else {
                flags.push('-');
            }
            start = end;
        }
        let digest = if let Some(block) = cached.filter(|b| b.flags.len() == flags.len()) {
            block.digest.clone()
        } else {
            format!("{:x}", Sha256::digest(&self.bytes))
        };
        self.current.push(Decisions { digest, flags });
        self.bytes.clear();
        self.ends.clear();
        Ok(())
    }
}
