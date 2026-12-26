//! 定跡を先頭から順に書く。
//!
//! 局面の列を書くときは [`write_entries`]、メモリに載らない列には [`DbWriter`]・[`YbbWriter`]。
//!
//! どれも `out` に細かく書くので、ファイルには [`std::io::BufWriter`] を挟んで渡す。

use std::io::Write;

use crate::book::lines::{
    BOM, Line, bad_sfen, check_last_value, classify, find_newline, find_sfen, has_rows, strip_cr,
    without_comment,
};
use crate::book::{
    DbStyle, Entry, Format, Row, WrittenEntries, YBB_HEADER_BYTES, YBB_MAGIC, YBB_RECORD_BYTES,
    no_position,
};
use crate::error::{Error, Result};
use crate::key::{Board, Key};

/// `entries` を `format` の並びに整えて書く。`.db` には `# NOE:` の行を付ける。
pub fn write_entries<W: Write>(out: W, format: Format, entries: &mut [Entry]) -> Result<W> {
    sort_entries(entries, format)?;
    match format {
        Format::Db(style) => {
            let mut writer = DbWriter::new(out, style, Some(entries.len() as u64))?;
            for entry in &*entries {
                writer.entry(&entry.key, entry.ply, &entry.rows)?;
            }
            Ok(writer.finish())
        }
        Format::Ybb { depth } => {
            let mut writer = YbbWriter::new(out, entries.len() as u64, depth)?;
            for entry in &*entries {
                writer.record(&entry.key, entry.ply, entry.rows.len() as u64)?;
            }
            for entry in &*entries {
                writer.rows(&entry.rows)?;
            }
            writer.finish()
        }
    }
}

/// `entries` を `format` のファイルでの順に並べ替える。同じ局面が 2 つあればエラー。
pub fn sort_entries(entries: &mut [Entry], format: Format) -> Result<()> {
    // 並び順の鍵を先に作り、壊れた鍵をここでエラーにする。
    let mut order = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        entry.key.board()?;
        order.push((format.sort_key(&entry.key)?, i));
    }
    order.sort_unstable();
    if order.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::Format("同じ局面が 2 つあります".to_string()));
    }
    let mut sorted: Vec<Entry> =
        order.iter().map(|&(_, i)| std::mem::take(&mut entries[i])).collect();
    entries.swap_with_slice(&mut sorted);
    Ok(())
}

/// 並びの崩れた `.db` の局面を並べ直し、`sfen` 行の書き方を揃える。局面の中のほかの行は元のまま残す。
///
/// 離れて 2 度出た同じ局面は隣り合い、[`BookFile`](crate::book::BookFile) からは 1 つの局面に見える。
pub fn sort_db(bytes: &[u8]) -> Result<Vec<u8>> {
    let bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
    let (head, mut rest) = bytes.split_at(find_sfen(bytes).ok_or_else(no_position)?);
    if has_rows(head) {
        return Err(no_position());
    }
    check_last_value(rest)?;
    // 揃えた SFEN と、手数と、改行から後ろ。
    let mut entries: Vec<(Vec<u8>, &[u8], &[u8])> = Vec::new();
    while !rest.is_empty() {
        let line = &rest[..find_newline(rest).unwrap_or(rest.len())];
        let sfen = line.strip_prefix(b"sfen ").ok_or_else(|| bad_sfen(line))?.trim_ascii();
        let board = match Board::parse(sfen) {
            Some((board, _)) => board,
            None if line.len() == rest.len() => {
                return Err(Error::Truncated("最後の sfen 行を読めません".to_string()));
            }
            None => return Err(bad_sfen(sfen)),
        };
        board.key()?;
        let mut key = Vec::with_capacity(96);
        board.push_sfen(&mut key);
        let lines = &rest[strip_cr(line).len()..];
        let len = match find_newline(lines) {
            Some(end) => find_sfen(&lines[end + 1..]).map_or(lines.len(), |at| end + 1 + at),
            None => lines.len(),
        };
        let ply = sfen.split(u8::is_ascii_whitespace).filter(|field| !field.is_empty()).nth(3);
        entries.push((key, ply.unwrap_or_default(), &lines[..len]));
        rest = &lines[len..];
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let first_line = &bytes[..find_newline(bytes).unwrap_or(0)];
    let newline: &[u8] = if first_line.ends_with(b"\r") {
        b"\r\n"
    } else {
        b"\n"
    };
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len())?;
    out.extend_from_slice(head);
    for (key, ply, lines) in entries {
        out.extend_from_slice(b"sfen ");
        out.extend_from_slice(&key);
        if !ply.is_empty() {
            out.push(b' ');
            out.extend_from_slice(ply);
        }
        out.extend_from_slice(lines);
        if !lines.ends_with(b"\n") {
            out.extend_from_slice(newline);
        }
    }
    Ok(out)
}

/// `.db` を先頭から順に書く。
#[derive(Debug)]
pub struct DbWriter<W> {
    out: W,
    style: DbStyle,
    line: Vec<u8>,
    last: Vec<u8>,
    written: WrittenEntries,
}

impl<W: Write> DbWriter<W> {
    /// 先頭の行を書く。`positions` があれば `# NOE:` の行に書く。
    pub fn new(mut out: W, style: DbStyle, positions: Option<u64>) -> Result<Self> {
        let mut line = b"#YANEURAOU-DB2016 1.00".to_vec();
        push_newline(&mut line, style);
        if let Some(positions) = positions {
            line.extend_from_slice(format!("# NOE:{positions}").as_bytes());
            push_newline(&mut line, style);
        }
        out.write_all(&line)?;
        Ok(Self {
            out,
            style,
            line,
            last: Vec::new(),
            written: WrittenEntries::default(),
        })
    }

    /// 1 局面を書く。手数を除いた SFEN の昇順に渡さなければ [`Error::Unsorted`]。
    pub fn entry(&mut self, key: &Key, ply: u16, rows: &[Row]) -> Result<()> {
        let sort_key = Format::Db(self.style).sort_key(key)?;
        if !self.last.is_empty() && self.last >= sort_key {
            return Err(Error::Unsorted);
        }
        self.last = sort_key;
        self.line.clear();
        push_db_entry(&mut self.line, key, ply, rows, self.style, false)?;
        self.written.check(&self.line)?;
        self.out.write_all(&self.line)?;
        Ok(())
    }

    /// 書き終える。
    pub fn finish(self) -> W {
        self.out
    }
}

/// `.ybb` を先頭から順に書く。全局面の [`YbbWriter::record`] の後に、同じ順で [`YbbWriter::rows`] を呼ぶ。
#[derive(Debug)]
pub struct YbbWriter<W> {
    out: W,
    depth: bool,
    positions: u64,
    recorded: u64,
    /// index に書いた手の数と、まだ書いていない手の数。
    row_count: u64,
    rows_left: u64,
    last: Option<Key>,
    bytes: Vec<u8>,
}

impl<W: Write> YbbWriter<W> {
    /// header を書く。`positions` は、これから書く局面の数。
    pub fn new(mut out: W, positions: u64, depth: bool) -> Result<Self> {
        out.write_all(&ybb_header(positions, depth))?;
        Ok(Self {
            out,
            depth,
            positions,
            recorded: 0,
            row_count: 0,
            rows_left: 0,
            last: None,
            bytes: Vec::new(),
        })
    }

    /// index に 1 局面を書く。鍵の昇順に渡さなければ [`Error::Unsorted`]。鍵が局面として読めるかは確かめない。
    pub fn record(&mut self, key: &Key, ply: u16, rows: u64) -> Result<()> {
        if self.last.is_some_and(|last| last >= *key) {
            return Err(Error::Unsorted);
        }
        if self.recorded == self.positions {
            return Err(Error::Format("header に書いた数より局面が多いです".to_string()));
        }
        let count = ybb_row_count(rows)?;
        let offset = self.row_count * ybb_row_bytes(self.depth);
        self.out.write_all(&ybb_record_bytes(key, offset, ply, count))?;
        self.last = Some(*key);
        self.recorded += 1;
        self.row_count += rows;
        self.rows_left += rows;
        Ok(())
    }

    /// 1 局面の手を書く。`.ybb` に入らない値があれば [`Error::OutOfRange`]。深さは u16 に収まるように切り詰める。
    pub fn rows(&mut self, rows: &[Row]) -> Result<()> {
        if self.recorded != self.positions {
            return Err(Error::Format("header に書いた数より局面が少ないです".to_string()));
        }
        if let Some(row) = rows.iter().find(|row| i16::try_from(row.value).is_err()) {
            let (usi, value) = (row.mv.usi(), row.value);
            return Err(Error::OutOfRange(format!("{usi} の値 {value} が .ybb に入りません")));
        }
        self.rows_left = self
            .rows_left
            .checked_sub(rows.len() as u64)
            .ok_or_else(|| Error::Format("index に書いた数より手が多いです".to_string()))?;
        self.bytes.clear();
        push_ybb_rows(&mut self.bytes, rows, self.depth);
        self.out.write_all(&self.bytes)?;
        Ok(())
    }

    /// 書き終える。局面か手が足りなければエラー。
    pub fn finish(self) -> Result<W> {
        if self.recorded != self.positions || self.rows_left != 0 {
            return Err(Error::Format("局面か手が、先に書いた数より少ないです".to_string()));
        }
        Ok(self.out)
    }
}

/// `.ybb` の header。
fn ybb_header(positions: u64, depth: bool) -> [u8; YBB_HEADER_BYTES as usize] {
    let mut header = [0; YBB_HEADER_BYTES as usize];
    header[..16].copy_from_slice(YBB_MAGIC);
    header[16..24].copy_from_slice(&positions.to_le_bytes());
    header[24] = u8::from(depth);
    header
}

/// `.ybb` の index の 1 件。`offset` は手の領域の先頭からのバイト位置。
fn ybb_record_bytes(
    key: &Key,
    offset: u64,
    ply: u16,
    count: u16,
) -> [u8; YBB_RECORD_BYTES as usize] {
    let mut record = [0; YBB_RECORD_BYTES as usize];
    record[..32].copy_from_slice(key.as_bytes());
    record[32..40].copy_from_slice(&offset.to_le_bytes());
    record[40..42].copy_from_slice(&ply.to_le_bytes());
    record[42..].copy_from_slice(&count.to_le_bytes());
    record
}

/// `.ybb` の 1 手のバイト数。
fn ybb_row_bytes(depth: bool) -> u64 {
    if depth { 6 } else { 4 }
}

/// `.ybb` の index に書く手の数。65,535 を越えればエラー。
fn ybb_row_count(rows: u64) -> Result<u16> {
    u16::try_from(rows).map_err(|_| {
        Error::OutOfRange(format!("1 局面の手が {rows} あり、.ybb の上限は 65,535 です"))
    })
}

/// `.ybb` の手の並びを `out` に足す。値は i16、depth は u16 に収まるように切り詰める。
fn push_ybb_rows(out: &mut Vec<u8>, rows: &[Row], depth: bool) {
    for row in rows {
        let value = row.value.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        out.extend_from_slice(&row.mv.raw().to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
        if depth {
            let depth = row.depth.clamp(0, u16::MAX.into()) as u16;
            out.extend_from_slice(&depth.to_le_bytes());
        }
    }
}

/// `.db` の 1 局面を `out` に足す。
pub(crate) fn push_db_entry(
    out: &mut Vec<u8>,
    key: &Key,
    ply: u16,
    rows: &[Row],
    style: DbStyle,
    preserve_missing: bool,
) -> Result<()> {
    out.extend_from_slice(b"sfen ");
    key.board()?.push_sfen(out);
    write!(out, " {ply}")?;
    push_newline(out, style);
    for row in rows {
        push_db_row(out, row, style, preserve_missing);
    }
    Ok(())
}

/// `.db` の手の 1 行を `out` に足す。応手は `none`。
fn push_db_row(out: &mut Vec<u8>, row: &Row, style: DbStyle, preserve_missing: bool) {
    row.mv.push_usi(out);
    out.extend_from_slice(b" none ");
    if preserve_missing && !row.scored {
        out.extend_from_slice(b"none");
    } else {
        push_number(out, row.value.into());
    }
    out.push(b' ');
    push_number(out, row.depth.into());
    if style.count {
        out.push(b' ');
        push_number(out, row.count.into());
    }
    push_newline(out, style);
}

fn push_newline(out: &mut Vec<u8>, style: DbStyle) {
    if style.crlf {
        out.push(b'\r');
    }
    out.push(b'\n');
}

fn push_number(out: &mut Vec<u8>, number: i128) {
    let mut digits = [0; 40];
    let mut start = digits.len();
    let mut left = number.unsigned_abs();
    loop {
        start -= 1;
        digits[start] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    if number < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&digits[start..]);
}

/// `.db` の 1 局面の行 `raw` ([`Entries::raw`](crate::book::Entries::raw)) を、値と深さだけ差し替えて `out` に足す。
///
/// `fields` は、手の行の番号 ([`Entry::rows`] の添字) から差し替える値と深さを返す。`None` の列と、
/// ほかの列・空白・コメント・改行は、元のバイトのまま。`added` は最後の手の行の後ろに足す。
pub(crate) fn patch_db_fields(
    out: &mut Vec<u8>,
    raw: &[u8],
    fields: &mut dyn FnMut(usize) -> (Option<i32>, Option<i32>),
    added: &[Row],
    style: DbStyle,
) {
    let mut rest = raw;
    let mut index = 0;
    // 足す行を差し込む所。最後の sfen 行か手の行の直後で、後ろにはコメントだけが残る。
    let mut insert_at = out.len();
    while !rest.is_empty() {
        let end = find_newline(rest).map_or(rest.len(), |end| end + 1);
        let (line, tail) = rest.split_at(end);
        match classify(line) {
            Line::Skip => out.extend_from_slice(line),
            Line::Sfen(_) => {
                out.extend_from_slice(line);
                insert_at = out.len();
            }
            Line::Row(_) => {
                match fields(index) {
                    (None, None) => out.extend_from_slice(line),
                    (value, depth) => push_with_value(out, line, value, depth),
                }
                index += 1;
                insert_at = out.len();
            }
        }
        rest = tail;
    }
    if added.is_empty() {
        return;
    }
    let comments = out.split_off(insert_at);
    if out.last().is_some_and(|&c| c != b'\n') {
        push_newline(out, style);
    }
    for row in added {
        push_db_row(out, row, style, false);
    }
    out.extend_from_slice(&comments);
}

fn push_with_value(out: &mut Vec<u8>, line: &[u8], value: Option<i32>, depth: Option<i32>) {
    let mut pos = 0;
    let mut column = 0;
    let text_end = without_comment(line).trim_ascii_end().len();
    while pos < text_end {
        let blank = line[pos..text_end].iter().take_while(|c| c.is_ascii_whitespace()).count();
        out.extend_from_slice(&line[pos..pos + blank]);
        pos += blank;
        let width = line[pos..text_end].iter().take_while(|c| !c.is_ascii_whitespace()).count();
        if let Some(value) = match column {
            2 => value,
            3 => depth,
            _ => None,
        } {
            push_number(out, value.into());
        } else {
            out.extend_from_slice(&line[pos..pos + width]);
        }
        pos += width;
        column += 1;
    }
    if column == 1 {
        out.extend_from_slice(b" none");
    }
    if column < 3 {
        out.push(b' ');
        push_number(out, value.unwrap_or(0).into());
    }
    if column < 4
        && let Some(depth) = depth
    {
        out.push(b' ');
        push_number(out, depth.into());
    }
    out.extend_from_slice(&line[text_end..]);
}

/// `.db` の最初の `sfen` 行より前の部分 `head` を、`# NOE:` の行の局面数を直して `out` に足す。
/// その行が無ければそのまま。
pub(crate) fn patch_db_head(out: &mut Vec<u8>, head: &[u8], positions: u64) {
    let mut rest = head;
    while !rest.is_empty() {
        let end = find_newline(rest).map_or(rest.len(), |end| end + 1);
        let (line, tail) = rest.split_at(end);
        if line.starts_with(b"# NOE:") {
            out.extend_from_slice(b"# NOE:");
            push_number(out, positions.into());
            out.extend_from_slice(&line[line.trim_ascii_end().len()..]);
        } else {
            out.extend_from_slice(line);
        }
        rest = tail;
    }
}
