//! 定跡ファイルの読み取り口。

use std::io;

/// 位置を指定して読めるもの。
///
/// ブラウザでは Worker の `File`・OPFS、手元ではファイルやメモリに実装する。1 回の読み取りに大きさに
/// よらない固定費がかかる環境があるので、使う側は小さな読み取りを繰り返さずに塊で読む。
pub trait ReadAt {
    /// 全体のバイト数。
    fn size(&self) -> u64;

    /// `offset` から `buf` の長さちょうどを読む。足りなければ [`io::ErrorKind::UnexpectedEof`]。
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl<T: ReadAt + ?Sized> ReadAt for &T {
    fn size(&self) -> u64 {
        (**self).size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(offset, buf)
    }
}

impl ReadAt for [u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let part = usize::try_from(offset)
            .ok()
            .and_then(|start| self.get(start..start.checked_add(buf.len())?))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(part);
        Ok(())
    }
}

impl ReadAt for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.as_slice().read_at(offset, buf)
    }
}

/// 開いたままのファイル。大きさは開いたときのもので、後から伸びた分は見ない。
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct FileSource {
    file: std::fs::File,
    size: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileSource {
    /// `path` を読み取り用に開く。
    pub fn open<P: AsRef<std::path::Path>>(path: P) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file, size })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ReadAt for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    #[cfg(not(windows))]
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(&self.file, buf, offset)
    }

    #[cfg(windows)]
    fn read_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = std::os::windows::fs::FileExt::seek_read(&self.file, buf, offset)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn slices_and_files_read_the_same_bytes_and_reject_the_end() {
        let bytes: Vec<u8> = (0..=255).collect();
        let path = std::env::temp_dir().join(format!("rshogi_book_file_{}", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let file = FileSource::open(&path).unwrap();
        for source in [&bytes as &dyn ReadAt, &bytes.as_slice(), &file] {
            assert_eq!(source.size(), 256);
            let mut buf = [0u8; 16];
            source.read_at(240, &mut buf).unwrap();
            assert_eq!(buf, bytes[240..]);
            for offset in [241, 256, u64::MAX] {
                let error = source.read_at(offset, &mut buf).unwrap_err();
                if offset != u64::MAX {
                    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
                }
            }
            source.read_at(256, &mut []).unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }
}
