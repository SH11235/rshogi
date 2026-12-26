//! `.db` の行の解釈。

use std::io::BufRead;

use super::{Entry, Row};
use crate::error::{Error, Result};
use crate::key::{Board, BookMove, is_canonical_sfen};

/// `.db` の 1 行。
pub(crate) enum Line<'a> {
    /// 空行とコメント。
    Skip,
    /// 局面の行。中身は手数を含む SFEN。
    Sfen(&'a [u8]),
    /// 手の行。
    Row(&'a [u8]),
}

/// `sfen` 行の長さの上限。後ろの空白と改行も含む。正しい行は 200 byte に届かない。
///
/// ファイルのどこにあっても読めるよう、塊を読むときは次の塊の頭もこの長さまで読む。
pub(crate) const MAX_SFEN_LINE: usize = 512;

/// `sfen` 行 `line` が上限に収まるか。行末の改行は含めずに渡す。
pub(crate) fn check_sfen_line(line: &[u8]) -> Result<()> {
    if line.len() < MAX_SFEN_LINE {
        return Ok(());
    }
    let shown = String::from_utf8_lossy(&line[..200]);
    Err(Error::Format(format!("sfen 行が長すぎます: {}", shown.trim_end())))
}

/// UTF-8 のファイルの先頭に付くことがある目印。
pub(crate) const BOM: &[u8] = b"\xef\xbb\xbf";

/// 1 行を見分ける。行末の改行は付いていてもよい。
pub(crate) fn classify(line: &[u8]) -> Line<'_> {
    if line.starts_with(b"#") || line.starts_with(b"//") {
        return Line::Skip;
    }
    if let Some(sfen) = line.strip_prefix(b"sfen ") {
        return Line::Sfen(sfen.trim_ascii());
    }
    let row = line.trim_ascii();
    if row.is_empty() {
        Line::Skip
    } else {
        Line::Row(row)
    }
}

/// 最初の改行の位置。
pub(crate) fn find_newline(mut bytes: &[u8]) -> Option<usize> {
    let whole = bytes;
    let n = bytes.skip_until(b'\n').ok()?;
    (n > 0 && whole[n - 1] == b'\n').then(|| n - 1)
}

/// 最初の `sfen` 行の位置。
pub(crate) fn find_sfen(bytes: &[u8]) -> Option<usize> {
    let mut pos = 0;
    loop {
        let rest = &bytes[pos..];
        if let Line::Sfen(_) = classify(rest) {
            return Some(pos);
        }
        pos += find_newline(rest)? + 1;
    }
}

/// 手の行があるか。
pub(crate) fn has_rows(bytes: &[u8]) -> bool {
    bytes.split(|&c| c == b'\n').any(|line| matches!(classify(line), Line::Row(_)))
}

/// SFEN から末尾の手数を除く。
pub(crate) fn strip_ply(sfen: &[u8]) -> &[u8] {
    let digits = sfen.iter().rev().take_while(|c| c.is_ascii_digit()).count();
    match sfen[..sfen.len() - digits].strip_suffix(b" ") {
        Some(head) if digits > 0 => head,
        _ => sfen,
    }
}

/// 手の行の列。
pub(crate) fn columns(row: &[u8]) -> impl Iterator<Item = &[u8]> {
    row.split(u8::is_ascii_whitespace).filter(|column| !column.is_empty())
}

/// 手の行を読む。省いた列は value 0・depth 0・count 1、数字でない列は 0。
pub(crate) fn parse_row(row: &[u8]) -> Row {
    let mut columns = columns(row);
    let mv = columns.next().map_or(BookMove::NONE, BookMove::parse);
    let mut numbers = columns.skip(1).map(parse_number);
    let mut small = || {
        let (negative, digits) = numbers.next().flatten().unwrap_or_default();
        i64::try_from(digits)
            .ok()
            .and_then(|n| i32::try_from(if negative { -n } else { n }).ok())
            .unwrap_or(0)
    };
    let (value, depth) = (small(), small());
    Row {
        mv,
        value,
        depth,
        count: match numbers.next() {
            None => 1,
            Some(Some((false, count))) => count,
            Some(_) => 0,
        },
    }
}

/// 符号 (負なら `true`) と絶対値。
fn parse_number(text: &[u8]) -> Option<(bool, u64)> {
    let (negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let value = digits.iter().try_fold(0u64, |value, digit| {
        let digit = digit.is_ascii_digit().then(|| u64::from(digit - b'0'))?;
        value.checked_mul(10)?.checked_add(digit)
    })?;
    Some((negative, value))
}

/// 局面の行から始まる `bytes` の先頭の 1 局面を `entry` に読み、次の局面の位置と、手数を除いた SFEN を返す。
///
/// 手数だけが違う局面が続くときは 1 つにまとめる。`bytes` がファイルの末尾まで届いていない
/// (`complete` でない) ときは、局面の終わりが分からなければ `None`。
pub(crate) fn parse_entry<'a>(
    bytes: &'a [u8],
    complete: bool,
    with_rows: bool,
    entry: &mut Entry,
) -> Result<Option<(usize, &'a [u8])>> {
    entry.rows.clear();
    let mut head: Option<&[u8]> = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let rest = &bytes[pos..];
        let (line, next) = match find_newline(rest) {
            Some(end) => (&rest[..end], pos + end + 1),
            None if complete => (rest, bytes.len()),
            None => return Ok(None),
        };
        match classify(line) {
            Line::Skip => {}
            Line::Row(row) if with_rows => entry.rows.push(parse_row(row)),
            Line::Row(_) => {}
            Line::Sfen(sfen) => {
                check_sfen_line(line)?;
                match head {
                    None => {
                        let (board, ply) = Board::parse(sfen).ok_or_else(|| bad_sfen(sfen))?;
                        entry.key = board.key()?;
                        entry.ply = ply;
                        head = Some(strip_ply(sfen));
                    }
                    Some(head) if head == strip_ply(sfen) => {}
                    Some(head) => return Ok(Some((pos, head))),
                }
            }
        }
        pos = next;
    }
    Ok(head.filter(|_| complete).map(|head| (bytes.len(), head)))
}

/// 手数を除いた SFEN `key` が、鍵で引ける書き方か。
pub(crate) fn check_canonical(key: &[u8]) -> Result<()> {
    if is_canonical_sfen(key) {
        return Ok(());
    }
    let (board, _) = Board::parse(key).ok_or_else(|| bad_sfen(key))?;
    let key = String::from_utf8_lossy(key);
    Err(Error::NotCanonical(format!("{key} は {} と書きます", board.sfen())))
}

pub(crate) fn bad_sfen(sfen: &[u8]) -> Error {
    let shown = &sfen[..sfen.len().min(200)];
    Error::Format(format!("sfen 行を読めません: {}", String::from_utf8_lossy(shown)))
}
