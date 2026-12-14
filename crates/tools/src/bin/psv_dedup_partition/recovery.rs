use super::{PSV_SIZE, Phase2Counts, partition_filename};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) const MARKER: &str = ".psv-phase2-v1.json";

pub(super) enum Cleanup {
    Keep,
    Remove,
    Resume(Box<Progress>),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Progress {
    pub partitions: usize,
    pub reference: bool,
    pub seed: Option<u64>,
    pub next: usize,
    pub counts: Phase2Counts,
    pub outputs: Vec<Prefix>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Prefix {
    path: PathBuf,
    hash: Option<[u8; 32]>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Progress {
    pub fn load(input: &Path) -> io::Result<Self> {
        let checkpoint = input.join(MARKER);
        let file = File::open(&checkpoint)?;
        let (state, checksum): (Self, [u8; 32]) = serde_json::from_reader(file.take(1024 * 1024))?;
        let actual: [u8; 32] = Sha256::digest(serde_json::to_vec(&state)?).into();
        if checksum != actual {
            return Err(invalid("Phase 2 の再開記録が破損しています"));
        }
        if state.next == 0
            || state.next > state.partitions
            || state.outputs.is_empty()
            || state.outputs.len() > 2
        {
            return Err(invalid("Phase 2 の再開記録が不正です"));
        }
        Ok(state)
    }

    pub fn save(&self, input: &Path) -> io::Result<()> {
        let mut temp = NamedTempFile::new_in(input)?;
        let checksum: [u8; 32] = Sha256::digest(serde_json::to_vec(self)?).into();
        serde_json::to_writer(&mut temp, &(self, checksum))?;
        temp.as_file().sync_all()?;
        let path = input.join(MARKER);
        if self.next == 1 {
            // 出力が別のディレクトリでも、新しいファイル名を確定してから初回の記録を公開する。
            #[cfg(unix)]
            for output in &self.outputs {
                if output.hash.is_some()
                    && let Some(parent) = output.path.parent()
                {
                    File::open(parent)?.sync_all()?;
                }
            }
            temp.persist_noclobber(path)?;
        } else {
            temp.persist(path)?;
        }
        #[cfg(unix)]
        File::open(input)?.sync_all()?;
        Ok(())
    }
}

// バッファの下でまとめてハッシュする。再開時だけ確定済みの出力を先頭から照合する。
#[derive(Debug)]
pub(super) struct Output {
    file: File,
    path: PathBuf,
    digest: Option<Sha256>,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        if let Some(hash) = &mut self.digest {
            hash.update(&bytes[..n]);
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Output {
    pub fn open(mut file: File, path: &Path, cleanup: &Cleanup, index: usize) -> io::Result<Self> {
        let regular = file.metadata()?.is_file();
        let path = path.canonicalize()?;
        let mut digest = (regular && !matches!(cleanup, Cleanup::Keep)).then(Sha256::new);
        if let Cleanup::Resume(progress) = cleanup {
            let prefix = &progress.outputs[index];
            if prefix.path != path || prefix.hash.is_some() != regular {
                return Err(invalid("再開時の出力先が前回と異なります"));
            }
            if let Some(hash) = &mut digest {
                let records = if index == 0 {
                    progress.counts.unique
                } else {
                    progress.counts.matched
                };
                let len = records
                    .checked_mul(PSV_SIZE as u64)
                    .ok_or_else(|| invalid("出力長の上限を超えました"))?;
                let mut buf = vec![0; 1024 * 1024];
                let mut reader = (&mut file).take(len);
                while reader.limit() > 0 {
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        return Err(invalid("再開に必要な出力が短すぎます"));
                    }
                    hash.update(&buf[..n]);
                }
                if Some(hash.clone().finalize().into()) != prefix.hash {
                    return Err(invalid("再開に必要な出力の SHA-256 が一致しません"));
                }
            }
        }
        Ok(Self { file, path, digest })
    }

    // 両方の出力を確認してから、未確定の末尾だけを取り除く。
    pub fn reset(&mut self) -> io::Result<()> {
        use std::io::Seek;
        if self.file.metadata()?.is_file() {
            let len = self.file.stream_position()?;
            self.file.set_len(len)?;
        }
        Ok(())
    }

    pub fn commit(writer: &mut BufWriter<Self>) -> io::Result<Prefix> {
        writer.flush()?;
        let output = writer.get_ref();
        if output.digest.is_some() {
            output.file.sync_all()?;
        }
        Ok(Prefix {
            path: output.path.clone(),
            hash: output.digest.clone().map(|hash| hash.finalize().into()),
        })
    }
}

// 再開記録の確定直後に中断した場合、直前の 1 組だけ残っていることがある。
pub(super) fn discard(input: &Path, reference: Option<&Path>, index: usize) -> io::Result<()> {
    for dir in std::iter::once(input).chain(reference) {
        match fs::remove_file(dir.join(partition_filename(index))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        // 次の記録に進む時点で、残りうるのは直前の組だけにする。
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

// 最後の組の削除が確定してから再開記録を外す。直前で止まっても再開時は後片付けだけで済む。
pub(super) fn finish(input: &Path) -> io::Result<()> {
    fs::remove_file(input.join(MARKER))?;
    #[cfg(unix)]
    File::open(input)?.sync_all()?;
    Ok(())
}
