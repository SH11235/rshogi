//! 近い順の検索と、当てはまる局面の列挙。

use std::collections::{BTreeMap, HashSet};

use super::blocks::Blocks;
use super::cost::Measure;
use super::scan::Scan;
use crate::book::MAX_ENTRY_BYTES;
use crate::error::{Error, Phase, Progress, Result};
use crate::key::{Board, Key};

/// [`Nearest`] が 1 回に選ぶ塊の数。多いほど読む回数がまとまり、読んだ結果で候補を絞るのが遅れる。
const BATCH_BLOCKS: usize = 16;
/// [`Matches`] が 1 回に読む大きさ。
const MATCH_READ_BYTES: u64 = 4 << 20;

/// 見つかった局面。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hit {
    /// 局面。探した形と同じ向きに揃えてある。
    pub key: Key,
    /// 定跡には反転した向きで載っているか。
    pub flipped: bool,
    /// 近さ。[`SCALE`](super::SCALE) が 1 点。
    pub distance: u32,
    /// 定跡での場所。数え方は [`Slot::span`](crate::book::Slot::span) と同じ。
    ///
    /// `.db` で手数だけが違う同じ局面が続くときは、[`Nearest`] では途中の 1 つを指すことがある。手は、鍵で
    /// 引き直して読む。
    pub place: u64,
}

/// 近い順に局面を探す。
///
/// [`Nearest::step`] を繰り返すと、もう変わらないと分かった順位から [`Nearest::hits`] に足される。
/// 1 度足されたものは、最後まで変わらない。同じ近さの局面は、読んだ順に並ぶ。読む順は [`Blocks`] の分け方で
/// 決まり、1 回に進める量には依らない。
///
/// 1 つの局面は、そのままの向きと反転した向きのうち近いほうで 1 度だけ出る。同じ近さなら、そのままの向きとする。
#[derive(Debug)]
pub struct Nearest {
    /// 探した向きのままと、反転した向き。
    scans: [Scan; 2],
    count: usize,
    /// これ以上遠い局面は要らない。
    cutoff: u32,
    /// 塊と向きの組を、近いはずの順に。
    queue: Vec<Visit>,
    next: usize,
    /// まだ順位の決まらない局面。近さと、見つけた順。
    waiting: BTreeMap<(u32, u64), (Hit, Key)>,
    /// `waiting` と `hits` にある局面の、向きに依らない鍵。
    seen: HashSet<Key>,
    found: u64,
    hits: Vec<Hit>,
    blocks: usize,
    done: u64,
    total: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Visit {
    /// 塊の局面の近さは、これより小さくならない。
    bound: u32,
    block: usize,
    flipped: bool,
}

impl Nearest {
    /// `measure` で近い順に `count` 件まで探す。`max_distance` より遠い局面は出さない。
    ///
    /// 一致する局面だけなら `max_distance` を 0、いくら遠くてもよいなら [`u32::MAX`] にする。
    pub fn new(
        measure: &Measure,
        count: usize,
        max_distance: u32,
        blocks: &Blocks<'_>,
    ) -> Result<Self> {
        let scans = measure.costs.each_ref().map(|cost| Scan::new(cost, blocks.is_sfen()));
        let mut queue = Vec::with_capacity(blocks.len() * 2);
        for block in 0..blocks.len() {
            let (first, next) = blocks.edge_keys(block);
            for (flipped, scan) in [false, true].into_iter().zip(&scans) {
                queue.push(Visit {
                    bound: scan.bound(first, next)?,
                    block,
                    flipped,
                });
            }
        }
        queue.sort_unstable();
        Ok(Self {
            scans,
            count,
            cutoff: if count == 0 {
                0
            } else {
                max_distance.saturating_add(1)
            },
            queue,
            next: 0,
            waiting: BTreeMap::new(),
            seen: HashSet::new(),
            found: 0,
            hits: Vec::new(),
            blocks: blocks.len(),
            done: 0,
            total: blocks.bytes() * 2,
        })
    }

    /// 塊を `max_bytes` ほど読んで先へ進める。返した `done` が `total` に届けば終わり。
    ///
    /// `blocks` は、作ったときと同じものを渡す。エラーになった所は飛ばさず、次に呼ぶとそこからやり直す。
    pub fn step(&mut self, blocks: &Blocks<'_>, max_bytes: u64) -> Result<Progress> {
        check_blocks(blocks, self.blocks)?;
        let mut left = max_bytes;
        let mut first = true;
        while !self.is_done() && (first || left > 0) {
            let batch = self.batch(blocks, left);
            let loaded = Loaded::read(blocks, batch.iter().map(|visit| visit.block))?;
            for visit in &batch {
                if visit.bound < self.cutoff {
                    self.scan(blocks, *visit, loaded.bytes(visit.block))?;
                }
                self.next += 1;
                self.done += blocks.block_bytes(visit.block);
            }
            left = left.saturating_sub(loaded.bytes.len() as u64);
            first = false;
            self.settle();
        }
        if self.is_done() {
            self.done = self.total;
        }
        Ok(Progress {
            phase: Phase::Search,
            done: self.done,
            total: self.total,
        })
    }

    /// 順位の決まった局面。近い順。
    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    /// もう新しい局面が出ないか。
    pub fn is_done(&self) -> bool {
        self.hits.len() == self.count || self.bound() >= self.cutoff && self.waiting.is_empty()
    }

    /// まだ読んでいない局面の近さが、これより小さくならない値。
    fn bound(&self) -> u32 {
        self.queue.get(self.next).map_or(u32::MAX, |visit| visit.bound)
    }

    /// 次に読む塊。1 つ以上選ぶ。
    fn batch(&self, blocks: &Blocks<'_>, max_bytes: u64) -> Vec<Visit> {
        let mut bytes = 0;
        let waiting = self.queue[self.next..].iter().take_while(|visit| visit.bound < self.cutoff);
        let within = |visit: &&Visit| {
            let fits = bytes < max_bytes.max(1);
            bytes += blocks.block_bytes(visit.block);
            fits
        };
        waiting.take(BATCH_BLOCKS).take_while(within).copied().collect()
    }

    fn scan(&mut self, blocks: &Blocks<'_>, visit: Visit, bytes: &[u8]) -> Result<()> {
        let sfen = blocks.is_sfen();
        blocks.for_each(visit.block, bytes, |place, key| {
            let scan = &mut self.scans[usize::from(visit.flipped)];
            let Some(distance) = scan.distance(key, self.cutoff)? else {
                return Ok(());
            };
            let stored = stored_key(key, sfen)?;
            let turned = stored.flipped()?;
            let id = stored.min(turned);
            if self.seen.contains(&id) {
                return Ok(());
            }
            let mut distances = [distance; 2];
            let other = usize::from(!visit.flipped);
            distances[other] = self.scans[other].distance(key, self.cutoff)?.unwrap_or(u32::MAX);
            let flipped = distances[1] < distances[0];
            let hit = Hit {
                key: if flipped { turned } else { stored },
                flipped,
                distance: distances[usize::from(flipped)],
                place,
            };
            self.waiting.insert((hit.distance, self.found), (hit, id));
            self.seen.insert(id);
            self.found += 1;
            let room = self.count - self.hits.len();
            if self.waiting.len() > room
                && let Some((_, (_, id))) = self.waiting.pop_last()
            {
                self.seen.remove(&id);
            }
            if self.waiting.len() == room
                && let Some((&(farthest, _), _)) = self.waiting.last_key_value()
            {
                // 同じ近さなら、先に見つけたほうを残す。
                self.cutoff = farthest;
            }
            Ok(())
        })
    }

    /// 残りの塊からもっと近い局面が出ることのない順位を決める。
    fn settle(&mut self) {
        let bound = self.bound();
        while let Some(first) = self.waiting.first_entry()
            && first.key().0 <= bound
        {
            self.hits.push(first.remove().0);
        }
    }
}

/// 当てはまる局面を、ファイルの順に全部調べる。
///
/// 該当する局面が定跡の半分を越えることもあるので、結果は溜めずに 1 つずつ渡す。
#[derive(Debug)]
pub struct Matches {
    scans: [Scan; 2],
    cutoff: u32,
    /// 次に調べる塊。
    next: usize,
    /// 最後に渡した局面の、並び順の鍵。
    last: Vec<u8>,
    count: u64,
    blocks: usize,
    done: u64,
    total: u64,
}

/// [`Matches`] が渡す、当てはまった局面。
#[derive(Clone, Copy, Debug)]
pub struct Match<'a> {
    /// 定跡での場所。数え方は [`Slot::span`](crate::book::Slot::span) と同じ。
    pub place: u64,
    /// 近さ。[`SCALE`](super::SCALE) が 1 点。
    pub distance: u32,
    /// 反転した向きで当てはまるか。そのままの向きでも同じ近さなら `false`。
    pub flipped: bool,
    key: &'a [u8],
    sfen: bool,
}

impl Match<'_> {
    /// 探した形と同じ向きに揃えた局面。
    pub fn key(&self) -> Result<Key> {
        let stored = self.stored_key()?;
        if self.flipped {
            stored.flipped()
        } else {
            Ok(stored)
        }
    }

    /// 定跡に載っている向きの局面。`.db` を直接読むときも、ここで初めて鍵を作る。
    pub fn stored_key(&self) -> Result<Key> {
        stored_key(self.key, self.sfen)
    }
}

fn stored_key(key: &[u8], sfen: bool) -> Result<Key> {
    let broken = || Error::Format("局面の鍵が壊れています".to_string());
    if sfen {
        Board::parse(key).ok_or_else(broken)?.0.key()
    } else {
        key.try_into().map(Key::from_bytes).map_err(|_| broken())
    }
}

impl Matches {
    /// `measure` での近さが `max_distance` 以下の局面を調べる。0 なら、形がそのまま当てはまる局面だけ。
    pub fn new(measure: &Measure, max_distance: u32, blocks: &Blocks<'_>) -> Self {
        Self {
            scans: measure.costs.each_ref().map(|cost| Scan::new(cost, blocks.is_sfen())),
            cutoff: max_distance.saturating_add(1),
            next: 0,
            last: Vec::new(),
            count: 0,
            blocks: blocks.len(),
            done: 0,
            total: blocks.bytes(),
        }
    }

    /// 塊を `max_bytes` ほど読んで先へ進め、当てはまった局面を `on_match` に渡す。返した `done` が `total` に
    /// 届けば終わり。
    ///
    /// `blocks` は、作ったときと同じものを渡す。`on_match` がエラーを返すと、そこで止めてそのエラーを返す。
    /// もう 1 度呼べば、次に当てはまる局面から続ける。
    pub fn step(
        &mut self,
        blocks: &Blocks<'_>,
        max_bytes: u64,
        on_match: &mut dyn FnMut(Match<'_>) -> Result<()>,
    ) -> Result<Progress> {
        check_blocks(blocks, self.blocks)?;
        let mut left = max_bytes.max(1);
        while left > 0 && !self.is_done() {
            let mut batch = Vec::new();
            let (mut block, mut bytes, mut done) = (self.next, 0, self.done);
            while block < self.blocks && bytes < left.min(MATCH_READ_BYTES) {
                let (first, next) = blocks.edge_keys(block);
                let [straight, flipped] = &self.scans;
                let wanted = [straight.bound(first, next)?, flipped.bound(first, next)?]
                    .map(|bound| bound < self.cutoff);
                done += blocks.block_bytes(block);
                if wanted.contains(&true) {
                    batch.push((block, wanted, done));
                    bytes += blocks.block_bytes(block);
                }
                block += 1;
            }
            let loaded = Loaded::read(blocks, batch.iter().map(|&(block, ..)| block))?;
            for (block, wanted, done) in batch {
                self.scan(blocks, block, wanted, loaded.bytes(block), on_match)?;
                (self.next, self.done) = (block + 1, done);
            }
            (self.next, self.done) = (block, done);
            left = left.saturating_sub(bytes);
        }
        Ok(Progress {
            phase: Phase::Search,
            done: self.done,
            total: self.total,
        })
    }

    fn scan(
        &mut self,
        blocks: &Blocks<'_>,
        block: usize,
        wanted: [bool; 2],
        bytes: &[u8],
        on_match: &mut dyn FnMut(Match<'_>) -> Result<()>,
    ) -> Result<()> {
        let sfen = blocks.is_sfen();
        blocks.for_each(block, bytes, |place, key| {
            let mut best: Option<(u32, bool)> = None;
            for ((scan, wanted), flipped) in self.scans.iter_mut().zip(wanted).zip([false, true]) {
                if wanted
                    && let Some(distance) = scan.distance(key, self.cutoff)?
                    && best.is_none_or(|(least, _)| distance < least)
                {
                    best = Some((distance, flipped));
                }
            }
            // 手数だけが違う局面が塊の境目をまたいで続くことがある。塊の途中で止めたときは、その塊を
            // 初めから読み直す。
            let Some((distance, flipped)) = best.filter(|_| key > self.last.as_slice()) else {
                return Ok(());
            };
            self.last.clear();
            self.last.extend_from_slice(key);
            self.count += 1;
            on_match(Match {
                place,
                distance,
                flipped,
                key,
                sfen,
            })
        })
    }

    /// ここまでに当てはまった局面の数。
    pub fn count(&self) -> u64 {
        self.count
    }

    /// 全部を調べ終えたか。
    pub fn is_done(&self) -> bool {
        self.next == self.blocks
    }
}

fn check_blocks(blocks: &Blocks<'_>, len: usize) -> Result<()> {
    if blocks.len() == len {
        Ok(())
    } else {
        Err(Error::Index("検索を始めたときと違う置き場です".to_string()))
    }
}

/// 読んだ塊。隣り合う塊は 1 回で読む。
struct Loaded {
    bytes: Vec<u8>,
    /// 塊の番号と、`bytes` での範囲。番号の順。
    ranges: Vec<(usize, std::ops::Range<usize>)>,
}

impl Loaded {
    fn read(blocks: &Blocks<'_>, wanted: impl Iterator<Item = usize>) -> Result<Self> {
        let mut wanted: Vec<usize> = wanted.collect();
        wanted.sort_unstable();
        wanted.dedup();
        let mut loaded = Self {
            bytes: Vec::new(),
            ranges: Vec::with_capacity(wanted.len()),
        };
        for run in wanted.chunk_by(|a, b| a + 1 == *b) {
            let range = blocks.range(run[0]..run[0] + run.len());
            if run.iter().any(|&block| blocks.block_bytes(block) > MAX_ENTRY_BYTES) {
                return Err(Error::TooLarge("走査の 1 塊が 64 MiB を越えています".to_string()));
            }
            let start = loaded.bytes.len();
            let len = usize::try_from(range.end - range.start)
                .map_err(|_| Error::TooLarge("走査で 1 度に読む量".to_string()))?;
            loaded.bytes.try_reserve(len)?;
            loaded.bytes.resize(start + len, 0);
            blocks.source.read_at(range.start, &mut loaded.bytes[start..])?;
            let mut at = start;
            for &block in run {
                let end = at + blocks.block_bytes(block) as usize;
                loaded.ranges.push((block, at..end));
                at = end;
            }
        }
        Ok(loaded)
    }

    fn bytes(&self, block: usize) -> &[u8] {
        match self.ranges.binary_search_by_key(&block, |(block, _)| *block) {
            Ok(i) => &self.bytes[self.ranges[i].1.clone()],
            Err(_) => &[],
        }
    }
}
