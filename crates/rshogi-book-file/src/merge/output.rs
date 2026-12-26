use super::*;
use crate::book::lines::BOM;
use crate::book::{Layout, WrittenEntries};
use crate::write::{YbbWriter, patch_db_fields, patch_db_head, push_db_entry};

fn header(
    source: &impl ReadAt,
    end: u64,
    positions: u64,
    out: &mut impl Write,
    obs: &mut Observer<'_>,
) -> Result<bool> {
    let mut at = 0;
    let mut buf = Vec::new();
    let mut patched = Vec::new();
    let mut newline = true;
    while at < end {
        let chunk = (end - at).min(65536) as usize;
        let start = buf.len();
        buf.resize(start + chunk, 0);
        source.read_at(at, &mut buf[start..])?;
        at += chunk as u64;
        report(obs, Phase::Write, 0, 0)?;
        let split = if at == end {
            buf.len()
        } else {
            buf.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1)
        };
        if split == 0 {
            if buf.len() > 1 << 20 {
                return Err(Error::TooLarge("ヘッダーの行が長すぎます".into()));
            }
            continue;
        }
        patched.clear();
        patch_db_head(&mut patched, &buf[..split], positions);
        newline = patched.ends_with(b"\n") || patched == BOM;
        out.write_all(&patched)?;
        buf.drain(..split);
    }
    Ok(newline)
}

pub(super) fn write<S: ReadAt>(
    book: &BookFile<S>,
    edits: &Edits,
    plan: &Plan,
    draw: i32,
    out: &mut impl Write,
    summary: &mut Summary,
    obs: &mut Observer<'_>,
) -> Result<()> {
    report(obs, Phase::Write, 0, 0)?;
    let mut buf = Vec::new();
    let mut newline = true;
    let (mut binary, mut text) = match book.format() {
        Format::Db(_) => {
            let Layout::Db(layout) = book.layout() else {
                return Err(inconsistent());
            };
            newline = header(book.source(), layout.entries_start, summary.positions, out, obs)?;
            (None, Some(out))
        }
        Format::Ybb { depth } => {
            let mut writer = YbbWriter::new(out, summary.positions, depth)?;
            let pass = Pass {
                phase: Phase::Write,
                before: 0,
                total: 2 * summary.positions,
            };
            edits.scan(book, pass, obs, |_, e, _, _| {
                writer.record(&e.key, e.ply, e.rows.len() as u64)
            })?;
            (Some(writer), None)
        }
    };
    let mut pos = Position::new();
    let mut links = Links::default();
    let mut rows = Vec::new();
    let mut last = None;
    let mut written = (0, 0);
    let mut entries = WrittenEntries::default();
    let before = if binary.is_some() {
        summary.positions
    } else {
        0
    };
    let pass = Pass {
        phase: Phase::Write,
        before,
        total: before + summary.positions,
    };
    edits.scan(book, pass, obs, |v, e, old, raw| {
        let key = book.format().sort_key(&e.key)?;
        if last.as_ref().is_some_and(|prev| prev >= &key) {
            return Err(Error::Unsorted);
        }
        last = Some(key);
        let (updated, tops) = match plan {
            Plan::Original => (Some(&e.rows), None),
            Plan::Full(p) => {
                p.links(e, v, written.1, &mut links)?;
                let before = old.map(|old| old.rows.as_slice());
                links.apply(e, before, &p.solution, v, draw, &mut rows)?;
                let legal = |i: usize, _: &Row| links.legal(i);
                let top = |rows| best_rows(e.key, rows, draw, legal);
                (Some(&rows), old.map(|old| (top(&old.rows), top(&rows))))
            }
            Plan::Partial(p) => {
                // 解き直さない局面はここまで鍵を開いていないので、壊れた局面を写さないよう確かめる。
                let board = e.key.board()?;
                let new = p.rows.get(&e.key);
                let tops = if let (Some(old), Some(new)) = (old, new) {
                    board.set_position(&mut pos)?;
                    let legal = |_: usize, r: &Row| r.mv.legal(&pos).is_some();
                    let top = |rows| best_rows(e.key, rows, draw, legal);
                    Some((top(&old.rows), top(new)))
                } else {
                    None
                };
                // 範囲外は伝播済みの行をそのまま残す。
                (new.or_else(|| old.map(|e| &e.rows)), tops)
            }
        };
        if let Some((before, after)) = tops {
            summary.changed_values += u64::from(before.0 != after.0);
            summary.changed_moves += u64::from(before.1 != after.1);
        }
        let data = updated.unwrap_or(&e.rows);
        if binary.is_some()
            && let Some(row) = data.iter().find(|r| i16::try_from(r.value).is_err())
        {
            let (sfen, usi) = (e.key.sfen()?, row.mv.usi());
            return Err(Error::OutOfRange(format!("{sfen} {usi} の値が .ybb に入りません")));
        }
        if data.len() != e.rows.len() {
            return Err(inconsistent());
        }
        written.0 += 1;
        written.1 += data.len() as u64;
        if let Some(writer) = binary.as_mut() {
            return writer.rows(data);
        }
        let Format::Db(style) = book.format() else {
            return Err(inconsistent());
        };
        buf.clear();
        if !newline {
            buf.extend_from_slice(if style.crlf { b"\r\n" } else { b"\n" })
        }
        match old {
            // 本体では同点補正や子の値で数値になった行も、元値側では欠損を区別する。
            _ if matches!(plan, Plan::Original) && data.iter().any(|row| !row.scored) => {
                push_db_entry(&mut buf, &e.key, e.ply, data, style, true)?
            }
            None => push_db_entry(&mut buf, &e.key, e.ply, data, style, false)?,
            Some(old) if *data == old.rows => buf.extend_from_slice(raw),
            Some(old) => {
                let added = data.get(old.rows.len()..).ok_or_else(inconsistent)?;
                patch_db_fields(
                    &mut buf,
                    raw,
                    &mut |i| {
                        let a = &old.rows[i];
                        let b = &data[i];
                        (
                            (a.value != b.value || (b.scored && !a.scored)).then_some(b.value),
                            (a.depth != b.depth).then_some(b.depth),
                        )
                    },
                    added,
                    style,
                );
            }
        }
        entries.check(&buf)?;
        newline = buf.ends_with(b"\n");
        text.as_mut().ok_or_else(inconsistent)?.write_all(&buf)?;
        Ok(())
    })?;
    if let Some(w) = binary {
        w.finish()?;
    }
    if written != (summary.positions, summary.rows) {
        return Err(inconsistent());
    }
    Ok(())
}
