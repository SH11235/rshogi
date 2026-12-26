//! 定跡への追加と、千日手を考慮した評価値の伝播。入力は処理が終わるまで変更しない。

use crate::book::{BookFile, Entry, Format, Layout, Row};
use crate::error::{Error, Observer, Phase, Result, report};
use crate::key::{Board, BookMove, Key};
use crate::layer::{Layer, Overlay};
use crate::solve::{self, Graph, LEAF, NO_MOVE, Solution};
use crate::source::ReadAt;
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move};
use std::collections::BTreeMap;
use std::io::Write;

mod estimate;
mod full;
mod hash;
mod output;
mod partial;
mod state;
pub use estimate::{Estimate, Sample, estimate, sample};
pub use partial::{Change, Preview, preview};
pub use state::MergeSession;

/// 伝播の範囲。部分伝播では、元の定跡が同じ draw で伝播済みであること。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// 全局面を解く。
    Full,
    /// 影響する局面だけを解く。limit は解き直す局面数の上限。
    ///
    /// 指し手では現れない局面 (行き所の無い駒がある、相手の玉に王手がかかったまま手番が替わっているなど) は
    /// 親とみなさない。元の定跡がそうした局面を含むなら [`Method::Full`] を使う。
    Partial { limit: usize },
}

/// 数え上げの途中で進み具合を伝える間隔。
const REPORT_INTERVAL: usize = 64;
/// 双方が王手をかけ続ける循環の局面のうち、エラーに入れる数。
const MUTUAL_CHECK_KEYS: usize = 4;

/// 部分伝播と全体の伝播がほぼ同じ時間になる、解き直す局面数の目安。超えたら [`Method::Full`] に替える。
pub fn partial_limit<S: ReadAt>(book: &BookFile<S>) -> usize {
    // .db は数えないと局面数が分からないので、1 局面を 200 byte とみなす。
    let positions = book.positions().unwrap_or(book.size() / 200);
    usize::try_from(positions / 32).unwrap_or(usize::MAX).max(1000)
}

/// 部分伝播が上限に収まらないときは出力を始めない。
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    /// 完了。
    Done(T),
    /// 全体を解くか、上限を増やす必要がある。
    TooWide,
}

/// 書き出した件数。変更数は既存局面だけを数える。
#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    /// 使用した方法。
    pub method: Method,
    /// 出力の局面数。
    pub positions: u64,
    /// 出力の手の数。
    pub rows: u64,
    /// 新しい局面。
    pub added_positions: u64,
    /// 新しい手。
    pub added_rows: u64,
    /// 値の変わった局面。
    pub changed_values: u64,
    /// 最高値の先頭の合法手が変わった局面。
    pub changed_moves: u64,
    /// 解き直した局面。
    pub solved: usize,
    /// 値が書かれていない ([`Row::scored`]) ので、0 として計算した手。定跡の中へ進む手は、値が行き先の局面から
    /// 決まるので数えない。
    ///
    /// 全体の伝播では、出力の全部の手から数える。部分伝播では、解き直した局面の手と、新しく足した手・足して値の
    /// 替わった手だけから数える。伝播済みとみなして解き直さなかった局面に元からある手は、値の無い同じ手を
    /// 足しても数えない。
    pub unscored: u64,
}

/// 単発用。元値は保存しない。繰り返し編集や伝播条件の検証には [MergeSession] を使う。
/// 足した分を重ね、元と同じ形式で順に書く。draw は千日手の評価値。エラー時は出力を破棄すること。
pub fn merge<S: ReadAt>(
    book: &BookFile<S>,
    layer: &Layer,
    draw: i32,
    method: Method,
    mut out: impl Write,
    obs: &mut Observer<'_>,
) -> Result<Outcome<Summary>> {
    MergeSession::new(book).run(layer, draw, method, &mut out, None, obs)
}

impl<S: ReadAt> MergeSession<'_, S> {
    fn run(
        &self,
        layer: &Layer,
        draw: i32,
        method: Method,
        mut out: &mut dyn Write,
        state: Option<&mut dyn Write>,
        obs: &mut Observer<'_>,
    ) -> Result<Outcome<Summary>> {
        let book = self.book;
        validate(draw, obs)?;
        if let Method::Partial { limit } = method
            && layer.len() > limit
        {
            return Ok(Outcome::TooWide);
        }
        let edits =
            Edits::prepare(book, self.original.as_ref(), state.is_some(), layer, draw, obs)?;
        let (plan, counts) = match method {
            Method::Full => {
                let counts = counts(book, obs)?;
                (Plan::Full(full::build(book, &edits, counts, draw, obs)?), counts)
            }
            Method::Partial { limit } => match partial::build(book, &edits, draw, limit, obs)? {
                Outcome::Done(p) => (Plan::Partial(p), counts(book, obs)?),
                Outcome::TooWide => return Ok(Outcome::TooWide),
            },
        };
        let (solved, unscored) = match &plan {
            Plan::Full(p) => (p.solution.value.len(), p.unscored),
            Plan::Partial(p) => (p.solved, p.unscored),
            Plan::Original => (0, 0),
        };
        let mut summary = Summary {
            method,
            positions: counts.0 + edits.new.len() as u64,
            rows: counts.1 + edits.added,
            added_positions: edits.new.len() as u64,
            added_rows: edits.added,
            changed_values: 0,
            changed_moves: 0,
            solved,
            unscored,
        };
        if let Some(state) = state {
            let steps = summary.positions
                * if matches!(book.format(), Format::Ybb { .. }) {
                    2
                } else {
                    1
                };
            let mut before = 0;
            let mut writer = state::DigestWriter::new(out);
            let mut raw = state::DigestWriter::new(state);
            for (part, sink) in [(&plan, &mut writer), (&Plan::Original, &mut raw)] {
                output::write(
                    book,
                    &edits,
                    part,
                    draw,
                    sink,
                    &mut summary,
                    &mut |mut progress| {
                        progress.done += before;
                        progress.total = 2 * steps;
                        obs(progress)
                    },
                )?;
                before += steps;
            }
            raw.finish(draw, writer.digest())?;
        } else {
            output::write(book, &edits, &plan, draw, &mut out, &mut summary, obs)?;
        }
        Ok(Outcome::Done(summary))
    }
}

enum Plan {
    Original,
    Full(full::Full),
    Partial(partial::Partial),
}

fn validate(draw: i32, obs: &mut Observer<'_>) -> Result<()> {
    report(obs, Phase::Read, 0, 0)?;
    Graph::new(0, 0, draw)?;
    Ok(())
}

fn counts<S: ReadAt>(book: &BookFile<S>, obs: &mut Observer<'_>) -> Result<(u64, u64)> {
    if let (Some(n), Some(m)) = (book.positions(), book.rows()) {
        return Ok((n, m));
    }
    let mut n = 0;
    let mut m = 0;
    let mut iter = book.entries();
    let mut e = Entry::default();
    while iter.read(&mut e)? {
        n += 1;
        m += e.rows.len() as u64;
        if n % 4096 == 0 {
            report(obs, Phase::Read, n, book.positions().unwrap_or(0))?
        }
    }
    Ok((n, m))
}

/// 全局面を順に読む 1 回分。
struct Pass {
    phase: Phase,
    /// 同じ段で、前の回までに終えた局面数。
    before: u64,
    /// 同じ段で読む局面数の合計。
    total: u64,
}

struct Edits<'a> {
    original: Option<&'a BookFile<state::Payload<'a>>>,
    entries: BTreeMap<Key, Entry>,
    new: Vec<(u64, Vec<u8>, Key)>,
    added: u64,
}

impl<'a> Edits<'a> {
    fn new<S: ReadAt>(
        book: &BookFile<S>,
        layer: &Layer,
        draw: i32,
        obs: &mut Observer<'_>,
    ) -> Result<Self> {
        Self::prepare(book, None, false, layer, draw, obs)
    }

    fn prepare<S: ReadAt>(
        book: &BookFile<S>,
        source: Option<&'a BookFile<state::Payload<'a>>>,
        save_original: bool,
        layer: &Layer,
        draw: i32,
        obs: &mut Observer<'_>,
    ) -> Result<Self> {
        let mut entries = BTreeMap::new();
        let mut new = Vec::with_capacity(layer.len());
        let (mut added, mut kept) = (0, 0);
        let fit = |rows: &mut [Row]| {
            if matches!(book.format(), Format::Ybb { .. }) {
                for row in rows {
                    // 親の手は符号違いになるので、負の側も i16::MAX の符号違いまでにする。
                    row.value = row.value.clamp((-i16::MAX).into(), i16::MAX.into());
                    row.depth = row.depth.clamp(0, u16::MAX.into())
                }
            }
        };
        for (key, extra) in layer.iter() {
            report(obs, Phase::Read, 0, 0)?;
            if let Some(found) = book.find_either(key)? {
                let original = if found.flipped {
                    found.entry.flipped()?
                } else {
                    found.entry
                };
                let original = match source {
                    Some(raw) => raw.find(&original.key)?.ok_or_else(inconsistent)?,
                    None => original,
                };
                kept += original.rows.len() as u64;
                if let Layout::Ybb(layout) = book.layout() {
                    book.check_row_total(layout, kept)?;
                }
                if entries.insert(original.key, original).is_some() {
                    return Err(Error::Format("別の定跡に足した分は重ねられません".into()));
                }
            } else {
                new.push((book.locate(key)?.span.start, book.format().sort_key(key)?, *key));
                added += extra.rows.len() as u64;
                let mut rows = extra.rows.clone();
                fit(&mut rows);
                entries.insert(
                    *key,
                    Entry {
                        key: *key,
                        ply: extra.ply,
                        rows,
                    },
                );
            }
        }
        let inserted: std::collections::BTreeSet<_> = new.iter().map(|x| x.2).collect();
        new.sort_unstable();
        let overlay = Overlay::new(book, layer, draw);
        for (i, (key, e)) in entries.iter_mut().enumerate() {
            if i % REPORT_INTERVAL == 0 {
                report(obs, Phase::Read, 0, 0)?;
            }
            if !inserted.contains(key) {
                let mut extra = layer.find_either(book, key)?.ok_or_else(inconsistent)?;
                fit(&mut extra.entry.rows);
                let before = e.rows.len();
                overlay.merge_rows(e, &extra.entry.rows, save_original)?;
                added += (e.rows.len() - before) as u64;
            }
        }
        Ok(Self {
            original: source,
            entries,
            new,
            added,
        })
    }

    fn scan<S: ReadAt>(
        &self,
        book: &BookFile<S>,
        pass: Pass,
        obs: &mut Observer<'_>,
        mut visit: impl FnMut(usize, &Entry, Option<&Entry>, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut iter = book.entries();
        let mut e = Entry::default();
        let mut originals = self.original.map(BookFile::entries);
        let mut original = Entry::default();
        let mut pending = self.new.iter().peekable();
        let mut n = 0;
        let mut on_progress =
            |n: usize| report(obs, pass.phase, pass.before + n as u64, pass.total);
        loop {
            let more = iter.read(&mut e)?;
            while let Some((_, _, k)) = pending.next_if(|x| !more || x.0 <= iter.span().start) {
                if n % 1024 == 0 {
                    on_progress(n)?
                }
                visit(n, &self.entries[k], None, &[])?;
                n += 1;
            }
            if !more {
                break;
            }
            if n % 1024 == 0 {
                on_progress(n)?
            }
            let source = if let Some(it) = &mut originals {
                if !it.read(&mut original)?
                    || original.key != e.key
                    || original.rows.len() != e.rows.len()
                {
                    return Err(inconsistent());
                }
                &original
            } else {
                &e
            };
            visit(n, self.entries.get(&e.key).unwrap_or(source), Some(&e), iter.raw())?;
            n += 1;
        }
        on_progress(n)
    }
}

fn inconsistent() -> Error {
    Error::Format("局面・手・伝播値が一致しません".into())
}
fn offset(k: Key, draw: i32) -> i32 {
    if k.turn() == Color::Black {
        draw
    } else {
        -draw
    }
}
fn best(e: &Entry, pos: &Position, draw: i32) -> (i32, Option<BookMove>) {
    best_rows(e.key, &e.rows, draw, |_, r| r.mv.legal(pos).is_some())
}
/// `legal` が真の行のうち、最高値の先頭の値と手。
fn best_rows(
    key: Key,
    rows: &[Row],
    draw: i32,
    legal: impl Fn(usize, &Row) -> bool,
) -> (i32, Option<BookMove>) {
    top_row(rows, legal).map_or((offset(key, draw), None), |i| (rows[i].value, Some(rows[i].mv)))
}
/// `legal` が真の行のうち、最高値の先頭。
fn top_row(rows: &[Row], legal: impl Fn(usize, &Row) -> bool) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, r) in rows.iter().enumerate() {
        if best.is_none_or(|b| r.value > rows[b].value) && legal(i, r) {
            best = Some(i);
        }
    }
    best
}

fn lookup<T>(
    child: &Board,
    draw: i32,
    mut find: impl FnMut(&Key) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let direct = find(&child.key()?)?;
    if draw == 0 && direct.is_none() {
        find(&child.flipped().key()?)
    } else {
        Ok(direct)
    }
}

/// 手の行き先。
#[derive(Clone, Copy)]
enum Link {
    Illegal,
    Leaf(i32),
    Edge(u32, bool),
}

#[derive(Default)]
struct Links(Vec<Link>);
impl Links {
    fn load(
        &mut self,
        e: &Entry,
        board: &Board,
        pos: &mut Position,
        mut resolve: impl FnMut(usize, &Position, &Row, Move) -> Result<Link>,
    ) -> Result<()> {
        board.set_position(pos)?;
        self.0.clear();
        for (i, r) in e.rows.iter().enumerate() {
            self.0.push(match r.mv.legal(pos) {
                Some(mv) => resolve(i, pos, r, mv)?,
                None => Link::Illegal,
            });
        }
        Ok(())
    }
    fn legal(&self, i: usize) -> bool {
        self.0.get(i).is_some_and(|l| !matches!(l, Link::Illegal))
    }
    fn edges(&self) -> impl Iterator<Item = (u32, bool)> + '_ {
        self.0.iter().filter_map(|l| match *l {
            Link::Edge(w, c) => Some((w, c)),
            _ => None,
        })
    }
    /// `old` は元の行。その 1 位の手を、値を保つなら残す手として登録する。
    fn push(&self, g: &mut Graph, key: Key, old: Option<&[Row]>, draw: i32) -> Result<()> {
        let leaf = self
            .0
            .iter()
            .filter_map(|l| match *l {
                Link::Leaf(x) => Some(x),
                _ => None,
            })
            .max();
        let shifted = leaf
            .map(|x| x.checked_sub(offset(key, draw)).ok_or_else(inconsistent))
            .transpose()?;
        g.push(key.turn() == Color::Black, shifted, self.edges())?;
        g.keep(match old.and_then(|old| self.top(old)) {
            Some(i) if matches!(self.0[i], Link::Edge(..)) => {
                self.0[..i].iter().filter(|l| matches!(l, Link::Edge(..))).count() as u32
            }
            Some(_) => LEAF,
            None => NO_MOVE,
        })
    }
    /// 葉のうち、値の書かれていない手の数。
    fn unscored(&self, rows: &[Row]) -> u64 {
        let pairs = self.0.iter().zip(rows);
        pairs.filter(|(l, r)| matches!(l, Link::Leaf(_)) && !r.scored).count() as u64
    }
    /// 元の行のうち 1 位。手を足しても、元の行の番号は変わらない。
    fn top(&self, old: &[Row]) -> Option<usize> {
        top_row(old, |i, _| self.legal(i))
    }
    fn apply(
        &self,
        e: &Entry,
        old: Option<&[Row]>,
        sol: &Solution,
        v: usize,
        draw: i32,
        rows: &mut Vec<Row>,
    ) -> Result<()> {
        let shift = offset(e.key, draw);
        let top = sol.value[v].checked_add(shift).ok_or_else(inconsistent)?;
        let mut edge = 0;
        let mut chosen = false;
        // 同じ値の葉がいくつあっても、解は葉としか言わない。
        let kept = old.and_then(|old| self.top(old));
        let kept = kept.filter(|&i| matches!(self.0[i], Link::Leaf(x) if x == top));
        rows.clone_from(&e.rows);
        for (i, (row, l)) in rows.iter_mut().zip(&self.0).enumerate() {
            let (value, id) = match *l {
                Link::Illegal => continue,
                Link::Leaf(x) => (x, LEAF),
                Link::Edge(w, _) => {
                    edge += 1;
                    row.scored = true;
                    (shift.checked_sub(sol.value[w as usize]).ok_or_else(inconsistent)?, edge - 1)
                }
            };
            if value > top {
                return Err(inconsistent());
            }
            let wanted = id == sol.choice[v] && (id != LEAF || kept.is_none_or(|kept| kept == i));
            row.value = if value == top && !chosen && wanted {
                chosen = true;
                value
            } else if value == top && value > -32000 {
                value - 1
            } else {
                value
            };
        }
        if !chosen && sol.choice[v] != NO_MOVE {
            return Err(inconsistent());
        }
        Ok(())
    }
}
