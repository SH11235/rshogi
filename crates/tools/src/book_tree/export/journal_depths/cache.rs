use super::{Counts, ValidatedReading, journal};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempPath};

const VERSION: u32 = 1;
// 本体を順に書き出してから件数とチェックサムを確定する。
const FOOTER_BYTES: u64 = 8 + 32;
const BUFFER_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
struct Header {
    version: u32,
    executable: String,
    path: String,
    prefix_len: u64,
    prefix_sha256: [u8; 32],
    tree: bool,
    counts: Counts,
    records: u64,
}

pub(in crate::book_tree::export) struct Cache {
    directory: PathBuf,
    executable: String,
    pending: Vec<(String, TempPath)>,
}

impl Cache {
    pub(in crate::book_tree::export) fn open(directory: PathBuf) -> Result<Self> {
        Ok(Self::new(directory, journal::digest(&std::env::current_exe()?)?))
    }

    pub(super) fn new(directory: PathBuf, executable: String) -> Self {
        Self {
            directory,
            executable,
            pending: Vec::new(),
        }
    }

    pub(super) fn lookup(
        &self,
        path: &Path,
        source: &mut journal::RecordFile,
    ) -> io::Result<Option<Hit>> {
        let Ok((header, body)) = self.read(&path_id(path), source.limit) else {
            return Ok(None);
        };
        let mut prefix = Prefix::default();
        let checked = read_exact_chunks(&mut source.file, header.prefix_len, |bytes| {
            prefix.extend(bytes);
        });
        if checked.is_err() || prefix.sha256() != header.prefix_sha256 {
            source.file.rewind()?;
            return Ok(None);
        }
        Ok(Some(Hit {
            header,
            prefix,
            body,
        }))
    }

    fn read(&self, id: &str, limit: u64) -> Result<(Header, BufReader<io::Take<File>>)> {
        let mut file = File::open(self.directory.join(format!("{id}.cache")))?;
        let len = file.metadata()?.len();
        ensure!(len >= FOOTER_BYTES, "cache footer");
        file.seek(SeekFrom::Start(len - FOOTER_BYTES))?;
        let mut header_len = [0; 8];
        let mut expected_hash = [0; 32];
        file.read_exact(&mut header_len)?;
        file.read_exact(&mut expected_hash)?;
        let header_len = u64::from_le_bytes(header_len);
        ensure!(header_len <= (len - FOOTER_BYTES).min(4096), "cache header length");
        let body_len = len - FOOTER_BYTES - header_len;
        file.seek(SeekFrom::Start(body_len))?;
        let mut header_bytes = vec![0; header_len as usize];
        file.read_exact(&mut header_bytes)?;
        let header: Header = serde_json::from_slice(&header_bytes)?;
        ensure!(
            header.version == VERSION
                && header.executable == self.executable
                && header.path == id
                && header.prefix_len > 0
                && header.prefix_len <= limit,
            "cache identity"
        );

        file.rewind()?;
        let mut hash = Sha256::new();
        let mut records = 0;
        let mut last = None;
        read_exact_chunks(&mut file, body_len, |bytes| {
            hash.update(bytes);
            records += bytes.iter().filter(|&&byte| byte == b'\n').count() as u64;
            last = bytes.last().copied();
        })?;
        hash.update(&header_bytes);
        hash.update(header_len.to_le_bytes());
        ensure!(
            hash.finalize()[..] == expected_hash
                && records == header.records
                && (body_len == 0 || last == Some(b'\n'))
                && (header.tree || body_len == 0),
            "cache integrity"
        );

        file.rewind()?;
        Ok((header, BufReader::new(file.take(body_len))))
    }

    pub(super) fn stage(
        &mut self,
        path: &Path,
        prefix: &Prefix,
        tree: bool,
        counts: Counts,
        writer: StagedBody,
    ) {
        let id = path_id(path);
        let header = Header {
            version: VERSION,
            executable: self.executable.clone(),
            path: id.clone(),
            prefix_len: prefix.len,
            prefix_sha256: prefix.sha256(),
            tree,
            counts,
            records: writer.records,
        };
        if let Ok(temp) = writer.finish(&header) {
            self.pending.push((id, temp));
        }
    }

    #[cfg(test)]
    pub(super) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub(in crate::book_tree::export) fn publish(self, inputs: &[PathBuf]) {
        if self.pending.is_empty() || fs::create_dir_all(&self.directory).is_err() {
            return;
        }
        let Ok(directory) = self.directory.canonicalize() else {
            return;
        };
        let inputs: BTreeSet<_> =
            inputs.iter().filter_map(|path| path.canonicalize().ok()).collect();
        for (id, staged) in self.pending {
            let target = directory.join(format!("{id}.cache"));
            if inputs.contains(&target)
                || target.symlink_metadata().is_ok_and(|meta| !meta.is_file())
            {
                continue;
            }
            let _ = (|| -> Result<()> {
                let mut temp = NamedTempFile::new_in(&directory)?;
                io::copy(&mut File::open(&staged)?, temp.as_file_mut())?;
                temp.persist(target)?;
                Ok(())
            })();
        }
    }
}

fn path_id(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

fn read_exact_chunks(
    reader: &mut impl Read,
    mut len: u64,
    mut visit: impl FnMut(&[u8]),
) -> io::Result<()> {
    let mut buffer = [0; BUFFER_BYTES];
    while len > 0 {
        let n = len.min(BUFFER_BYTES as u64) as usize;
        reader.read_exact(&mut buffer[..n])?;
        visit(&buffer[..n]);
        len -= n as u64;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Prefix {
    pub len: u64,
    hash: Sha256,
}

impl Prefix {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.len += bytes.len() as u64;
        self.hash.update(bytes);
    }

    fn sha256(&self) -> [u8; 32] {
        self.hash.clone().finalize().into()
    }
}

pub(super) struct Hit {
    header: Header,
    pub prefix: Prefix,
    body: BufReader<io::Take<File>>,
}

impl Hit {
    pub fn tree(&self) -> bool {
        self.header.tree
    }

    pub fn counts(&self) -> Counts {
        self.header.counts
    }

    pub fn replay(
        &mut self,
        writer: &mut Option<StagedBody>,
        visit: &mut impl FnMut(ValidatedReading),
    ) -> Result<()> {
        let mut line = Vec::new();
        while self.body.read_until(b'\n', &mut line)? != 0 {
            visit(serde_json::from_slice(&line)?);
            record_bytes(writer, &line);
            line.clear();
        }
        Ok(())
    }
}

pub(super) struct StagedBody {
    file: BufWriter<NamedTempFile>,
    hash: Sha256,
    records: u64,
    line: Vec<u8>,
}

impl StagedBody {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            file: BufWriter::with_capacity(BUFFER_BYTES, NamedTempFile::new()?),
            hash: Sha256::new(),
            records: 0,
            line: Vec::new(),
        })
    }

    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.hash.update(bytes);
        self.records += 1;
        Ok(())
    }

    fn push(&mut self, record: &ValidatedReading) -> Result<()> {
        let mut line = std::mem::take(&mut self.line);
        serde_json::to_writer(&mut line, record)?;
        line.push(b'\n');
        self.write_record(&line)?;
        line.clear();
        self.line = line;
        Ok(())
    }

    fn finish(mut self, header: &Header) -> Result<TempPath> {
        let bytes = serde_json::to_vec(header)?;
        let len = (bytes.len() as u64).to_le_bytes();
        self.hash.update(&bytes);
        self.hash.update(len);
        self.file.write_all(&bytes)?;
        self.file.write_all(&len)?;
        self.file.write_all(&self.hash.finalize())?;
        self.file.flush()?;
        Ok(self.file.into_inner()?.into_temp_path())
    }
}

pub(super) fn record(writer: &mut Option<StagedBody>, reading: &ValidatedReading) {
    if let Some(body) = writer
        && body.push(reading).is_err()
    {
        *writer = None;
    }
}

fn record_bytes(writer: &mut Option<StagedBody>, bytes: &[u8]) {
    if let Some(body) = writer
        && body.write_record(bytes).is_err()
    {
        *writer = None;
    }
}
