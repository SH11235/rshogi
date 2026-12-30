use super::{Journal, Validity, parse_stored_record};
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub(in crate::book_tree) fn program() -> Option<&'static str> {
    static PROGRAM: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROGRAM
        .get_or_init(|| std::env::current_exe().ok().and_then(|p| super::digest(&p).ok()))
        .as_deref()
}

const BLOCK: usize = 4 * 1024 * 1024;
const NAME: &str = ".journal-validation";

fn checksum(bytes: &[u8], flags: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(program().unwrap_or_default());
    hash.update((flags.len() as u64).to_le_bytes());
    hash.update(bytes);
    hash.update(flags);
    hash.finalize().into()
}

#[derive(Default)]
pub(in crate::book_tree) struct Validation {
    previous: Option<BufReader<File>>,
    current: Option<NamedTempFile>,
    bytes: Vec<u8>,
    ends: Vec<(usize, bool)>,
    #[cfg(test)]
    pub(in crate::book_tree) hits: usize,
}

impl Validation {
    pub(in crate::book_tree) fn load(dir: &Path) -> Self {
        if program().is_none() {
            return Self::default();
        }
        let current = std::fs::create_dir_all(dir).and_then(|()| NamedTempFile::new_in(dir));
        Self {
            previous: File::open(dir.join(NAME)).ok().map(BufReader::new),
            current: current
                .inspect_err(|e| eprintln!("検査結果の一時ファイルを作れません: {e}"))
                .ok(),
            ..Self::default()
        }
    }

    pub(in crate::book_tree) fn save(mut self, dir: &Path) -> Result<()> {
        drop(self.previous.take());
        if let Some(mut file) = self.current {
            file.flush()?;
            file.persist(dir.join(NAME))?;
        }
        Ok(())
    }

    // 最後のブロックが追記で伸びたときも、以前の末尾までの検査結果は使える。
    fn read(&mut self) -> Option<(Vec<u8>, [u8; 32])> {
        let mut input = self.previous.take()?;
        let mut len = [0; 4];
        input.read_exact(&mut len).ok()?;
        let n = u32::from_le_bytes(len) as usize;
        if n == 0 || n > self.ends.len() {
            return None;
        }
        let mut digest = [0; 32];
        let mut flags = vec![0; n];
        input.read_exact(&mut digest).ok()?;
        input.read_exact(&mut flags).ok()?;
        self.previous = Some(input);
        if !flags.iter().zip(&self.ends).all(|(&flag, &(_, include))| {
            if include {
                matches!(flag, b'0' | b'1')
            } else {
                flag == b'-'
            }
        }) || checksum(&self.bytes[..self.ends[n - 1].0], &flags) != digest
        {
            return None;
        }
        Some((flags, digest))
    }

    fn write(&mut self, flags: &[u8], digest: [u8; 32]) -> Result<()> {
        if let Some(output) = &mut self.current {
            output.write_all(&u32::try_from(flags.len())?.to_le_bytes())?;
            output.write_all(&digest)?;
            output.write_all(flags)?;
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
        let cached = self.read();
        let mut flags = Vec::with_capacity(self.ends.len());
        let mut start = 0;
        for (i, &(end, include)) in self.ends.iter().enumerate() {
            if include {
                let record = parse_stored_record(&self.bytes[start..end])?;
                let valid =
                    if let Some(flag) = cached.as_ref().and_then(|(previous, _)| previous.get(i)) {
                        #[cfg(test)]
                        {
                            self.hits += 1;
                        }
                        *flag == b'1'
                    } else {
                        validity.valid(&record)?
                    };
                journal.ingest_validated(record, valid);
                flags.push(if valid { b'1' } else { b'0' });
            } else {
                flags.push(b'-');
            }
            start = end;
        }
        if self.current.is_some() {
            let digest = cached
                .filter(|(prev, _)| prev.len() == flags.len())
                .map_or_else(|| checksum(&self.bytes, &flags), |(_, digest)| digest);
            if let Err(err) = self.write(&flags, digest) {
                self.current = None;
                eprintln!("検査結果を書けません: {err:#}");
            }
        }
        self.bytes.clear();
        self.ends.clear();
        Ok(())
    }
}
