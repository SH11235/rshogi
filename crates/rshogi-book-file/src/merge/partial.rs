use super::*;
use crate::layer::Overlay;
use crate::parents::{Parent, parents_of_all};

/// 伝播後の局面の値。値はファイルと同じ符号。
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    /// 書き出す向きの鍵。
    pub key: Key,
    /// 元の局面の値。新しい局面なら None。
    pub before: Option<i32>,
    /// 新しい局面の値。
    pub after: i32,
}

/// ファイルに書き出さずに使える部分伝播の結果。
#[derive(Debug, PartialEq, Eq)]
pub struct Preview {
    /// 値が変わった局面と新しい局面。
    pub changes: Vec<Change>,
    /// 手を足した局面と、行の値か、値があるか ([`Row::scored`]) が元と違う局面の、全部の行の、値と、値があるか。
    /// 既存の行、足した行の順。
    ///
    /// 元と同じ局面が入ることもあるので、値の変わった局面を知るには [`Self::changes`] を見る。
    ///
    /// 値の書かれていない手は、行き先の局面から値を決めたときだけ、値がある。0 として計算した手は、同じ値の手が
    /// 並んで 1 下がっても、値の無いまま。
    pub values: BTreeMap<Key, Vec<(i32, bool)>>,
    /// 解き直した局面数。
    pub solved: usize,
}

/// 同じ draw で伝播した定跡に足し、解き直す局面が limit を超えれば [Outcome::TooWide] を返す。
pub fn preview<S: ReadAt>(
    book: &BookFile<S>,
    layer: &Layer,
    draw: i32,
    limit: usize,
    obs: &mut Observer<'_>,
) -> Result<Outcome<Preview>> {
    preview_session(&MergeSession::new(book), layer, draw, limit, obs)
}

pub(super) fn preview_session<S: ReadAt>(
    session: &MergeSession<'_, S>,
    layer: &Layer,
    draw: i32,
    limit: usize,
    obs: &mut Observer<'_>,
) -> Result<Outcome<Preview>> {
    let book = session.book;
    validate(draw, obs)?;
    if layer.len() > limit {
        return Ok(Outcome::TooWide);
    }
    let edits = Edits::prepare(
        book,
        session.original.as_ref(),
        session.original.is_some(),
        layer,
        draw,
        obs,
    )?;
    let Outcome::Done(p) = build(book, &edits, draw, limit, obs)? else {
        return Ok(Outcome::TooWide);
    };
    let values = p
        .rows
        .into_iter()
        .map(|(key, rows)| (key, rows.into_iter().map(|r| (r.value, r.scored)).collect()))
        .collect();
    Ok(Outcome::Done(Preview {
        changes: p.changes,
        values,
        solved: p.solved,
    }))
}

pub(super) struct Partial {
    pub solved: usize,
    pub unscored: u64,
    /// 手を足した局面と、値か、値があるかが元と違う局面の行。
    pub rows: BTreeMap<Key, Vec<Row>>,
    changes: Vec<Change>,
}

/// 範囲の外の局面から範囲の中へ進む手。行き先を解く前の値は、親の 1 位より低い。
struct Boundary {
    parent: Key,
    mv: BookMove,
    child: usize,
    /// 親の元の 1 位の値。
    best: i32,
}

/// 範囲の局面。
struct Node {
    entry: Entry,
    /// 元の定跡にある行。新しい局面なら None。
    old: Option<Vec<Row>>,
    links: Links,
    /// 範囲の外の局面へ進む手の、行の番号・行き先・王手か。
    exits: Vec<(u32, Key, bool)>,
}

/// 足した手が 1 位に届かない既存の局面。
struct Edited {
    key: Key,
    rows: Vec<Row>,
    /// 値の無い手のうち、行き先を調べていないものの行の番号。
    unread: Vec<usize>,
    /// 足した手のうち、値が無く、定跡の外へ進むものの数。
    unscored: u64,
}

/// 解き直す範囲。
///
/// 外の局面では、範囲の中へ進む手と足した手がどれも 1 位より低いままなので、元の値が正しい。
#[derive(Default)]
struct Region {
    keys: Vec<Key>,
    ids: BTreeMap<Key, u32>,
    /// 元の値。新しい局面なら None。
    before: Vec<Option<i32>>,
    nodes: Vec<Node>,
    boundary: Vec<Boundary>,
    edited: Vec<Edited>,
    /// 既存の局面に足した手の行き先と、その親・手・親の元の 1 位の値。
    added: BTreeMap<Key, Vec<(Key, BookMove, i32)>>,
}

/// 伝播済みの定跡では、中へ進む手の値は行き先の値の符号違いか、同じ値の手が並んだときの 1 低い値になる。
fn check_row(key: Key, row: &Row, child: i32) -> Result<()> {
    if matches!(i64::from(child) + i64::from(row.value), 0 | -1) {
        return Ok(());
    }
    Err(Error::NotPropagated(format!("{} {}", key.sfen()?, row.mv.usi())))
}

fn negate(x: i32) -> Result<i32> {
    x.checked_neg().ok_or_else(inconsistent)
}

impl Region {
    fn include(&mut self, key: Key, limit: usize) -> bool {
        if self.ids.contains_key(&key) {
            return true;
        }
        if self.keys.len() >= limit {
            return false;
        }
        self.ids.insert(key, self.keys.len() as u32);
        self.keys.push(key);
        true
    }

    /// 手を足した既存の局面 `e` を調べ、足した手か替えた手が 1 位に関わるなら true を返す。
    fn edit<S: ReadAt>(
        &mut self,
        book: &BookFile<S>,
        old: &Entry,
        e: &Entry,
        draw: i32,
    ) -> Result<bool> {
        let board = e.key.board()?;
        let pos = board.position()?;
        let mut child_pos = Position::new();
        let (top, Some(_)) = best(old, &pos, draw) else {
            return Ok(true);
        };
        let mut unscored = 0;
        let mut unread = Vec::new();
        let mut rows = e.rows.clone();
        for (i, row) in rows.iter_mut().enumerate() {
            let before = old.rows.get(i).map(|r| r.value);
            if row.mv.legal(&pos).is_none() {
                continue;
            }
            if before == Some(row.value) {
                if !row.scored {
                    unread.push(i);
                }
                continue;
            }
            let child = board.play(row.mv).ok_or_else(inconsistent)?;
            let inside = lookup(&child, draw, |k| {
                // 解き直しても値の変わらない行き先は後で書き直さないので、範囲の中でも元の値に合わせる。
                let Some(child) = book.find(k)? else {
                    return Ok(self.ids.contains_key(k).then_some((*k, None)));
                };
                k.board()?.set_position(&mut child_pos)?;
                Ok(Some((*k, Some(best(&child, &child_pos, draw).0))))
            })?;
            if let Some((key, value)) = inside {
                self.added.entry(key).or_default().push((e.key, row.mv, top));
                let Some(value) = value else {
                    continue;
                };
                row.value = negate(value)?;
                row.scored = true;
            } else {
                unscored += u64::from(!row.scored);
            }
            if row.value >= top || before.is_some_and(|x| x >= top) {
                return Ok(true);
            }
        }
        self.edited.push(Edited {
            key: e.key,
            rows,
            unread,
            unscored,
        });
        Ok(false)
    }

    /// 番号 `child` の局面の親を調べ、1 位がそこへ進む手に支えられているものを範囲に入れる。
    fn climb<S: ReadAt>(
        &mut self,
        book: &BookFile<S>,
        child: usize,
        parents: Vec<Parent>,
        draw: i32,
        limit: usize,
        pos: &mut Position,
    ) -> Result<bool> {
        let key = self.keys[child];
        let before = if let Some(e) = book.find(&key)? {
            key.board()?.set_position(pos)?;
            Some(best(&e, pos, draw).0)
        } else {
            None
        };
        self.before.push(before);
        for (parent, mv, best) in self.added.remove(&key).unwrap_or_default() {
            self.boundary.push(Boundary {
                parent,
                mv,
                child,
                best,
            });
        }
        // 反転した局面も別に載っていれば、反転して着く手はそちらへ進む。
        let twin = key.flipped()?;
        let twin = draw == 0 && (self.ids.contains_key(&twin) || book.contains(&twin)?);
        for p in parents.into_iter().filter(|p| !(twin && p.flipped)) {
            let same = p.entry.rows.iter().filter(|r| r.mv.parts() == p.mv.parts());
            if let Some(x) = before {
                same.clone().try_for_each(|r| check_row(p.entry.key, r, x))?;
            }
            let (parent, mv) = if p.flipped {
                (p.entry.key.flipped()?, p.mv.flipped())
            } else {
                (p.entry.key, p.mv)
            };
            if self.ids.contains_key(&parent) {
                continue;
            }
            p.entry.key.board()?.set_position(pos)?;
            let best = best(&p.entry, pos, draw).0;
            let value = match before {
                Some(x) => Some(negate(x)?),
                None => same.map(|r| r.value).max(),
            };
            if value < Some(best) {
                self.boundary.push(Boundary {
                    parent,
                    mv,
                    child,
                    best,
                });
            } else if !self.include(parent, limit) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 局面と行き先を読む。
    fn load<S: ReadAt>(
        &self,
        book: &BookFile<S>,
        edits: &Edits,
        key: &Key,
        draw: i32,
        [pos, child_pos]: &mut [Position; 2],
    ) -> Result<Node> {
        let old = book.find(key)?;
        // 足した手の値は、まだ行き先に合わせていない。
        let propagated = old.as_ref().map_or(0, |e| e.rows.len());
        let rows = old.as_ref().map(|e| e.rows.clone());
        let entry = if let Some(e) = edits.entries.get(key) {
            e.clone()
        } else if let Some(raw) = edits.original {
            raw.find(key)?.ok_or_else(inconsistent)?
        } else {
            old.ok_or_else(inconsistent)?
        };
        let board = key.board()?;
        let mut links = Links::default();
        let mut exits = Vec::new();
        links.load(&entry, &board, pos, |i, pos, r, mv| {
            let next = board.play(r.mv).ok_or_else(inconsistent)?;
            let found = lookup(&next, draw, |k| {
                if let Some(&w) = self.ids.get(k) {
                    return Ok(Some(Link::Edge(w, pos.gives_check(mv))));
                }
                let Some(child) = book.find(k)? else {
                    return Ok(None);
                };
                k.board()?.set_position(child_pos)?;
                let value = best(&child, child_pos, draw).0;
                if i < propagated {
                    check_row(*key, &rows.as_ref().ok_or_else(inconsistent)?[i], value)?;
                }
                exits.push((i as u32, *k, pos.gives_check(mv)));
                Ok(Some(Link::Leaf(negate(value)?)))
            })?;
            Ok(found.unwrap_or(Link::Leaf(r.value)))
        })?;
        Ok(Node {
            entry,
            old: rows,
            links,
            exits,
        })
    }

    fn solve(&mut self, draw: i32, obs: &mut Observer<'_>) -> Result<Solution> {
        let mut edges = 0;
        for node in &mut self.nodes {
            // 前に解いた後で範囲に入った局面へは、中へ進む手になる。
            node.exits.retain(|&(row, key, check)| {
                let Some(&w) = self.ids.get(&key) else {
                    return true;
                };
                node.links.0[row as usize] = Link::Edge(w, check);
                false
            });
            edges += node.links.edges().count();
        }
        let mut graph = Graph::new(self.nodes.len(), edges, draw)?;
        for node in &self.nodes {
            node.links.push(&mut graph, node.entry.key, node.old.as_deref(), draw)?
        }
        solve::solve(&graph, obs).map_err(|e| match e {
            Error::MutualCheck { nodes, .. } => {
                let keys = nodes.iter().take(MUTUAL_CHECK_KEYS).map(|&v| self.keys[v as usize]);
                Error::MutualCheck {
                    keys: keys.collect(),
                    nodes,
                }
            }
            e => e,
        })
    }

    fn finish<S: ReadAt>(
        self,
        book: &BookFile<S>,
        edits: &Edits,
        sol: &Solution,
        draw: i32,
        obs: &mut Observer<'_>,
    ) -> Result<Partial> {
        let solved = self.nodes.len();
        let mut unscored = 0;
        let mut rows = BTreeMap::new();
        let mut child_pos = Position::new();
        for mut edited in self.edited {
            if self.ids.contains_key(&edited.key) {
                continue;
            }
            unscored += edited.unscored;
            for i in edited.unread {
                let row = &mut edited.rows[i];
                let next = edited.key.board()?.play(row.mv).ok_or_else(inconsistent)?;
                let inside = lookup(&next, draw, |k| {
                    let Some(child) = book.find(k)? else {
                        return Ok(self.ids.contains_key(k).then_some(()));
                    };
                    k.board()?.set_position(&mut child_pos)?;
                    check_row(edited.key, row, best(&child, &child_pos, draw).0)?;
                    Ok(Some(()))
                })?;
                row.scored = inside.is_some();
            }
            rows.insert(edited.key, edited.rows);
        }
        let mut changes = Vec::new();
        for (v, node) in self.nodes.into_iter().enumerate() {
            let Node {
                entry,
                old,
                links,
                exits,
            } = node;
            let mut updated = Vec::new();
            links.apply(&entry, old.as_deref(), sol, v, draw, &mut updated)?;
            for (row, ..) in exits {
                updated[row as usize].scored = true;
            }
            unscored += links.unscored(&updated);
            let after =
                sol.value[v].checked_add(offset(entry.key, draw)).ok_or_else(inconsistent)?;
            if self.before[v] != Some(after) {
                changes.push(Change {
                    key: entry.key,
                    before: self.before[v],
                    after,
                })
            }
            if old.as_ref() != Some(&updated) || edits.entries.contains_key(&entry.key) {
                rows.insert(entry.key, updated);
            }
        }
        for (i, edge) in self.boundary.iter().enumerate() {
            if i % REPORT_INTERVAL == 0 {
                report(obs, Phase::Link, 0, 0)?;
            }
            if self.ids.contains_key(&edge.parent) {
                continue;
            }
            let value = offset(edge.parent, draw)
                .checked_sub(sol.value[edge.child])
                .ok_or_else(inconsistent)?;
            if self.before[edge.child] == value.checked_neg() {
                continue;
            }
            let parent = match rows.entry(edge.parent) {
                std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(book.find(&edge.parent)?.ok_or_else(inconsistent)?.rows)
                }
            };
            for r in parent.iter_mut().filter(|r| r.mv.parts() == edge.mv.parts()) {
                r.value = value;
                r.scored = true;
            }
        }
        Ok(Partial {
            solved,
            unscored,
            rows,
            changes,
        })
    }
}

/// 解き直す範囲を広げながら解く。進み具合は、範囲がどこまで広がるか分からないので総数 0 で知らせる。
pub(super) fn build<S: ReadAt>(
    book: &BookFile<S>,
    edits: &Edits,
    draw: i32,
    limit: usize,
    obs: &mut Observer<'_>,
) -> Result<Outcome<Partial>> {
    let mut region = Region::default();
    for (_, _, key) in &edits.new {
        if !region.include(*key, limit) {
            return Ok(Outcome::TooWide);
        }
    }
    for (i, (key, e)) in edits.entries.iter().enumerate() {
        if i % REPORT_INTERVAL == 0 {
            report(obs, Phase::Link, 0, 0)?;
        }
        if let Some(old) = book.find(key)?
            // 元値と伝播値を直接比べて編集を判定できない。編集局面はすべて解く。
            && (edits.original.is_some() || region.edit(book, &old, e, draw)?)
            && !region.include(*key, limit)
        {
            return Ok(Outcome::TooWide);
        }
    }
    let mut positions = [Position::new(), Position::new()];
    let empty = Layer::new();
    let overlay = Overlay::new(book, &empty, draw);
    loop {
        while region.before.len() < region.keys.len() {
            let start = region.before.len();
            for parents in parents_of_all(&overlay, &region.keys[start..], obs)? {
                let child = region.before.len();
                if child % REPORT_INTERVAL == 0 {
                    report(obs, Phase::Link, child as u64, 0)?;
                }
                if !region.climb(book, child, parents, draw, limit, &mut positions[0])? {
                    return Ok(Outcome::TooWide);
                }
            }
        }
        for v in region.nodes.len()..region.keys.len() {
            if v % REPORT_INTERVAL == 0 {
                report(obs, Phase::Link, v as u64, 0)?;
            }
            let node = region.load(book, edits, &region.keys[v], draw, &mut positions)?;
            region.nodes.push(node);
        }
        let sol = region.solve(draw, obs)?;
        for i in 0..region.boundary.len() {
            let edge = &region.boundary[i];
            let value = offset(edge.parent, draw)
                .checked_sub(sol.value[edge.child])
                .ok_or_else(inconsistent)?;
            // 同点でも境界をまたぐ循環ができ、千日手の値に変わり得る。
            if value >= edge.best && !region.include(edge.parent, limit) {
                return Ok(Outcome::TooWide);
            }
        }
        if region.keys.len() == region.nodes.len() {
            return Ok(Outcome::Done(region.finish(book, edits, &sol, draw, obs)?));
        }
    }
}
