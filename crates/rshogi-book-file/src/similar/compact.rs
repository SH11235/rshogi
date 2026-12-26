//! 走査専用の小さい索引。
//!
//! 局面を定跡と同じ順に並べ、前の局面と共通の先頭を省く。手は持たない。塊ごとに省略なしから始めるので、
//! 塊だけを読める。先頭から順に書けるように、目次は後ろに置く。
//!
//! ```text
//! MAGIC
//! 塊 …        .ybb から: 1 局面 = 共通の長さ u8, 続き (合わせて 32 バイト)
//!             .db から:  1 局面 = 共通の長さ u8, 続きの長さ u8, 続き, 前の局面との位置の差 LEB128
//! 目次 …      1 塊 = バイト数 u32, 最初の局面の場所 u64, 鍵の長さ u8, 鍵
//! 目次の位置 u64, 塊の数 u64, 局面数 u64, 定跡の大きさ u64, 元の形式 u8 (0 .db, 1 .ybb), MAGIC
//! ```

use std::io::Write;
use std::ops::Range;

use super::blocks::{Blocks, Edges, Form, for_each_sfen};
use super::scan::MAX_SFEN;
use crate::book::{BookFile, Layout, YBB_HEADER_BYTES, YBB_RECORD_BYTES, entry_bytes};
use crate::error::{Error, Phase, Progress, Result};
use crate::source::ReadAt;

const MAGIC: &[u8; 8] = b"RSBKSCN1";
const FOOTER_BYTES: u64 = 41;
/// 目次の 1 件のうち、鍵を除いた分。塊の長さ u32、場所 u64、鍵の長さ u8。
const EDGE_BYTES: usize = 13;
/// 1 塊の局面数。`.ybb` から作ると 1 塊が 25 KB ほどになる。
const BLOCK_POSITIONS: u32 = 1489;
/// 1 塊は 1 度に読むので、大きくなりすぎないようにする。
const MAX_BLOCK_POSITIONS: u32 = 1 << 16;
/// 塊の中の 1 局面の最も短い書き方。`.ybb` の、前の鍵と共通の長さと、違う 1 バイト。
const MIN_RECORD_BYTES: u64 = 2;
/// 元の定跡を 1 回に読む大きさ。
const READ_BYTES: u64 = 4 << 20;
/// 目次を 1 回に読む大きさ。
const DIRECTORY_BYTES: u64 = 1 << 20;
/// 開くときに元の定跡と照合する塊の数。
const OPEN_SAMPLES: usize = 8;

fn broken() -> Error {
    Error::Index("壊れています".to_string())
}

/// 走査用の小さい索引を作る。
///
/// 定跡を先頭から順に読み、`out` に先頭から順に書く。細かく書くので、ファイルには
/// [`std::io::BufWriter`] を挟む。
#[derive(Debug)]
pub struct CompactBuilder<W> {
    out: W,
    written: u64,
    block_positions: u32,
    /// 塊ごとの始まりの位置。
    starts: Vec<u64>,
    edges: Edges,
    /// 書きかけの塊の局面数。
    in_block: u32,
    last_key: Vec<u8>,
    last_place: u64,
    positions: u64,
    /// 次に読む所。`.db` はバイト位置、`.ybb` は局面の番号。
    next: u64,
    complete: bool,
    book_bytes: u64,
    kind: u8,
}

impl<W: Write> CompactBuilder<W> {
    /// 作り始める。
    pub fn new<S: ReadAt>(out: W, book: &BookFile<S>) -> Result<Self> {
        Self::with_block_positions(out, book, BLOCK_POSITIONS)
    }

    /// 1 塊の局面数を指定して作り始める。少ないほど走査で読む量が減り、目次と読む回数が増える。
    /// 65,536 より多くはしない。
    pub fn with_block_positions<S: ReadAt>(
        mut out: W,
        book: &BookFile<S>,
        block_positions: u32,
    ) -> Result<Self> {
        out.write_all(MAGIC)?;
        let next = match book.layout() {
            Layout::Ybb(_) => 0,
            Layout::Db(layout) => layout.entries_start,
        };
        Ok(Self {
            out,
            written: MAGIC.len() as u64,
            block_positions: block_positions.clamp(1, MAX_BLOCK_POSITIONS),
            starts: Vec::new(),
            edges: Edges::default(),
            in_block: 0,
            last_key: Vec::new(),
            last_place: 0,
            positions: 0,
            next,
            complete: false,
            book_bytes: book.size(),
            kind: kind_of(book),
        })
    }

    /// 定跡を `max_bytes` ほど先まで読んで書き出す。返した `done` が `total` に届けば完成。
    ///
    /// 局面が並んでいなければ [`Error::Unsorted`]。エラーになったら、途中まで書いた `out` は捨てる。
    pub fn step<S: ReadAt>(&mut self, book: &BookFile<S>, max_bytes: u64) -> Result<Progress> {
        if book.size() != self.book_bytes || kind_of(book) != self.kind {
            return Err(Error::Format("作り始めたときと違う定跡です".to_string()));
        }
        let mut left = max_bytes.max(1);
        while left > 0 && !self.complete {
            let bytes = left.min(READ_BYTES);
            let read = match book.layout() {
                Layout::Ybb(layout) => self.step_ybb(book, layout.positions, bytes)?,
                Layout::Db(_) => self.step_db(book, bytes)?,
            };
            left = left.saturating_sub(read);
        }
        let (done, total) = match book.layout() {
            Layout::Ybb(layout) => {
                (self.next * YBB_RECORD_BYTES, layout.positions * YBB_RECORD_BYTES)
            }
            Layout::Db(_) => (self.next, book.size()),
        };
        Ok(Progress {
            phase: Phase::Index,
            done,
            total,
        })
    }

    /// 読んだバイト数を返す。
    fn step_ybb<S: ReadAt>(
        &mut self,
        book: &BookFile<S>,
        positions: u64,
        max_bytes: u64,
    ) -> Result<u64> {
        let count = (max_bytes / YBB_RECORD_BYTES).max(1).min(positions - self.next);
        let mut bytes = vec![0; (count * YBB_RECORD_BYTES) as usize];
        book.source()
            .read_at(YBB_HEADER_BYTES + self.next * YBB_RECORD_BYTES, &mut bytes)?;
        let records = bytes.as_chunks::<{ YBB_RECORD_BYTES as usize }>().0;
        for (record, place) in records.iter().zip(self.next..) {
            self.push(place, &record[..32])?;
        }
        self.next += count;
        self.complete = self.next == positions;
        Ok(bytes.len() as u64)
    }

    /// 読んだバイト数を返す。
    fn step_db<S: ReadAt>(&mut self, book: &BookFile<S>, max_bytes: u64) -> Result<u64> {
        let left = book.size() - self.next;
        let mut len = max_bytes.max(4 << 10).min(left);
        let mut bytes = Vec::new();
        // 末尾の、途中で切れた行は次に読む。
        let used = loop {
            bytes.resize(entry_bytes(len)? as usize, 0);
            book.source().read_at(self.next, &mut bytes)?;
            if len == left {
                break bytes.len();
            }
            if let Some(end) = bytes.iter().rposition(|&c| c == b'\n') {
                break end + 1;
            }
            len = (len * 2).min(left);
        };
        let start = self.next;
        for_each_sfen(&bytes[..used], |at, key| self.push(start + at as u64, key))?;
        self.next += used as u64;
        self.complete = self.next == book.size();
        Ok(used as u64)
    }

    fn push(&mut self, place: u64, key: &[u8]) -> Result<()> {
        let is_sfen = self.kind == 0;
        if self.positions > 0 && key <= self.last_key.as_slice() {
            // `.db` では、手数だけが違う局面を 1 つにまとめる。
            return if is_sfen && key == self.last_key {
                Ok(())
            } else {
                Err(Error::Unsorted)
            };
        }
        if key.len() > MAX_SFEN {
            return Err(Error::Format("長すぎる sfen 行があります".to_string()));
        }
        if self.in_block == self.block_positions || self.positions == 0 {
            self.in_block = 0;
            self.starts.push(self.written);
            self.edges.push(place, key);
        }
        let common = if self.in_block == 0 {
            self.last_place = place;
            0
        } else {
            key.iter().zip(&self.last_key).take_while(|(a, b)| a == b).count()
        };
        let mut record = [0; 2 + MAX_SFEN + 10];
        record[0] = common as u8;
        let mut len = 1;
        if is_sfen {
            record[1] = (key.len() - common) as u8;
            len = 2;
        }
        record[len..len + key.len() - common].copy_from_slice(&key[common..]);
        len += key.len() - common;
        if is_sfen {
            let mut gap = place - self.last_place;
            while gap >= 0x80 {
                record[len] = gap as u8 | 0x80;
                gap >>= 7;
                len += 1;
            }
            record[len] = gap as u8;
            len += 1;
        }
        self.out.write_all(&record[..len])?;
        self.written += len as u64;
        self.last_key.truncate(common);
        self.last_key.extend_from_slice(&key[common..]);
        self.last_place = place;
        self.in_block += 1;
        self.positions += 1;
        Ok(())
    }

    /// 目次を書いて終える。最後まで読んでいなければエラー。
    pub fn finish(mut self) -> Result<W> {
        if !self.complete {
            return Err(Error::Index("作り終えていません".to_string()));
        }
        let directory = self.written;
        for block in 0..self.edges.len() {
            let end = self.starts.get(block + 1).copied().unwrap_or(directory);
            let bytes = u32::try_from(end - self.starts[block])
                .map_err(|_| Error::TooLarge("走査用の索引の塊".to_string()))?;
            let key = self.edges.key(block);
            self.out.write_all(&bytes.to_le_bytes())?;
            self.out.write_all(&self.edges.place(block).to_le_bytes())?;
            self.out.write_all(&[key.len() as u8])?;
            self.out.write_all(key)?;
        }
        for number in [
            directory,
            self.edges.len() as u64,
            self.positions,
            self.book_bytes,
        ] {
            self.out.write_all(&number.to_le_bytes())?;
        }
        self.out.write_all(&[self.kind])?;
        self.out.write_all(MAGIC)?;
        Ok(self.out)
    }
}

fn kind_of<S: ReadAt>(book: &BookFile<S>) -> u8 {
    match book.layout() {
        Layout::Db(_) => 0,
        Layout::Ybb(_) => 1,
    }
}

/// 開いた走査用の小さい索引。目次だけをメモリに持つ。
#[derive(Debug)]
pub struct CompactIndex<S> {
    source: S,
    starts: Vec<u64>,
    edges: Edges,
    sfen: bool,
    positions: u64,
}

impl<S: ReadAt> CompactIndex<S> {
    /// [`CompactBuilder`] で書いた索引を開く。
    ///
    /// `book` のものかを、大きさと数か所の抜き取りで確かめる。違えばエラー。
    pub fn open<B: ReadAt>(source: S, book: &BookFile<B>) -> Result<Self> {
        let size = source.size();
        let end = size
            .checked_sub(FOOTER_BYTES)
            .filter(|&end| end >= MAGIC.len() as u64)
            .ok_or_else(broken)?;
        let mut head = [0; MAGIC.len()];
        source.read_at(0, &mut head)?;
        let mut footer = [0; FOOTER_BYTES as usize];
        source.read_at(end, &mut footer)?;
        let Some([kind, magic @ ..]) = footer.last_chunk::<9>() else {
            return Err(broken());
        };
        if &head != MAGIC || magic != MAGIC {
            return Err(broken());
        }
        let numbers = footer.as_chunks::<8>().0;
        let [directory, blocks, positions, book_bytes] =
            std::array::from_fn(|i| u64::from_le_bytes(numbers[i]));
        if (*kind, book_bytes) != (kind_of(book), book.size()) {
            return Err(other_book());
        }
        let mut index = Self {
            source,
            starts: vec![MAGIC.len() as u64],
            edges: Edges::default(),
            sfen: *kind == 0,
            positions,
        };
        index.read_directory(directory..end, blocks)?;
        index.check_samples(book)?;
        Ok(index)
    }

    /// 目次を先頭から少しずつ読む。大きさや数が壊れていても、並びが崩れた所で止まるので、大きなメモリは取らない。
    fn read_directory(&mut self, range: Range<u64>, blocks: u64) -> Result<()> {
        let mut at = range.start;
        let mut bytes = Vec::new();
        while at < range.end {
            let kept = bytes.len();
            let step = (range.end - at).min(DIRECTORY_BYTES);
            bytes.resize(kept + step as usize, 0);
            self.source.read_at(at, &mut bytes[kept..])?;
            at += step;
            let used = bytes.len() - self.push_edges(&bytes).ok_or_else(broken)?.len();
            bytes.drain(..used);
        }
        let whole = bytes.is_empty()
            && self.edges.len() as u64 == blocks
            && self.starts.last() == Some(&range.start)
            && blocks <= self.positions
            && self.positions <= (range.start - MAGIC.len() as u64) / MIN_RECORD_BYTES;
        if whole { Ok(()) } else { Err(broken()) }
    }

    /// 目次の続き `bytes` を読み、途中で切れた最後の 1 件を返す。
    fn push_edges<'a>(&mut self, mut bytes: &'a [u8]) -> Option<&'a [u8]> {
        while let Some((head, rest)) = bytes.split_first_chunk::<EDGE_BYTES>() {
            let [b0, b1, b2, b3, place @ .., key_len] = *head;
            let place = u64::from_le_bytes(place);
            let Some((key, rest)) = rest.split_at_checked(usize::from(key_len)) else {
                break;
            };
            let in_order =
                self.edges.last().is_none_or(|(last, last_key)| last < place && last_key < key);
            if !in_order {
                return None;
            }
            self.edges.push(place, key);
            let start = self.starts.last()?;
            self.starts
                .push(start.checked_add(u64::from(u32::from_le_bytes([b0, b1, b2, b3])))?);
            bytes = rest;
        }
        Some(bytes)
    }

    fn check_samples<B: ReadAt>(&self, book: &BookFile<B>) -> Result<()> {
        if book.positions().is_some_and(|positions| positions != self.positions) {
            return Err(other_book());
        }
        let samples = self.edges.len().min(OPEN_SAMPLES);
        for i in 0..samples {
            let block = i * (self.edges.len() - 1) / (samples - 1).max(1);
            let same = match book.key_at(self.edges.place(block))? {
                Some((key, _)) => book.format().sort_key(&key)? == self.edges.key(block),
                None => false,
            };
            if !same {
                return Err(other_book());
            }
        }
        Ok(())
    }

    /// 局面の数。
    pub fn positions(&self) -> u64 {
        self.positions
    }

    /// この索引を走査する置き場。
    pub fn blocks(&self) -> Blocks<'_> {
        Blocks {
            source: &self.source,
            edges: &self.edges,
            form: Form::Compact {
                starts: &self.starts,
                sfen: self.sfen,
            },
        }
    }
}

fn other_book() -> Error {
    Error::Index("開いている定跡のものではありません".to_string())
}

/// `.ybb` から作った塊をほどく。
pub(super) fn unpack_keys(
    mut bytes: &[u8],
    first: u64,
    mut on_position: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut key = [0; 32];
    let mut place = first;
    while let Some((&common, rest)) = bytes.split_first() {
        let tail = key.get_mut(usize::from(common)..).ok_or_else(broken)?;
        let (suffix, rest) = rest.split_at_checked(tail.len()).ok_or_else(broken)?;
        tail.copy_from_slice(suffix);
        on_position(place, &key)?;
        place += 1;
        bytes = rest;
    }
    Ok(())
}

/// `.db` から作った塊をほどく。
pub(super) fn unpack_sfens(
    mut bytes: &[u8],
    first: u64,
    mut on_position: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut key = Vec::with_capacity(MAX_SFEN);
    let mut place = first;
    while !bytes.is_empty() {
        let Some((&[common, len], rest)) = bytes.split_first_chunk() else {
            return Err(broken());
        };
        let (suffix, rest) = rest.split_at_checked(usize::from(len)).ok_or_else(broken)?;
        if usize::from(common) > key.len() {
            return Err(broken());
        }
        key.truncate(usize::from(common));
        key.extend_from_slice(suffix);
        let digits = rest.iter().take_while(|&&byte| byte & 0x80 != 0).count() + 1;
        let (gap, rest) =
            rest.split_at_checked(digits).filter(|_| digits < 10).ok_or_else(broken)?;
        let gap = gap.iter().rev().fold(0, |gap, &byte| gap << 7 | u64::from(byte & 0x7f));
        place = place.checked_add(gap).ok_or_else(broken)?;
        on_position(place, &key)?;
        bytes = rest;
    }
    Ok(())
}
