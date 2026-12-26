//! 読んだ塊の持ち越し。

use std::collections::HashMap;
use std::ops::Range;

use crate::error::Result;
use crate::source::ReadAt;

/// 1 回に先まで読む塊の数の上限。
const MAX_RUN: u64 = 16;

/// 等間隔の塊に分けた、ファイルの一部。同じ番号の領域は、いつも同じ分け方にする。
#[derive(Clone, Debug)]
pub(super) struct Area {
    pub(super) id: u8,
    pub(super) range: Range<u64>,
    /// 塊の先頭どうしの間隔。
    pub(super) stride: u64,
    /// 塊の大きさ。間隔より大きければ、後ろの塊と重なる。
    pub(super) block_bytes: u64,
}

impl Area {
    fn block(&self, n: u64) -> Range<u64> {
        let start = self.range.start + n * self.stride;
        start..self.range.end.min(start + self.block_bytes)
    }

    fn blocks(&self) -> u64 {
        (self.range.end - self.range.start).div_ceil(self.stride)
    }
}

/// 最近使った塊を、合計の大きさが上限に収まる分だけ持つ。1 つは必ず持つ。
#[derive(Debug)]
pub(super) struct Cache {
    capacity: usize,
    slots: Vec<Slot>,
    /// 領域と塊の番号から `slots` の番号。
    by_id: HashMap<(u8, u64), usize>,
    /// 次に捨てる候補。一周する間に使われた塊は残す。
    hand: usize,
    /// 領域ごとの、最後の読み取り。
    runs: HashMap<u8, Run>,
}

/// 続けて読んだ塊の数と、その次の塊。
#[derive(Clone, Copy, Debug)]
struct Run {
    len: u64,
    next: u64,
}

#[derive(Debug)]
struct Slot {
    id: (u8, u64),
    bytes: Vec<u8>,
    recent: bool,
}

impl Cache {
    pub(super) fn new(limit: usize, block_bytes: usize) -> Self {
        Self {
            capacity: (limit / block_bytes).max(1),
            slots: Vec::new(),
            by_id: HashMap::new(),
            hand: 0,
            runs: HashMap::new(),
        }
    }

    /// `area` の `n` 番の塊を用意し、[`Cache::bytes`] に渡す番号を返す。
    ///
    /// 隣の塊を続けて読んでいるときは、先の塊も 1 回で読む。
    pub(super) fn load(&mut self, source: &impl ReadAt, area: Area, n: u64) -> Result<usize> {
        if let Some(&slot) = self.by_id.get(&(area.id, n)) {
            self.slots[slot].recent = true;
            return Ok(slot);
        }
        let len = self.run_len(&area, n);
        if len == 1 {
            let mut bytes = self.spare();
            let block = area.block(n);
            bytes.resize((block.end - block.start) as usize, 0);
            source.read_at(block.start, &mut bytes)?;
            self.insert((area.id, n), bytes);
        } else {
            let start = area.block(n).start;
            let mut run = vec![0; (area.block(n + len - 1).end - start) as usize];
            source.read_at(start, &mut run)?;
            // 頼まれた塊は、先の塊を入れる間に追い出されないように最後に入れる。
            for n in (n..n + len).rev() {
                let block = area.block(n);
                let mut bytes = self.spare();
                bytes.clear();
                bytes.extend_from_slice(
                    &run[(block.start - start) as usize..(block.end - start) as usize],
                );
                self.insert((area.id, n), bytes);
            }
        }
        self.runs.insert(area.id, Run { len, next: n + len });
        Ok(self.slots.len() - 1)
    }

    pub(super) fn bytes(&self, slot: usize) -> &[u8] {
        &self.slots[slot].bytes
    }

    /// `n` から続けて読む塊の数。
    fn run_len(&self, area: &Area, n: u64) -> u64 {
        let wanted = match self.runs.get(&area.id) {
            Some(run) if run.next == n => run.len * 2,
            _ => 1,
        };
        let limit = MAX_RUN.min(self.capacity as u64 / 4).min(area.blocks() - n).max(1);
        let missing = |ahead: &u64| !self.by_id.contains_key(&(area.id, n + ahead));
        1 + (1..wanted.min(limit)).take_while(missing).count() as u64
    }

    /// 次に入れる塊の領域。いっぱいなら、使われていない塊を捨てて使い回す。
    fn spare(&mut self) -> Vec<u8> {
        if self.slots.len() < self.capacity {
            Vec::new()
        } else {
            self.evict()
        }
    }

    fn insert(&mut self, id: (u8, u64), bytes: Vec<u8>) {
        // 追い出した場所は `evict` が末尾へ移しているので、いつも後ろに足せばよい。
        self.by_id.insert(id, self.slots.len());
        self.slots.push(Slot {
            id,
            bytes,
            recent: true,
        });
    }

    fn evict(&mut self) -> Vec<u8> {
        loop {
            if self.hand >= self.slots.len() {
                self.hand = 0;
            }
            let slot = &mut self.slots[self.hand];
            if !std::mem::take(&mut slot.recent) {
                break;
            }
            self.hand += 1;
        }
        let slot = self.slots.swap_remove(self.hand);
        self.by_id.remove(&slot.id);
        if let Some(moved) = self.slots.get(self.hand) {
            self.by_id.insert(moved.id, self.hand);
            // 末尾から移ってきた塊は読んだばかりなので、この一周では見逃す。
            self.hand += 1;
        }
        slot.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io;

    struct Counting<'a>(&'a [u8], Cell<u32>);

    impl ReadAt for Counting<'_> {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.1.set(self.1.get() + 1);
            self.0.read_at(offset, buf)
        }
    }

    fn area(len: usize, block_bytes: u64) -> Area {
        Area {
            id: 0,
            range: 0..len as u64,
            stride: 4,
            block_bytes,
        }
    }

    #[test]
    fn neighbouring_blocks_are_read_together() {
        let data: Vec<u8> = (0..=255).collect();
        for (block_bytes, capacity) in [(4, 64), (6, 64), (6, 16), (4, 1), (4, 5)] {
            let source = Counting(&data, Cell::new(0));
            let mut cache = Cache::new(capacity * 4, 4);
            // 途中の塊を先に持っていても、同じ塊を 2 つ持たない。
            for n in std::iter::once(40).chain(0..64) {
                let slot = cache.load(&source, area(data.len(), block_bytes), n).unwrap();
                let start = n as usize * 4;
                let end = data.len().min(start + block_bytes as usize);
                assert_eq!(cache.bytes(slot), &data[start..end]);
                assert!(cache.slots.len() <= capacity && cache.by_id.len() == cache.slots.len());
            }
            let reads = source.1.get();
            assert_eq!(reads < 16, capacity == 64, "{reads}");
            assert_eq!(reads < 64, capacity >= 16, "{reads}");
        }
    }
}
