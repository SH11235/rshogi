//! 元データを固定数のバケットでディスクに索引化し、必要な局面の行だけを読む。

use super::master_table::{Row, read_rows};
use super::schema::Schema;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

const MAX_BUCKETS: usize = 1 << 20;

pub(super) struct MasterIndex(DiskIndex);

pub(super) struct DiskIndex {
    file: File,
    heads: Vec<u64>,
}

pub(super) struct HashReader<'a> {
    pub(super) file: File,
    pub(super) hash: Option<&'a mut Sha256>,
}

impl Read for HashReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        if let Some(hash) = &mut self.hash {
            hash.update(&buf[..n]);
        }
        Ok(n)
    }
}

fn bucket(key: &str, count: usize) -> usize {
    key.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % count
}

impl MasterIndex {
    pub(super) fn open(path: &std::path::Path, schema: &Schema) -> Result<Self> {
        let file = File::open(path)?;
        let bytes = file.metadata()?.len();
        Self::from_reader(BufReader::new(file), schema, bytes)
    }

    pub(super) fn open_hashed(path: &std::path::Path, schema: &Schema) -> Result<(Self, String)> {
        let mut hash = Sha256::new();
        let reader = HashReader {
            file: File::open(path)?,
            hash: Some(&mut hash),
        };
        let bytes = reader.file.metadata()?.len();
        let index = Self::from_reader(BufReader::new(reader), schema, bytes)?;
        Ok((index, format!("{:x}", hash.finalize())))
    }

    fn from_reader(reader: impl std::io::BufRead, schema: &Schema, bytes: u64) -> Result<Self> {
        let records = read_rows(reader)?.map(|row| {
            let (_, row) = row?;
            schema.validate_row(&row)?;
            Ok(row.tsv())
        });
        Ok(Self(DiskIndex::build(
            records,
            usize::try_from(bytes / 512).unwrap_or(MAX_BUCKETS),
        )?))
    }

    pub(super) fn rows(&mut self, key: &str) -> Result<Vec<Row>> {
        self.0.records(key)?.iter().map(|line| Row::parse_line(line, 0)).collect()
    }
}

impl DiskIndex {
    /// タブの前を局面キーとするレコードを固定数のバケットに振り分ける。
    pub(super) fn build(
        records: impl Iterator<Item = Result<String>>,
        buckets: usize,
    ) -> Result<Self> {
        let mut heads = vec![0u64; buckets.clamp(1, MAX_BUCKETS).next_power_of_two()];
        let mut file = BufWriter::new(tempfile::tempfile()?);
        file.write_all(&[0])?;
        let mut offset = 1;
        for record in records {
            let record = record?;
            offset += Self::write_record(&mut file, &mut heads, offset, &record)?;
        }
        Ok(Self {
            file: file.into_inner()?,
            heads,
        })
    }

    pub(super) fn insert(&mut self, record: &str) -> Result<()> {
        let offset = self.file.seek(SeekFrom::End(0))?;
        Self::write_record(&mut self.file, &mut self.heads, offset, record)?;
        Ok(())
    }

    fn write_record(
        file: &mut impl Write,
        heads: &mut [u64],
        offset: u64,
        record: &str,
    ) -> Result<u64> {
        let (key, _) = record
            .split_once('\t')
            .ok_or_else(|| anyhow::anyhow!("索引のレコードに区切りがありません"))?;
        let b = bucket(key, heads.len());
        file.write_all(&heads[b].to_le_bytes())?;
        file.write_all(&(record.len() as u64).to_le_bytes())?;
        file.write_all(record.as_bytes())?;
        heads[b] = offset;
        Ok(16 + record.len() as u64)
    }

    pub(super) fn records(&mut self, key: &str) -> Result<Vec<String>> {
        let mut offset = self.heads[bucket(key, self.heads.len())];
        let mut rows = Vec::new();
        while offset != 0 {
            self.file.seek(SeekFrom::Start(offset))?;
            let mut word = [0; 8];
            self.file.read_exact(&mut word)?;
            offset = u64::from_le_bytes(word);
            self.file.read_exact(&mut word)?;
            let len = usize::try_from(u64::from_le_bytes(word))?;
            let mut text = vec![0; len];
            self.file.read_exact(&mut text)?;
            let text = std::str::from_utf8(&text)?.trim_end_matches('\n');
            if text.split('\t').next() == Some(key) {
                rows.push(text.to_owned());
            }
        }
        rows.reverse();
        Ok(rows)
    }
}
