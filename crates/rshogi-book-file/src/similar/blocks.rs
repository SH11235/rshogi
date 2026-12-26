//! 走査する局面を、塊に分けて読む。

use std::ops::Range;

use super::compact;
use crate::book::lines::{Line, check_sfen_line, classify, find_newline, strip_ply};
use crate::book::{BookFile, Layout, MAX_ENTRY_BYTES, YBB_HEADER_BYTES, YBB_RECORD_BYTES};
use crate::error::{Error, Phase, Progress, Result};
use crate::source::ReadAt;

/// 塊ごとの最初の局面。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(super) struct Edges {
    /// 場所。数え方は [`Slot::span`](crate::book::Slot::span) と同じ。
    places: Vec<u64>,
    /// 並び順の鍵。続けて並べ、`ends` に終わりの位置を持つ。
    keys: Vec<u8>,
    ends: Vec<u32>,
}

impl Edges {
    pub(super) fn len(&self) -> usize {
        self.places.len()
    }

    pub(super) fn push(&mut self, place: u64, key: &[u8]) {
        self.places.push(place);
        self.keys.extend_from_slice(key);
        self.ends.push(self.keys.len() as u32);
    }

    pub(super) fn place(&self, i: usize) -> u64 {
        self.places[i]
    }

    pub(super) fn key(&self, i: usize) -> &[u8] {
        let start = i.checked_sub(1).map_or(0, |i| self.ends[i] as usize);
        &self.keys[start..self.ends[i] as usize]
    }

    pub(super) fn last(&self) -> Option<(u64, &[u8])> {
        let i = self.len().checked_sub(1)?;
        Some((self.place(i), self.key(i)))
    }
}

/// 塊の中の局面の書かれ方。
#[derive(Clone, Copy, Debug)]
pub(super) enum Form<'a> {
    /// `.ybb` の index のまま。`end` は局面数。
    Ybb { end: u64 },
    /// `.db` のまま。`end` はファイルの大きさ。
    Db { end: u64 },
    /// 走査用の小さい索引。`starts` は塊の始まりのバイト位置と、最後の塊の終わり。
    Compact { starts: &'a [u64], sfen: bool },
}

/// 走査する局面の置き場。[`Outline::blocks`] か [`CompactIndex::blocks`](super::CompactIndex::blocks) で作る。
#[derive(Clone, Copy)]
pub struct Blocks<'a> {
    pub(super) source: &'a dyn ReadAt,
    pub(super) edges: &'a Edges,
    pub(super) form: Form<'a>,
}

impl std::fmt::Debug for Blocks<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blocks").field("len", &self.len()).finish_non_exhaustive()
    }
}

impl Blocks<'_> {
    /// 塊の数。
    pub fn len(&self) -> usize {
        self.edges.len()
    }

    /// 局面が無いか。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 塊の全部を合わせたバイト数。
    pub fn bytes(&self) -> u64 {
        (0..self.len()).map(|block| self.block_bytes(block)).sum()
    }

    pub(super) fn is_sfen(&self) -> bool {
        match self.form {
            Form::Ybb { .. } => false,
            Form::Db { .. } => true,
            Form::Compact { sfen, .. } => sfen,
        }
    }

    pub(super) fn block_bytes(&self, block: usize) -> u64 {
        let range = self.range(block..block + 1);
        range.end - range.start
    }

    /// 続いた塊の、ファイルでの範囲。`blocks` は空でないこと。
    pub(super) fn range(&self, blocks: Range<usize>) -> Range<u64> {
        let place = |i: usize, end: u64| {
            if i < self.len() {
                self.edges.place(i)
            } else {
                end
            }
        };
        match self.form {
            Form::Ybb { end } => {
                let offset = |i| YBB_HEADER_BYTES + place(i, end) * YBB_RECORD_BYTES;
                offset(blocks.start)..offset(blocks.end)
            }
            Form::Db { end } => place(blocks.start, end)..place(blocks.end, end),
            Form::Compact { starts, .. } => starts[blocks.start]..starts[blocks.end],
        }
    }

    /// 塊の最初の鍵と、次の塊の最初の鍵。
    pub(super) fn edge_keys(&self, block: usize) -> (&[u8], Option<&[u8]>) {
        let next = block + 1;
        (self.edges.key(block), (next < self.len()).then(|| self.edges.key(next)))
    }

    /// 塊の局面の場所と並び順の鍵を順に渡す。`bytes` は [`Blocks::range`] の中身。
    ///
    /// 定跡を直接読むときは、塊の中と次の塊との間で並んでいなければ [`Error::Unsorted`]。
    pub(super) fn for_each(
        &self,
        block: usize,
        bytes: &[u8],
        mut on_position: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let first = self.edges.place(block);
        let next = self.edge_keys(block).1;
        match self.form {
            Form::Ybb { .. } => {
                let mut last: &[u8] = &[];
                let records = bytes.as_chunks::<{ YBB_RECORD_BYTES as usize }>().0;
                for (record, place) in records.iter().zip(first..) {
                    let key = &record[..32];
                    if key <= last {
                        return Err(Error::Unsorted);
                    }
                    on_position(place, key)?;
                    last = key;
                }
                if next.is_some_and(|next| last >= next) {
                    return Err(Error::Unsorted);
                }
                Ok(())
            }
            Form::Db { .. } => {
                let last = for_each_sfen(bytes, |at, key| on_position(first + at as u64, key))?;
                // 手数だけが違う同じ局面は、塊をまたいで続くことがある。
                if next.is_some_and(|next| last > next) {
                    return Err(Error::Unsorted);
                }
                Ok(())
            }
            Form::Compact { sfen: false, .. } => compact::unpack_keys(bytes, first, on_position),
            Form::Compact { sfen: true, .. } => compact::unpack_sfens(bytes, first, on_position),
        }
    }
}

/// 行の先頭から始まる `.db` の断片にある `sfen` 行ごとに、位置と、手数を除いた SFEN を渡し、最後の SFEN を返す。
/// 手数だけが違う局面が続くときは、最初の 1 つだけを渡す。
pub(super) fn for_each_sfen(
    bytes: &[u8],
    mut on_position: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<&[u8]> {
    let mut last: &[u8] = &[];
    let mut pos = 0;
    while let Some(rest) = bytes.get(pos..).filter(|rest| !rest.is_empty()) {
        let end = find_newline(rest).unwrap_or(rest.len());
        // 大半は手の行なので、まず 1 文字目で除く。
        if rest[0] == b's'
            && let Line::Sfen(sfen) = classify(&rest[..end])
        {
            check_sfen_line(&rest[..end])?;
            let key = strip_ply(sfen);
            if key < last {
                return Err(Error::Unsorted);
            }
            if key != last {
                on_position(pos, key)?;
                last = key;
            }
        }
        pos += end + 1;
    }
    Ok(last)
}

/// 定跡ファイルを直接走査するための、塊の目次。
///
/// 定跡の索引 ([`BookFile::index_step`]) が完成していれば、すぐに作れる。無ければ、塊の先頭の局面を
/// 1 つずつ抜き取って作る。索引を作るより読む量がずっと少ないので、開いた直後の大きな `.db` で先に使える。
/// その代わり、局面の並びの乱れは、走査で読んだ塊の分しか見つからない。
#[derive(Clone, Debug, Default)]
pub struct Outline {
    edges: Edges,
    /// 次に抜き取る所。場所の数え方は `edges` と同じ。
    next: u64,
    end: u64,
    /// 抜き取る間隔。
    stride: u64,
}

/// 索引から作るときの、1 塊の大きさ。小さいほど読む量が減り、読む回数が増える。
const INDEXED_BLOCK_BYTES: u64 = 64 << 10;
/// 抜き取るときの、1 塊の大きさ。塊の数だけ読み取りが要る。
const SAMPLED_BLOCK_BYTES: u64 = 256 << 10;
const SAMPLED_DB_BLOCK_BYTES: u64 = 1 << 20;

impl Outline {
    /// 目次を作り始める。索引が完成していれば、ここで完成する。
    pub fn new<S: ReadAt>(book: &BookFile<S>) -> Self {
        let block_bytes = match (book.is_indexed(), book.layout()) {
            (true, _) => INDEXED_BLOCK_BYTES,
            (false, Layout::Ybb(_)) => SAMPLED_BLOCK_BYTES,
            (false, Layout::Db(_)) => SAMPLED_DB_BLOCK_BYTES,
        };
        Self::with_block_bytes(book, block_bytes)
    }

    /// 1 塊のおおよその大きさを指定して、目次を作り始める。
    ///
    /// 索引から作るときは、索引の塊より小さくはならない。
    pub fn with_block_bytes<S: ReadAt>(book: &BookFile<S>, block_bytes: u64) -> Self {
        let (first, end, unit) = match book.layout() {
            Layout::Ybb(layout) => (0, layout.positions, YBB_RECORD_BYTES),
            Layout::Db(layout) => (layout.entries_start, book.size(), 1),
        };
        let mut outline = Self {
            next: first,
            end,
            stride: (block_bytes.min(MAX_ENTRY_BYTES / 4) / unit).max(1),
            ..Self::default()
        };
        if book.is_indexed() {
            for (place, key) in book.anchors() {
                // 索引の塊の大きさは少しずつ違うので、間隔の 1/8 までの不足は許す。
                let last = outline.edges.last().map(|(place, _)| place);
                if last.is_none_or(|last| place - last >= outline.stride - outline.stride / 8) {
                    outline.edges.push(place, key);
                }
            }
            outline.next = end;
        }
        outline
    }

    /// 塊の先頭を `reads` 回ほど読んで、目次を先へ進める。返した `done` が `total` に届けば完成。
    ///
    /// `book` は、作り始めたときと同じ定跡であること。
    pub fn step<S: ReadAt>(&mut self, book: &BookFile<S>, reads: u32) -> Result<Progress> {
        for _ in 0..reads.max(1) {
            if self.is_ready() {
                break;
            }
            let found = match book.layout() {
                Layout::Ybb(_) => {
                    let mut key = [0; 32];
                    let offset = YBB_HEADER_BYTES + self.next * YBB_RECORD_BYTES;
                    book.source().read_at(offset, &mut key)?;
                    Some((self.next, key.to_vec()))
                }
                Layout::Db(_) => {
                    first_sfen(book.source(), self.next, self.end, self.edges.len() == 0)?
                }
            };
            let Some((place, key)) = found else {
                self.next = self.end;
                break;
            };
            if self.edges.last().is_some_and(|(_, last)| last > key.as_slice()) {
                return Err(Error::Unsorted);
            }
            self.edges.push(place, &key);
            self.next = self.next.max(place).saturating_add(self.stride).min(self.end);
        }
        Ok(Progress {
            phase: Phase::Index,
            done: self.next,
            total: self.end,
        })
    }

    /// 目次が完成しているか。
    pub fn is_ready(&self) -> bool {
        self.next >= self.end
    }

    /// `book` を直接走査する置き場。目次が完成していなければエラー。
    pub fn blocks<'a, S: ReadAt>(&'a self, book: &'a BookFile<S>) -> Result<Blocks<'a>> {
        let (form, end) = match book.layout() {
            Layout::Ybb(layout) => {
                let end = layout.positions;
                (Form::Ybb { end }, end)
            }
            Layout::Db(_) => (Form::Db { end: book.size() }, book.size()),
        };
        if !self.is_ready() || end != self.end {
            return Err(Error::Index("この定跡の目次ができていません".to_string()));
        }
        Ok(Blocks {
            source: book.source(),
            edges: &self.edges,
            form,
        })
    }
}

/// `.db` の `from` 以降で最初に始まる `sfen` 行の位置と、手数を除いた SFEN。
/// `from` が行の先頭と分かっていなければ (`at_line_start` でなければ)、行の途中かもしれないものとして探す。
fn first_sfen(
    source: &impl ReadAt,
    from: u64,
    end: u64,
    at_line_start: bool,
) -> Result<Option<(u64, Vec<u8>)>> {
    // 直前の改行から読めば、`from` がちょうど行の先頭のときも見落とさない。
    let start = from - u64::from(!at_line_start);
    let mut len = 8 << 10;
    loop {
        let complete = len >= end - start;
        let mut bytes = vec![0; len.min(end - start) as usize];
        source.read_at(start, &mut bytes)?;
        let mut pos = if at_line_start {
            0
        } else {
            find_newline(&bytes).map_or(bytes.len(), |newline| newline + 1)
        };
        while pos < bytes.len() {
            let rest = &bytes[pos..];
            let line_end = find_newline(rest);
            if line_end.is_none() && !complete {
                break;
            }
            let line_end = line_end.unwrap_or(rest.len());
            if let Line::Sfen(sfen) = classify(&rest[..line_end]) {
                check_sfen_line(&rest[..line_end])?;
                return Ok(Some((start + pos as u64, strip_ply(sfen).to_vec())));
            }
            pos += line_end + 1;
        }
        if complete {
            return Ok(None);
        }
        len = crate::book::entry_bytes(len * 2)?;
    }
}
