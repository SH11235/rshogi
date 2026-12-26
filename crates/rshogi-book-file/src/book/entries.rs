//! 全局面の順読み。

use std::ops::Range;

use super::lines::{check_canonical, parse_entry};
use super::{
    BookFile, Entry, Layout, YBB_HEADER_BYTES, YBB_RECORD_BYTES, YbbLayout, YbbRecord,
    longer_entry, parse_ybb_rows,
};
use crate::error::{Error, Result};
use crate::source::ReadAt;

/// 順読みで 1 回に読む大きさ。続けて読む間は、小さいほうから倍にしていく。
const MIN_CHUNK_BYTES: u64 = 64 << 10;
const MAX_CHUNK_BYTES: u64 = 4 << 20;

/// 順に読むための先読み。
#[derive(Debug, Default)]
struct Window {
    start: u64,
    bytes: Vec<u8>,
    /// 最後に読んだ大きさの目安。
    chunk: u64,
}

impl Window {
    /// `offset` から `need` バイト以上を用意し、読めている分を全部、`bytes` の範囲で返す。
    /// `end` より先は読まないので、そこで足りなければ短くなる。
    fn fill(
        &mut self,
        source: &impl ReadAt,
        offset: u64,
        need: u64,
        end: u64,
    ) -> Result<Range<usize>> {
        let read_to = self.start.saturating_add(self.bytes.len() as u64);
        let enough = read_to >= end.min(offset.saturating_add(need));
        let follows = (self.start..=read_to).contains(&offset);
        if !follows || !enough {
            // 少しだけ読むときや、手が index の順に並んでいない `.ybb` で、使わない分を読まない。
            let grown = if follows { self.chunk * 2 } else { 0 };
            self.chunk = grown.clamp(MIN_CHUNK_BYTES, MAX_CHUNK_BYTES);
            let len = need.max(self.chunk).min(end.saturating_sub(offset));
            // 読み取りに失敗したとき、残った中身を別の位置のものと取り違えない。
            self.start = u64::MAX;
            self.bytes.resize(len as usize, 0);
            source.read_at(offset, &mut self.bytes)?;
            self.start = offset;
        }
        Ok((offset - self.start) as usize..self.bytes.len())
    }
}

/// 局面を順に読む。[`BookFile::entries`] などで作る。
///
/// [`Iterator`] としても使えるが、たくさん読むときは [`Entries::read`] で領域を使い回すほうが速い。
/// 鍵が昇順でなければ [`Error::Unsorted`]、`sfen` 行の書き方が違えば [`Error::NotCanonical`] になる。
#[derive(Debug)]
pub struct Entries<'a, S> {
    book: &'a BookFile<S>,
    with_rows: bool,
    /// 次の局面の場所。
    next: u64,
    /// `next` が `sfen` 行の先頭とは限らないか。
    unaligned: bool,
    failed: bool,
    /// `.db` の全体か、`.ybb` の index。
    main: Window,
    /// `.ybb` の手。
    rows: Window,
    raw: Range<usize>,
    /// 最後に読んだ局面の、並び順の鍵。
    last: Vec<u8>,
    /// ここまでに読んだ手の数。
    row_count: u64,
    span: Range<u64>,
}

impl<'a, S: ReadAt> Entries<'a, S> {
    pub(super) fn new(book: &'a BookFile<S>, start: u64, with_rows: bool) -> Self {
        let (next, unaligned) = match book.layout {
            Layout::Ybb(_) => (start, false),
            Layout::Db(layout) => (start.max(layout.entries_start), start > layout.entries_start),
        };
        Self {
            book,
            with_rows,
            next,
            unaligned,
            failed: false,
            main: Window::default(),
            rows: Window::default(),
            raw: 0..0,
            last: Vec::new(),
            row_count: 0,
            span: next..next,
        }
    }

    /// 次の局面を `entry` に読む。もう無ければ `false`。
    pub fn read(&mut self, entry: &mut Entry) -> Result<bool> {
        match self.book.layout {
            Layout::Ybb(layout) => self.read_ybb(layout, entry),
            Layout::Db(_) => self.read_db(entry),
        }
    }

    /// 最後に読んだ局面の場所。数え方は [`Slot::span`](super::Slot::span) と同じ。
    pub fn span(&self) -> Range<u64> {
        self.span.clone()
    }

    /// 最後に読んだ局面の、ファイルのままのバイト列。
    ///
    /// `.db` では [`Entries::span`] の範囲 (`sfen` 行と手の行、続くコメント)、`.ybb` では手の並び。
    /// `.ybb` の手を読んでいなければ空。
    pub fn raw(&self) -> &[u8] {
        let window = match self.book.layout {
            Layout::Ybb(_) => &self.rows,
            Layout::Db(_) => &self.main,
        };
        window.bytes.get(self.raw.clone()).unwrap_or_default()
    }

    fn read_ybb(&mut self, layout: YbbLayout, entry: &mut Entry) -> Result<bool> {
        if self.next >= layout.positions {
            return Ok(false);
        }
        let source = &self.book.source;
        let offset = YBB_HEADER_BYTES + self.next * YBB_RECORD_BYTES;
        let range = self.main.fill(source, offset, YBB_RECORD_BYTES, layout.rows_start)?;
        let Some(record) = self.main.bytes[range].first_chunk() else {
            return Err(Error::Truncated("index".to_string()));
        };
        let record = YbbRecord::parse(record);
        entry.key = record.key;
        entry.ply = record.ply;
        entry.rows.clear();
        if self.with_rows {
            let rows = self.book.rows_range(layout, &record)?;
            let row_count = self.row_count + u64::from(record.count);
            self.book.check_row_total(layout, row_count)?;
            let len = rows.end - rows.start;
            self.raw = 0..0;
            // 手の無い局面の位置は、どこを指していてもよい。
            if len > 0 {
                let filled = self.rows.fill(source, rows.start, len, self.book.size)?;
                self.raw = filled.start..filled.start + len as usize;
            }
            parse_ybb_rows(&self.rows.bytes[self.raw.clone()], layout.row_bytes, &mut entry.rows);
            self.row_count = row_count;
        }
        advance_key(&mut self.last, record.key.as_bytes())?;
        self.span = self.next..self.next + 1;
        self.next += 1;
        Ok(true)
    }

    fn read_db(&mut self, entry: &mut Entry) -> Result<bool> {
        let size = self.book.size;
        if self.unaligned {
            self.next = self.book.next_sfen(self.next)?;
            self.unaligned = false;
        }
        if self.next >= size {
            return Ok(false);
        }
        let mut need = 1;
        loop {
            let range = self.main.fill(&self.book.source, self.next, need, size)?;
            let bytes = &self.main.bytes[range.clone()];
            let len = bytes.len() as u64;
            let complete = self.next + len == size;
            if let Some((end, key)) = parse_entry(bytes, complete, self.with_rows, entry)? {
                advance_key(&mut self.last, key)?;
                // 索引を作り終えていれば、そのときに全部確かめてある。
                if !self.book.is_indexed() {
                    check_canonical(key)?;
                }
                self.raw = range.start..range.start + end;
                self.span = self.next..self.next + end as u64;
                self.next = self.span.end;
                return Ok(true);
            }
            if complete {
                return Ok(false);
            }
            need = longer_entry(len)?;
        }
    }
}

impl<S: ReadAt> Iterator for Entries<'_, S> {
    type Item = Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let mut entry = Entry::default();
        match self.read(&mut entry) {
            Ok(more) => more.then_some(Ok(entry)),
            Err(error) => {
                self.failed = true;
                Some(Err(error))
            }
        }
    }
}

fn advance_key(last: &mut Vec<u8>, key: &[u8]) -> Result<()> {
    if !last.is_empty() && last.as_slice() >= key {
        return Err(Error::Unsorted);
    }
    last.clear();
    last.extend_from_slice(key);
    Ok(())
}
