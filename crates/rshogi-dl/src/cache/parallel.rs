use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::*;

const SHARDS: usize = 64;

struct Shard<'a, K> {
    entries: &'a mut [Entry<K>],
    used: &'a mut [u64],
}

struct Shards<'a, K> {
    shards: Vec<Mutex<Shard<'a, K>>>,
    len: usize,
    ways: usize,
    width: usize,
}

impl<'a, K: BatchKey> Shards<'a, K> {
    fn new(table: &'a mut Table<K>) -> Self {
        let Table { entries, sets, .. } = table;
        let (len, ways, used) = (entries.len(), sets.ways, &mut sets.used);
        // 集合が shard をまたがないよう、幅を集合の大きさの倍数にする。
        let width = (len / ways).div_ceil(SHARDS) * ways;
        let mut used = used.chunks_mut(width);
        let shards = entries
            .chunks_mut(width)
            .map(|entries| {
                let used = used.next().unwrap_or_default();
                Mutex::new(Shard { entries, used })
            })
            .collect();
        Self {
            shards,
            len,
            ways,
            width,
        }
    }

    /// key の集合を持つ shard をロックし、shard 内の集合の先頭と合わせて渡す。
    fn access<T>(
        &self,
        input: EncodedInput<'_>,
        f: impl FnOnce(&K, &mut Shard<'a, K>, std::ops::Range<usize>) -> T,
    ) -> Result<T> {
        let key = K::from_input(input)?;
        let start = set_range(&*key, self.len, self.ways).start;
        let mut shard = self.shards[start / self.width].lock().expect("cache shard");
        let offset = start % self.width;
        Ok(f(&key, &mut shard, offset..offset + self.ways))
    }

    fn touch(&self, shard: &mut Shard<'a, K>, index: usize) {
        touch_way(shard.used, self.ways, index);
    }

    fn lookup(
        &self,
        input: EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        self.access(input, |key, shard, set| {
            let Some(index) = set.into_iter().find(|&i| {
                let entry = &shard.entries[i];
                entry.occupied && entry.key == *key
            }) else {
                return Ok(None);
            };
            let value = shard.entries[index].lookup(key, labels, logits)?;
            self.touch(shard, index);
            Ok(value)
        })?
    }

    fn contains(&self, input: EncodedInput<'_>) -> Result<bool> {
        self.access(input, |key, shard, set| {
            shard.entries[set].iter().any(|entry| entry.occupied && entry.key == *key)
        })
    }

    fn store(&self, input: EncodedInput<'_>, value: f32, logits: &[f32]) -> Result<()> {
        self.access(input, |key, shard, set| {
            let index = if self.ways == 1 {
                set.start
            } else {
                set.start + choose_way(&shard.entries[set.clone()], &shard.used[set.clone()], key)
            };
            self.touch(shard, index);
            let entry = &mut shard.entries[index];
            entry.key = *key;
            entry.value = value;
            entry.logits.copy_from_slice(logits);
            entry.occupied = true;
        })
    }
}

enum Entries<'a> {
    Off,
    Basic(Shards<'a, BasicKey>),
    Tokens(Shards<'a, TokenKey>),
    TokenRows(Shards<'a, TokenRowKey>),
    LegalBasic(legal::ParallelLegal<'a, BasicKey>),
    LegalTokens(legal::ParallelLegal<'a, TokenKey>),
    LegalTokenRows(legal::ParallelLegal<'a, TokenRowKey>),
}

struct Counters<'a> {
    stats: &'a mut CacheStats,
    nn_positions: &'a mut u64,
    duplicate_misses: &'a mut Option<u64>,
}

/// 探索中だけキャッシュを借用し、ワーカーからの照合と推論担当からの登録を同期する。
pub struct ParallelCache<'a> {
    entries: Entries<'a>,
    counters: Option<Counters<'a>>,
    hits: AtomicU64,
    nn_positions: AtomicU64,
    nn_calls: AtomicU64,
    duplicate_misses: AtomicU64,
    prefetched: AtomicU64,
}

impl<'a> ParallelCache<'a> {
    pub(crate) fn uncached() -> Self {
        Self {
            entries: Entries::Off,
            counters: None,
            hits: AtomicU64::new(0),
            nn_positions: AtomicU64::new(0),
            nn_calls: AtomicU64::new(0),
            duplicate_misses: AtomicU64::new(0),
            prefetched: AtomicU64::new(0),
        }
    }

    pub(super) fn borrow<E: Evaluator>(
        cached: &'a mut CachedEvaluator<E>,
    ) -> Option<crate::inference::ParallelInference<'a>> {
        let slots = cached.inner.inference_slots()?;
        let entries = match (cached.cache.as_deref_mut(), cached.legal.as_deref_mut()) {
            (Some(Cache::Basic(table)), _) => Entries::Basic(Shards::new(table)),
            (Some(Cache::Tokens(table)), _) => Entries::Tokens(Shards::new(table)),
            (Some(Cache::TokenRows(table, _)), _) => Entries::TokenRows(Shards::new(table)),
            (_, Some(legal::LegalCache::Basic(table))) => {
                Entries::LegalBasic(legal::ParallelLegal::new(table))
            }
            (_, Some(legal::LegalCache::Tokens(table))) => {
                Entries::LegalTokens(legal::ParallelLegal::new(table))
            }
            (_, Some(legal::LegalCache::TokenRows(table))) => {
                Entries::LegalTokenRows(legal::ParallelLegal::new(table))
            }
            _ => Entries::Off,
        };
        let mut cache = Self::uncached();
        cache.entries = entries;
        cache.counters = Some(Counters {
            stats: &mut cached.stats,
            nn_positions: &mut cached.nn_positions,
            duplicate_misses: &mut cached.duplicate_misses,
        });
        Some(crate::inference::ParallelInference { slots, cache })
    }

    /// 合法手の logits と value をキャッシュから取り出す。
    pub fn lookup(
        &self,
        input: EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let value = match &self.entries {
            Entries::Off => None,
            Entries::Basic(table) => table.lookup(input, labels, logits)?,
            Entries::Tokens(table) => table.lookup(input, labels, logits)?,
            Entries::TokenRows(table) => table.lookup(input, labels, logits)?,
            Entries::LegalBasic(table) => table.lookup(input, labels, logits)?,
            Entries::LegalTokens(table) => table.lookup(input, labels, logits)?,
            Entries::LegalTokenRows(table) => table.lookup(input, labels, logits)?,
        };
        if value.is_some() {
            self.hits.fetch_add(1, Relaxed);
        }
        Ok(value)
    }

    /// キャッシュが有効か。
    pub fn is_enabled(&self) -> bool {
        !matches!(self.entries, Entries::Off)
    }

    /// 合法手の並びまで一致する項目があるかを、命中として数えずに調べる。
    pub fn contains(&self, input: EncodedInput<'_>, labels: &[usize]) -> Result<bool> {
        Ok(match &self.entries {
            Entries::Off => false,
            Entries::Basic(table) => table.contains(input)?,
            Entries::Tokens(table) => table.contains(input)?,
            Entries::TokenRows(table) => table.contains(input)?,
            Entries::LegalBasic(table) => table.contains(input, labels)?,
            Entries::LegalTokens(table) => table.contains(input, labels)?,
            Entries::LegalTokenRows(table) => table.contains(input, labels)?,
        })
    }

    /// 探索の要求ではなく先読みとして推論に加えた行を計数する。評価要求数から除く。
    pub fn record_prefetch(&self, rows: usize) {
        self.prefetched.fetch_add(rows as u64, Relaxed);
    }

    /// 推論スロットへ送る batch の要求を計数する。
    pub fn record(&self, input: EncodedBatch<'_>) {
        self.nn_calls.fetch_add(1, Relaxed);
        self.nn_positions.fetch_add(input.len() as u64, Relaxed);
        if !matches!(self.entries, Entries::Off)
            && self
                .counters
                .as_ref()
                .is_some_and(|counters| counters.duplicate_misses.is_some())
        {
            self.duplicate_misses.fetch_add(count_duplicate_rows(input), Relaxed);
        }
    }

    /// 検証済みの結果をキャッシュに登録する。
    pub fn store(
        &self,
        input: EncodedBatch<'_>,
        labels: LegalLabels<'_>,
        values: &[f32],
        policies: &[f32],
    ) -> Result<()> {
        for (row, (&value, logits)) in
            values.iter().zip(policies.as_chunks::<MAX_MOVE_LABEL_NUM>().0).enumerate()
        {
            let encoded = input.row(row).context("missing input for batch row")?;
            match &self.entries {
                Entries::Off => break,
                Entries::Basic(table) => table.store(encoded, value, logits)?,
                Entries::Tokens(table) => table.store(encoded, value, logits)?,
                Entries::TokenRows(table) => table.store(encoded, value, logits)?,
                Entries::LegalBasic(table) => {
                    let legal = labels.row(row).context("missing legal labels for batch row")?;
                    table.store(encoded, legal, value, logits)?;
                }
                Entries::LegalTokens(table) => {
                    let legal = labels.row(row).context("missing legal labels for batch row")?;
                    table.store(encoded, legal, value, logits)?;
                }
                Entries::LegalTokenRows(table) => {
                    let legal = labels.row(row).context("missing legal labels for batch row")?;
                    table.store(encoded, legal, value, logits)?;
                }
            }
        }
        Ok(())
    }
}

impl Drop for ParallelCache<'_> {
    fn drop(&mut self) {
        if let Some(counters) = &mut self.counters {
            let hits = *self.hits.get_mut();
            let positions = *self.nn_positions.get_mut();
            counters.stats.requests += hits + positions - *self.prefetched.get_mut();
            counters.stats.hits += hits;
            counters.stats.nn_calls += *self.nn_calls.get_mut();
            *counters.nn_positions += positions;
            if let Some(duplicates) = counters.duplicate_misses.as_mut() {
                *duplicates += *self.duplicate_misses.get_mut();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_table(entries: usize, ways: usize) -> Result<Table<TokenKey>> {
        let per_entry = size_of::<Entry<TokenKey>>() + size_of::<u64>();
        Table::with_ways(
            size_of::<Cache>() + entries * per_entry,
            [0; tokens::TOKEN_COUNT],
            0,
            0,
            ways,
        )
    }

    #[test]
    fn shards_hold_whole_sets_and_replace_the_least_recent_way() -> Result<()> {
        let table = &mut token_table(3 * 67, 3)?;
        let shards = Shards::new(table);
        assert!(shards.shards.iter().all(|shard| {
            let shard = shard.lock().unwrap();
            shard.entries.len() % 3 == 0 && shard.used.len() == shard.entries.len()
        }));

        let table = &mut token_table(2, 2)?;
        let shards = Shards::new(table);
        let keys: Vec<TokenKey> = (1..=3).map(|i| [i; tokens::TOKEN_COUNT]).collect();
        let input = |i: usize| EncodedInput::tokens_encoded(&keys[i]);
        let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
        shards.store(input(0), 0.25, &logits)?;
        shards.store(input(1), 0.5, &logits)?;
        assert_eq!(shards.lookup(input(0), &[0], &mut logits)?, Some(0.25));
        shards.store(input(2), 0.75, &logits)?;
        assert!(shards.contains(input(0))? && shards.contains(input(2))?);
        assert!(!shards.contains(input(1))?);
        assert_eq!(shards.lookup(input(1), &[0], &mut logits)?, None);
        Ok(())
    }

    #[test]
    fn sets_past_the_first_shard_replace_their_own_least_recent_way() -> Result<()> {
        let table = &mut token_table(2 * 300, 2)?;
        let (len, ways) = (table.entries.len(), table.sets.ways);
        let width = Shards::new(table).width;
        let keys: Vec<TokenKey> = (0..=255u8).map(|i| [i; tokens::TOKEN_COUNT]).collect();
        let mut by_set = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (i, key) in keys.iter().enumerate() {
            by_set.entry(set_range(key, len, ways).start).or_default().push(i);
        }
        let (&start, members) = by_set
            .iter()
            .find(|&(&start, members)| start >= width && members.len() >= 3)
            .expect("three keys in one set past the first shard");
        let shards = Shards::new(table);
        let input = |i: usize| EncodedInput::tokens_encoded(&keys[members[i]]);
        let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
        shards.store(input(0), 0.25, &logits)?;
        shards.store(input(1), 0.5, &logits)?;
        assert!(shards.lookup(input(0), &[0], &mut logits)?.is_some());
        shards.store(input(2), 0.75, &logits)?;
        assert!(shards.contains(input(0))? && shards.contains(input(2))?);
        assert!(!shards.contains(input(1))?, "set {start}");
        drop(shards);
        table.clear();
        assert!(table.sets.used.iter().all(|&used| used == 0));
        assert!(table.entries.iter().all(|entry| !entry.occupied));
        Ok(())
    }
}
