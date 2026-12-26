//! 定跡に足す局面と手。

use std::collections::BTreeMap;
use std::io::Write;

use crate::book::lines::{BOM, check_last_value, find_sfen, has_rows, parse_entry};
use crate::book::{BookFile, DbStyle, Entry, Format, Found, Row, no_position};
use crate::error::{Error, Result};
use crate::key::{Board, BookMove, Key};
use crate::source::ReadAt;
use crate::write::write_entries;

/// 1 局面に足す手。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct LayerEntry {
    /// 手数。
    pub ply: u16,
    /// 手。足した順。駒を動かす手と打つ手は、同じものが 2 つ並ばない。
    pub rows: Vec<Row>,
}

/// 元の定跡に足す分。局面ごとの手を持つ。
///
/// 盤を 180 度回して先後を入れ替えた局面は同じ局面とみなし、先に足した向きにまとめる。ただし、元の定跡が両方の
/// 向きを別々に載せている局面は、足す分も向きごとに分ける。重ねるときも、足したときと同じ元の定跡を使う。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Layer {
    entries: BTreeMap<Key, LayerEntry>,
}

impl Layer {
    /// 空の層。
    pub fn new() -> Self {
        Self::default()
    }

    /// 局面の数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 局面が無いか。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `book` の局面に手を足す。すでに足した局面なら、同じ手は新しい値に替え、無い手は後ろに足す。
    pub fn add<S: ReadAt>(
        &mut self,
        book: &BookFile<S>,
        key: &Key,
        ply: u16,
        rows: &[Row],
    ) -> Result<()> {
        let (key, flipped) = self.locate(book, key)?.unwrap_or((*key, false));
        let entry = self.entries.entry(key).or_insert_with(|| LayerEntry {
            ply,
            rows: Vec::new(),
        });
        for row in rows {
            let mut row = *row;
            if flipped {
                row.mv = row.mv.flipped();
            }
            let mut old = None;
            if row.mv.parts().is_some() {
                old = entry.rows.iter_mut().find(|old| old.mv.is_same(row.mv));
            }
            match old {
                Some(old) => *old = row,
                None => entry.rows.push(row),
            }
        }
        Ok(())
    }

    /// `key` と同じ局面を持つ向きの鍵と、それが反転した向きか。
    fn locate<S: ReadAt>(&self, book: &BookFile<S>, key: &Key) -> Result<Option<(Key, bool)>> {
        if self.entries.contains_key(key) {
            return Ok(Some((*key, false)));
        }
        let flipped = key.flipped()?;
        let is_same = self.entries.contains_key(&flipped)
            && !(book.contains(key)? && book.contains(&flipped)?);
        Ok(is_same.then_some((flipped, true)))
    }

    /// そのままの向きの局面。
    pub fn get(&self, key: &Key) -> Option<&LayerEntry> {
        self.entries.get(key)
    }

    /// 局面を引き、無ければ反転した局面を引く。反転で当たったときの手は、引いた向きに直して返す。
    ///
    /// `book` が両方の向きを別々に載せていれば、反転した局面は引かない。
    pub fn find_either<S: ReadAt>(&self, book: &BookFile<S>, key: &Key) -> Result<Option<Found>> {
        if self.is_empty() {
            return Ok(None);
        }
        let Some((key, flipped)) = self.locate(book, key)? else {
            return Ok(None);
        };
        let LayerEntry { ply, rows } = self.entries[&key].clone();
        let entry = Entry { key, ply, rows };
        let entry = if flipped { entry.flipped()? } else { entry };
        Ok(Some(Found { entry, flipped }))
    }

    /// 全局面を鍵の順に返す。
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&Key, &LayerEntry)> {
        self.entries.iter()
    }

    /// `.db` の形で書く。
    pub fn write_db<W: Write>(&self, out: W) -> Result<W> {
        let mut entries: Vec<Entry> = self
            .iter()
            .map(|(key, entry)| Entry {
                key: *key,
                ply: entry.ply,
                rows: entry.rows.clone(),
            })
            .collect();
        let style = DbStyle {
            crlf: false,
            count: true,
        };
        write_entries(out, Format::Db(style), &mut entries)
    }
}

/// 足す定跡の `.db` を全部読み、局面をファイルの順に返す。局面が並んでいなくてもよい。
///
/// 向きも、同じ局面が何度も出るのもそのまま返す。1 つにまとめるのは [`Layer::add`]。
pub fn read_db<S: ReadAt>(source: &S) -> Result<Vec<Entry>> {
    let len = usize::try_from(source.size())
        .map_err(|_| Error::TooLarge("足す定跡がメモリに収まりません".to_string()))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len)?;
    bytes.resize(len, 0);
    source.read_at(0, &mut bytes)?;
    if bytes.starts_with(crate::book::YBB_MAGIC) {
        return Err(Error::Format("足す定跡は .db だけを読めます".to_string()));
    }
    let bytes = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    let (head, mut rest) = bytes.split_at(find_sfen(bytes).unwrap_or(bytes.len()));
    if has_rows(head) {
        return Err(no_position());
    }
    check_last_value(rest)?;
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    while let Some((end, _)) = parse_entry(rest, true, true, &mut entry)? {
        entries.push(std::mem::take(&mut entry));
        rest = &rest[end..];
    }
    Ok(entries)
}

/// 元の定跡に、足した分を重ねて引く。
///
/// 値は伝え直さない。定跡の中へ進む手を足したときの値は、[`Overlay::with_values`] を使わなければ、足した
/// 時点のもののままになる。足した手の深さと回数はそのまま見せる。`.ybb` や回数の列が無い `.db` に書き出すと、
/// その形式に入らない分は落ちる。
#[derive(Debug)]
pub struct Overlay<'a, S> {
    pub(crate) book: &'a BookFile<S>,
    pub(crate) layer: &'a Layer,
    pub(crate) merge_flipped: bool,
    values: Option<&'a BTreeMap<Key, Vec<i32>>>,
}

impl<'a, S: ReadAt> Overlay<'a, S> {
    /// `draw` は千日手の評価値。0 でなければ向きで値が変わるので、手の行き先が反転した向きでしか
    /// 載っていないときは定跡の外とみなす。
    pub fn new(book: &'a BookFile<S>, layer: &'a Layer, draw: i32) -> Self {
        Self {
            book,
            layer,
            merge_flipped: draw == 0,
            values: None,
        }
    }

    /// 同じ足した分を伝え直した値 ([`Preview::values`](crate::merge::Preview::values)) も重ねる。
    pub fn with_values(self, values: &'a BTreeMap<Key, Vec<i32>>) -> Self {
        Self {
            values: Some(values),
            ..self
        }
    }

    /// 局面を引き、無ければ反転した局面を引く。手は引いた向きで返す。
    ///
    /// [`Found::flipped`] は、元の定跡に反転した向きで載っているか。元の定跡に無ければ、足した分での向き。
    pub fn find_either(&self, key: &Key) -> Result<Option<Found>> {
        let in_book = self.book.find_either(key)?;
        let is_added = in_book.is_none();
        let found = match in_book {
            Some(found) => found,
            None => match self.layer.find_either(self.book, key)? {
                Some(found) => found,
                None => return Ok(None),
            },
        };
        if self.layer.is_empty() {
            return Ok(Some(found));
        }
        let flipped = found.flipped;
        // 行き先が反転でしか載っていないかは、元の定跡に書かれた向きで見る。
        let mut entry = found.recorded()?;
        if is_added {
            self.revalue(&mut entry)?;
        } else {
            self.add_rows(&mut entry)?;
        }
        let entry = if flipped { entry.flipped()? } else { entry };
        Ok(Some(Found { entry, flipped }))
    }

    /// 元の定跡に書かれた向きの局面に、足した手と伝え直した値を重ねる。
    pub(crate) fn add_rows(&self, entry: &mut Entry) -> Result<()> {
        if let Some(added) = self.layer.find_either(self.book, &entry.key)? {
            self.merge_rows(entry, &added.entry.rows)?;
        }
        self.revalue(entry)
    }

    /// 元の定跡の局面に、足す行 `added` を重ねる。
    ///
    /// 同じ手があれば、行き先が定跡の外のときだけ値と深さを替える。行き先が定跡の中なら、値は行き先の局面から
    /// 決まるので替えない。無い手は後ろに足す。反則の手と投了などは、同じものがあれば元の行を残す。
    pub(crate) fn merge_rows(&self, entry: &mut Entry, added: &[Row]) -> Result<()> {
        let board = entry.key.board()?;
        let position = board.position()?;
        for new in added {
            if !entry.rows.iter().any(|old| old.mv.is_same(new.mv)) {
                entry.rows.push(*new);
            } else if new.mv.legal(&position).is_some() && !self.is_inside(&board, new.mv)? {
                // 手数だけが違う局面を 1 つにまとめると、同じ手が何行もあることがある。
                for old in entry.rows.iter_mut().filter(|old| old.mv.is_same(new.mv)) {
                    // 0 と書かれた値は、値の無い手を重ねても替わらない。
                    old.scored = new.scored || old.scored && old.value == new.value;
                    old.value = new.value;
                    old.depth = new.depth;
                }
            }
        }
        Ok(())
    }

    /// 足した手まで揃った、書かれた向きの局面に、伝え直した値を重ねる。
    ///
    /// 値の無い手には、値が 0 から変わったか、行き先が定跡の中なら、値が付く。
    pub(crate) fn revalue(&self, entry: &mut Entry) -> Result<()> {
        let Some(values) = self.values.and_then(|values| values.get(&entry.key)) else {
            return Ok(());
        };
        for (row, &value) in entry.rows.iter_mut().zip(values) {
            row.scored |= row.value != value;
            row.value = value;
        }
        if entry.rows.iter().all(|row| row.scored) {
            return Ok(());
        }
        let board = entry.key.board()?;
        let position = board.position()?;
        for row in entry.rows.iter_mut().filter(|row| !row.scored) {
            row.scored = row.mv.legal(&position).is_some() && self.is_inside(&board, row.mv)?;
        }
        Ok(())
    }

    /// 局面が元の定跡か足した分にあるか。
    pub fn contains_either(&self, key: &Key) -> Result<bool> {
        Ok(self.contains(key)? || self.contains(&key.flipped()?)?)
    }

    fn contains(&self, key: &Key) -> Result<bool> {
        // 元の定跡に反転した向きで載っている局面には、足した手もその向きで入る。
        let is_added = self.layer.get(key).is_some();
        Ok(self.book.contains(key)? || is_added && !self.book.contains(&key.flipped()?)?)
    }

    /// `board` で `mv` を指した局面が定跡の中か。
    pub fn is_inside(&self, board: &Board, mv: BookMove) -> Result<bool> {
        let Some(child) = board.play(mv) else {
            return Ok(false);
        };
        let child = child.key()?;
        if self.merge_flipped {
            self.contains_either(&child)
        } else {
            self.contains(&child)
        }
    }
}
