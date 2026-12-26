//! 塊の先頭の鍵を集めた疎な索引。

use super::lines::{Line, bad_sfen, check_canonical, classify, find_newline, strip_ply};
use super::{
    BookFile, Layout, MAX_ENTRY_BYTES, MAX_SFEN_BYTES, YBB_HEADER_BYTES, YBB_RECORD_BYTES,
    YbbLayout, YbbRecord, entry_bytes,
};
use crate::error::{Error, Result};
use crate::source::ReadAt;

const MAGIC: &[u8; 8] = b"RSBKIDX1";
/// 戻した索引を元のファイルと照合する塊の数。
const LOAD_SAMPLES: usize = 8;
/// `.db` を 1 回に読む量の下限。
const MIN_STEP: u64 = 4 << 10;

/// 作りかけか、完成した索引。
#[derive(Debug, Default)]
pub(super) struct Index {
    /// 塊の先頭の局面の場所。局面の無い塊の分は無い。
    places: Vec<u64>,
    /// 塊の先頭の局面の、並び順の鍵。続けて並べ、`ends` に終わりの位置を持つ。
    keys: Vec<u8>,
    ends: Vec<u32>,
    /// 次に読む所。`.db` はバイト位置、`.ybb` は局面の番号。
    pub(super) next: u64,
    /// 最後に見た局面の鍵。
    last: Vec<u8>,
    pub(super) positions: u64,
    pub(super) rows: u64,
    pub(super) complete: bool,
}

impl Index {
    pub(super) fn len(&self) -> usize {
        self.places.len()
    }

    pub(super) fn anchor(&self, i: usize) -> (u64, &[u8]) {
        let start = i.checked_sub(1).map_or(0, |i| self.ends[i] as usize);
        (self.places[i], &self.keys[start..self.ends[i] as usize])
    }

    /// 鍵が `target` より小さいものの数。
    pub(super) fn count_below(&self, target: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let middle = lo + (hi - lo) / 2;
            if self.anchor(middle).1 < target {
                lo = middle + 1;
            } else {
                hi = middle;
            }
        }
        lo
    }

    fn push(&mut self, place: u64, key: &[u8]) {
        self.places.push(place);
        self.keys.extend_from_slice(key);
        self.ends.push(self.keys.len() as u32);
    }

    /// 次の局面の鍵が並んでいることを確かめて覚える。前と同じ局面なら `false`。
    fn advance_key(&mut self, key: &[u8]) -> Result<bool> {
        if self.positions > 0 {
            match key.cmp(&self.last) {
                std::cmp::Ordering::Less => return Err(Error::Unsorted),
                std::cmp::Ordering::Equal => return Ok(false),
                std::cmp::Ordering::Greater => {}
            }
        }
        self.last.clear();
        self.last.extend_from_slice(key);
        self.positions += 1;
        Ok(true)
    }
}

/// 索引を `max_bytes` ほど先まで作る。
pub(super) fn step<S: ReadAt>(book: &mut BookFile<S>, max_bytes: u64) -> Result<()> {
    if book.index.complete {
        return Ok(());
    }
    let max_bytes = max_bytes.min(MAX_ENTRY_BYTES);
    let mut index = std::mem::take(&mut book.index);
    let result = match book.layout {
        Layout::Ybb(layout) => step_ybb(book, layout, &mut index, max_bytes),
        Layout::Db(layout) => {
            index.next = index.next.max(layout.entries_start);
            step_db(book, &mut index, max_bytes)
        }
    };
    // 中身の誤りで止まった索引は並んでいないことがあるので捨てる。読み取りの失敗なら、続きから作れる。
    if matches!(result, Ok(()) | Err(Error::Io(_))) {
        book.index = index;
    }
    result
}

fn step_ybb<S: ReadAt>(
    book: &BookFile<S>,
    layout: YbbLayout,
    index: &mut Index,
    max_bytes: u64,
) -> Result<()> {
    let first = index.next;
    let count = (max_bytes / YBB_RECORD_BYTES).max(1).min(layout.positions - first);
    let mut bytes = vec![0; (count * YBB_RECORD_BYTES) as usize];
    book.source.read_at(YBB_HEADER_BYTES + first * YBB_RECORD_BYTES, &mut bytes)?;
    for (n, record) in (first..).zip(bytes.as_chunks().0) {
        let record = YbbRecord::parse(record);
        let key = record.key.as_bytes();
        if !index.advance_key(key)? {
            return Err(Error::Unsorted);
        }
        if n % book.group == 0 {
            index.push(n, key);
        }
        book.rows_range(layout, &record)?;
        index.rows += u64::from(record.count);
        book.check_row_total(layout, index.rows)?;
    }
    index.next += count;
    index.complete = index.next == layout.positions;
    Ok(())
}

fn step_db<S: ReadAt>(book: &BookFile<S>, index: &mut Index, max_bytes: u64) -> Result<()> {
    let start = index.next;
    let left = book.size - start;
    let mut len = max_bytes.max(MIN_STEP).min(left);
    let mut bytes = Vec::new();
    // 末尾の、途中で切れた行は次に読む。
    let used = loop {
        bytes.resize(entry_bytes(len)? as usize, 0);
        book.source.read_at(start, &mut bytes)?;
        if len == left {
            break bytes.len();
        }
        if let Some(end) = bytes.iter().rposition(|&c| c == b'\n') {
            break end + 1;
        }
        len = (len * 2).min(left);
    };
    let mut pos = 0;
    while pos < used {
        let rest = &bytes[pos..used];
        let end = find_newline(rest).unwrap_or(rest.len());
        match classify(&rest[..end]) {
            Line::Skip => {}
            Line::Row(_) => index.rows += 1,
            Line::Sfen(sfen) => {
                if sfen.len() > MAX_SFEN_BYTES {
                    return Err(bad_sfen(sfen));
                }
                let key = strip_ply(sfen);
                if index.advance_key(key)? {
                    check_canonical(key)?;
                }
                let place = start + pos as u64;
                let last_block = index.places.last().map(|&place| book.block_of(place));
                if last_block != Some(book.block_of(place)) {
                    index.push(place, key);
                }
            }
        }
        pos += end + 1;
    }
    index.next = start + used as u64;
    index.complete = index.next == book.size;
    Ok(())
}

/// 並びは MAGIC、形式 u8、ファイルの大きさ・塊の大きさ・局面数・手の数・件数 各 u64、
/// 続けて 1 件ごとに 場所 u64・鍵の長さ u16・鍵、最後にここまでの検査値 u64。数はリトルエンディアン。
pub(super) fn save<S>(book: &BookFile<S>) -> Vec<u8> {
    let index = &book.index;
    let mut out = Vec::with_capacity(57 + index.len() * 10 + index.keys.len());
    out.extend_from_slice(MAGIC);
    let (kind, unit) = signature(book);
    out.push(kind);
    for number in [
        book.size,
        unit,
        index.positions,
        index.rows,
        index.len() as u64,
    ] {
        out.extend_from_slice(&number.to_le_bytes());
    }
    for i in 0..index.len() {
        let (place, key) = index.anchor(i);
        out.extend_from_slice(&place.to_le_bytes());
        out.extend_from_slice(&(key.len() as u16).to_le_bytes());
        out.extend_from_slice(key);
    }
    out.extend_from_slice(&checksum(&out).to_le_bytes());
    out
}

/// 局面数のように、ファイルと照合できない所が壊れていても見つけるための検査値 (FNV-1a)。
fn checksum(bytes: &[u8]) -> u64 {
    let mix = |hash: u64, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, mix)
}

fn signature<S>(book: &BookFile<S>) -> (u8, u64) {
    match book.layout {
        Layout::Db(_) => (0, book.block_bytes),
        Layout::Ybb(_) => (1, book.group),
    }
}

pub(super) fn load<S: ReadAt>(book: &BookFile<S>, bytes: &[u8]) -> Result<Index> {
    let broken = || Error::Index("壊れています".to_string());
    let other = || Error::Index("開いているファイルのものではありません".to_string());
    let (bytes, sum) = bytes.split_last_chunk().ok_or_else(broken)?;
    if checksum(bytes) != u64::from_le_bytes(*sum) {
        return Err(broken());
    }
    let mut bytes = bytes.strip_prefix(MAGIC).ok_or_else(broken)?;
    let mut take = |n: usize| {
        let (head, tail) = bytes.split_at_checked(n)?;
        bytes = tail;
        Some(head)
    };
    let kind = take(1).ok_or_else(broken)?[0];
    let mut number = |n: usize| {
        let digits = take(n)?.iter().rev();
        Some(digits.fold(0u64, |value, &digit| value << 8 | u64::from(digit)))
    };
    let size = number(8).ok_or_else(broken)?;
    let unit = number(8).ok_or_else(broken)?;
    if (kind, unit) != signature(book) || size != book.size {
        return Err(other());
    }
    let end = match book.layout {
        Layout::Db(_) => book.size,
        Layout::Ybb(layout) => layout.positions,
    };
    let mut index = Index {
        next: end,
        complete: true,
        ..Index::default()
    };
    index.positions = number(8).ok_or_else(broken)?;
    index.rows = number(8).ok_or_else(broken)?;
    let count = number(8).ok_or_else(broken)?;
    let mut last: Option<u64> = None;
    for _ in 0..count {
        let head = take(10).ok_or_else(broken)?;
        let place = u64::from_le_bytes(std::array::from_fn(|i| head[i]));
        let key = take(usize::from(u16::from_le_bytes([head[8], head[9]]))).ok_or_else(broken)?;
        let block = book.block_of(place);
        let after = index.len() == 0 || index.anchor(index.len() - 1).1 <= key;
        if place >= end || last.is_some_and(|last| last >= block) || !after {
            return Err(broken());
        }
        last = Some(block);
        index.push(place, key);
    }
    if !bytes.is_empty() {
        return Err(broken());
    }
    check_samples(book, &index)?.then_some(index).ok_or_else(other)
}

/// 抜き取った塊の先頭の局面が、ファイルのものと同じか。
fn check_samples<S: ReadAt>(book: &BookFile<S>, index: &Index) -> Result<bool> {
    let positions = match book.layout {
        Layout::Ybb(layout) => layout.positions,
        Layout::Db(_) => index.positions,
    };
    if index.positions != positions || (index.len() == 0) != (positions == 0) {
        return Ok(false);
    }
    let samples = index.len().min(LOAD_SAMPLES);
    for i in 0..samples {
        let i = i * (index.len() - 1) / (samples - 1).max(1);
        let (place, key) = index.anchor(i);
        let block = book.block_of(place);
        let same = match book.layout {
            Layout::Ybb(layout) => {
                place < layout.positions
                    && place % book.group == 0
                    && book.record(layout, place)?.key.as_bytes() == key
            }
            Layout::Db(_) => {
                let page = book.page(block)?;
                page.sfen_from(0)?.is_some_and(|(start, sfen)| {
                    page.offset + start as u64 == place && strip_ply(sfen) == key
                })
            }
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}
