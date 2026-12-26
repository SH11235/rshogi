use super::hash::{Hasher, Pair};
use super::*;

/// 表の 1 枠。
#[derive(Clone, Copy, Default)]
struct Slot {
    hash: u64,
    tag: u32,
    /// 局面の番号に 1 を足した値と [`FLIPPED`]。空なら 0。
    number: u32,
}

/// 反転した向きのハッシュで入れた印。
const FLIPPED: u32 = 1 << 31;

/// 局面のハッシュから番号を引く表。反転した局面も同じ枠の並びに入るので、1 度の探索で両方の向きが分かる。
struct Table(Vec<Slot>);

impl Table {
    fn slots(n: usize) -> Result<usize> {
        n.max(1).checked_mul(2).ok_or_else(|| Error::TooLarge("局面数".into()))
    }

    fn new(n: usize) -> Result<Self> {
        let len = Self::slots(n)?;
        let mut slots = Vec::new();
        slots.try_reserve_exact(len)?;
        slots.resize(len, Slot::default());
        Ok(Self(slots))
    }

    /// `visit` に同じ局面と反転した局面を渡し、値が返ればそれを返す。無ければ空いている枠を返す。
    fn probe(&self, pair: Pair) -> (Slot, Option<u32>, Option<u32>, usize) {
        let (hash, side) = if (pair.flipped as u64) < pair.direct as u64 {
            (pair.flipped, FLIPPED)
        } else {
            (pair.direct, 0)
        };
        let high = (hash >> 64) as u64;
        let wanted = Slot {
            hash: high,
            tag: hash as u32,
            number: side,
        };
        let mut i = ((u128::from(high) * self.0.len() as u128) >> 64) as usize;
        let mut flipped = None;
        loop {
            let slot = self.0[i];
            if slot.number == 0 {
                return (wanted, None, flipped, i);
            }
            if (slot.hash, slot.tag) == (wanted.hash, wanted.tag) {
                let number = (slot.number & !FLIPPED) - 1;
                if slot.number & FLIPPED == side {
                    return (wanted, Some(number), flipped, i);
                }
                flipped = Some(number);
            }
            i += 1;
            if i == self.0.len() {
                i = 0;
            }
        }
    }

    fn insert(&mut self, pair: Pair, v: usize) -> Result<()> {
        let (wanted, direct, _, i) = self.probe(pair);
        if direct.is_some() {
            return Err(Error::Format("局面の重複または鍵のハッシュ衝突".into()));
        }
        self.0[i] = Slot {
            number: wanted.number | (v as u32 + 1),
            ..wanted
        };
        Ok(())
    }

    fn get(&self, pair: Pair, draw: i32) -> Option<u32> {
        let (_, direct, flipped, _) = self.probe(pair);
        direct.or(flipped.filter(|_| draw == 0))
    }
}

/// 手ごとの種類 (反則・葉・中へ進む)。書くときに合法性と行き先を調べ直さないために、1 手 2 bit で持つ。
struct Kinds {
    bits: Vec<u8>,
    len: usize,
}

const ILLEGAL: u8 = 0;
const OUTSIDE: u8 = 1;
const INSIDE: u8 = 2;

impl Kinds {
    fn new(rows: u64) -> Result<Self> {
        let rows = usize::try_from(rows).map_err(|_| Error::TooLarge("手数".into()))?;
        let mut bits = Vec::new();
        bits.try_reserve_exact(rows.div_ceil(4))?;
        Ok(Self { bits, len: 0 })
    }

    fn push(&mut self, kind: u8) {
        if self.len.is_multiple_of(4) {
            self.bits.push(0);
        }
        self.bits[self.len / 4] |= kind << (self.len % 4 * 2);
        self.len += 1;
    }

    fn get(&self, i: usize) -> Option<u8> {
        (i < self.len).then(|| self.bits[i / 4] >> (i % 4 * 2) & 3)
    }
}

pub(super) struct Full {
    pub solution: Solution,
    pub unscored: u64,
    graph: Graph,
    kinds: Kinds,
}

impl Full {
    /// 解いたときの手の種類と行き先を `links` に戻す。`first` は、`e` より前にある手の数。
    pub fn links(&self, e: &Entry, v: usize, first: u64, links: &mut Links) -> Result<()> {
        let first = usize::try_from(first).map_err(|_| inconsistent())?;
        let mut moves = self.graph.moves(v);
        links.0.clear();
        for (i, r) in e.rows.iter().enumerate() {
            links.0.push(match self.kinds.get(first + i).ok_or_else(inconsistent)? {
                ILLEGAL => Link::Illegal,
                OUTSIDE => Link::Leaf(r.value),
                _ => Link::Edge(moves.next().ok_or_else(inconsistent)?, false),
            });
        }
        if moves.next().is_some() {
            return Err(inconsistent());
        }
        Ok(())
    }
}

/// 表・グラフ・手の種類と、解くときの配列のうち、同時に持つ分の最大 (byte)。
pub(super) fn estimate_bytes(nodes: usize, edges: usize, rows: u64) -> Result<u64> {
    let table = Table::slots(nodes)? as u64 * size_of::<Slot>() as u64;
    // 作る途中のグラフは局面あたり 11 byte。行き先は 1/8 ずつ伸ばすので、写す間は 2 倍と少し要る。
    let linking = table + 11 * nodes as u64 + 9 * edges as u64;
    Ok(linking.max(solve::estimate_peak_bytes(nodes, edges)?) + rows.div_ceil(4))
}

pub(super) fn build<S: ReadAt>(
    book: &BookFile<S>,
    edits: &Edits,
    (positions, rows): (u64, u64),
    draw: i32,
    obs: &mut Observer<'_>,
) -> Result<Full> {
    let n = usize::try_from(positions)
        .ok()
        .and_then(|n| n.checked_add(edits.new.len()))
        .ok_or_else(inconsistent)?;
    let rows = rows.checked_add(edits.added).ok_or_else(inconsistent)?;
    let mut graph = Graph::new(n, (rows / 4).min(1 << 30) as usize, draw)?;
    let mut kinds = Kinds::new(rows)?;
    let hasher = Hasher::new();
    let mut table = Table::new(n)?;
    let mut seen = 0;
    let pass = |phase| Pass {
        phase,
        before: 0,
        total: n as u64,
    };
    edits.scan(book, pass(Phase::Read), obs, |v, e, _, _| {
        if v >= n {
            return Err(inconsistent());
        }
        seen += 1;
        table.insert(hasher.of(&e.key.board()?), v)
    })?;
    if seen != n {
        return Err(inconsistent());
    }
    let mut unscored = 0;
    let mut pos = Position::new();
    let mut links = Links::default();
    edits.scan(book, pass(Phase::Link), obs, |_, e, old, _| {
        let board = e.key.board()?;
        let hash = hasher.of(&board);
        links.load(e, &board, &mut pos, |_, pos, r, mv| {
            let child = hasher.child(&board, hash, r.mv).ok_or_else(inconsistent)?;
            Ok(match table.get(child, draw) {
                Some(w) => Link::Edge(w, pos.gives_check(mv)),
                None => Link::Leaf(r.value),
            })
        })?;
        unscored += links.unscored(&e.rows);
        for link in &links.0 {
            kinds.push(match link {
                Link::Illegal => ILLEGAL,
                Link::Leaf(_) => OUTSIDE,
                Link::Edge(..) => INSIDE,
            });
        }
        links.push(&mut graph, e.key, old.map(|old| old.rows.as_slice()), draw)
    })?;
    drop(table);
    let solution = match solve::solve(&graph, obs) {
        Err(Error::MutualCheck { nodes, .. }) => {
            let wanted = &nodes[..nodes.len().min(MUTUAL_CHECK_KEYS)];
            let mut keys = Vec::new();
            edits.scan(book, pass(Phase::Read), obs, |v, e, _, _| {
                keys.extend(wanted.contains(&(v as u32)).then_some(e.key));
                Ok(())
            })?;
            return Err(Error::MutualCheck { nodes, keys });
        }
        result => result?,
    };
    Ok(Full {
        solution,
        unscored,
        graph,
        kinds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_finds_both_directions_past_the_last_slot() {
        // どれも最後の枠から探し始め、先頭へ回り込む。
        let hash = |low: u64| u128::from(u64::MAX) << 64 | u128::from(low);
        let pair = |i: u64| Pair {
            direct: hash(2 * i + 1),
            flipped: hash(2 * i + 2),
        };
        let turned = |i: u64| Pair {
            direct: pair(i).flipped,
            flipped: pair(i).direct,
        };
        let mut table = Table::new(4).unwrap();
        for i in 0..3 {
            table.insert(pair(i), i as usize).unwrap();
        }
        for i in 0..3 {
            let v = Some(i as u32);
            assert_eq!([table.get(pair(i), 0), table.get(pair(i), 5)], [v, v]);
            assert_eq!([table.get(turned(i), 0), table.get(turned(i), 5)], [v, None]);
        }
        assert_eq!(table.get(pair(3), 0), None);
        assert!(table.insert(pair(1), 3).is_err());
        table.insert(turned(1), 3).unwrap();
        assert_eq!([table.get(pair(1), 0), table.get(turned(1), 0)], [Some(1), Some(3)]);
    }
}
