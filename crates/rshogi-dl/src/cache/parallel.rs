use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::*;

const SHARDS: usize = 64;

struct Shards<'a, K> {
    entries: Vec<Mutex<&'a mut [Entry<K>]>>,
    len: usize,
    width: usize,
}

impl<'a, K: BatchKey> Shards<'a, K> {
    fn new(table: &'a mut Table<K>) -> Self {
        let len = table.entries.len();
        let width = len.div_ceil(SHARDS);
        let entries = table.entries.chunks_mut(width).map(Mutex::new).collect();
        Self {
            entries,
            len,
            width,
        }
    }

    fn access<T>(
        &self,
        input: EncodedInput<'_>,
        f: impl FnOnce(&K, &mut Entry<K>) -> T,
    ) -> Result<T> {
        let key = K::from_input(input)?;
        let index = table_index(&key, self.len);
        let mut entries = self.entries[index / self.width].lock().expect("cache shard");
        Ok(f(&key, &mut entries[index % self.width]))
    }

    fn lookup(
        &self,
        input: EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        self.access(input, |key, entry| entry.lookup(key, labels, logits))?
    }

    fn contains(&self, input: EncodedInput<'_>) -> Result<bool> {
        self.access(input, |key, entry| entry.occupied && entry.key == *key)
    }

    fn store(&self, input: EncodedInput<'_>, value: f32, logits: &[f32]) -> Result<()> {
        self.access(input, |key, entry| {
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
    Legal(Mutex<&'a mut legal::LegalCache>),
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
            (_, Some(table)) => Entries::Legal(Mutex::new(table)),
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
            Entries::Legal(table) => match &**table.lock().expect("legal cache") {
                legal::LegalCache::Basic(table) => table.lookup(input, labels, logits)?,
                legal::LegalCache::Tokens(table) => table.lookup(input, labels, logits)?,
                legal::LegalCache::TokenRows(table) => table.lookup(input, labels, logits)?,
            },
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
            Entries::Legal(table) => match &**table.lock().expect("legal cache") {
                legal::LegalCache::Basic(table) => table.contains(input, labels)?,
                legal::LegalCache::Tokens(table) => table.contains(input, labels)?,
                legal::LegalCache::TokenRows(table) => table.contains(input, labels)?,
            },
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
                Entries::Legal(table) => {
                    let legal = labels.row(row).context("missing legal labels for batch row")?;
                    table.lock().expect("legal cache").store(encoded, legal, value, logits)?;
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
