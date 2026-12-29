//! 完全入力で照合し、合法手の label と logit だけを保存する容量固定の表。

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::marker::PhantomData;
use std::mem::size_of;

use anyhow::{Result, ensure};
use rshogi_core::position::Position;

use super::{
    BasicKey, BatchKey, BatchRows, BatchState, CacheStats, KEY_WORDS, TokenKey, TokenRowKey,
};
use crate::features::MAX_MOVE_LABEL_NUM;
use crate::input::zeroed;
use crate::{EncodedBatch, Evaluator, InputBuffer, InputFormat, LegalLabels, tokens};

/// 索引 1 区画あたりに見込む総 byte。合法手 80 前後の token 入力で 1 件に約 2 区画となる。
const BYTES_PER_SLOT: usize = 256;

pub(super) trait RingKey: BatchKey {
    const WORDS: usize;
    fn word(&self, index: usize) -> u32;
}

impl RingKey for BasicKey {
    const WORDS: usize = KEY_WORDS * 2;
    fn word(&self, index: usize) -> u32 {
        (self[index / 2] >> (32 * (index % 2))) as u32
    }
}

impl RingKey for TokenKey {
    const WORDS: usize = tokens::TOKEN_COUNT / 4;
    fn word(&self, index: usize) -> u32 {
        u32::from_le_bytes([
            self[index * 4],
            self[index * 4 + 1],
            self[index * 4 + 2],
            self[index * 4 + 3],
        ])
    }
}

const _: () = assert!(tokens::TOKEN_COUNT.is_multiple_of(4));

impl RingKey for TokenRowKey {
    const WORDS: usize = crate::token_features::KEY_LEN / 4;
    fn word(&self, index: usize) -> u32 {
        u32::from_le_bytes([
            self[index * 4],
            self[index * 4 + 1],
            self[index * 4 + 2],
            self[index * 4 + 3],
        ])
    }
}

const _: () = assert!(crate::token_features::KEY_LEN.is_multiple_of(4));

/// 可変長の項目を書き込み順に並べた環状領域と、hash から書き込み位置を引く索引。
///
/// 項目は `key, value, 合法手数, label (2 個で 1 語), logit` の順。索引には通算の書き込み位置を
/// 持たせ、環を一周して上書きされた項目は位置の古さで判定する。索引は `ways` 個ずつの区画に分け、
/// 1 つの key は区画のどの枠にも置ける。
struct Ring<K> {
    words: Vec<u32>,
    index: Vec<u64>,
    ways: usize,
    head: u64,
    key: PhantomData<K>,
}

impl<K: RingKey> Ring<K> {
    fn new(bytes: usize, ways: usize) -> Result<Self> {
        let slots = ((bytes / BYTES_PER_SLOT).max(ways) / ways) * ways;
        let index_bytes = slots
            .checked_mul(size_of::<u64>())
            .filter(|&index| index < bytes)
            .ok_or_else(|| anyhow::anyhow!("cache budget is too small"))?;
        let words = (bytes - index_bytes) / size_of::<u32>();
        ensure!(words >= Self::entry_words(1), "cache budget is too small");
        Ok(Self {
            words: zeroed(words)?,
            index: zeroed(slots)?,
            ways,
            head: 0,
            key: PhantomData,
        })
    }

    fn heap_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u32>() + self.index.capacity() * size_of::<u64>()
    }

    fn entry_words(moves: usize) -> usize {
        K::WORDS + 2 + moves.div_ceil(2) + moves
    }

    /// key を置ける索引の枠の範囲。
    fn slots(&self, key: &K) -> std::ops::Range<usize> {
        let mut hash = DefaultHasher::new();
        key.hash(&mut hash);
        let start = (hash.finish() % (self.index.len() / self.ways) as u64) as usize * self.ways;
        start..start + self.ways
    }

    fn clear(&mut self) {
        self.index.fill(0);
        self.head = 0;
    }

    /// 索引の枠が指す、環で上書きされていない項目のうち key が一致するものの先頭位置。
    fn entry_with_key(&self, slot: usize, key: &K) -> Option<usize> {
        let position = self.index[slot].checked_sub(1)?;
        if position < self.head.saturating_sub(self.words.len() as u64) {
            return None;
        }
        let start = (position % self.words.len() as u64) as usize;
        (0..K::WORDS)
            .all(|index| self.words[start + index] == key.word(index))
            .then_some(start)
    }

    /// key と合法手の並びが保存済みの項目と完全に一致するとき、項目の先頭位置を返す。
    fn lookup(&self, key: &K, labels: &[usize]) -> Option<usize> {
        self.slots(key).find_map(|slot| {
            let start = self.entry_with_key(slot, key)?;
            let entry = &self.words[start..];
            if entry[K::WORDS + 1] as usize != labels.len() {
                return None;
            }
            let stored = &entry[K::WORDS + 2..];
            labels
                .iter()
                .enumerate()
                .all(|(index, &label)| {
                    (stored[index / 2] >> (16 * (index % 2))) & 0xffff == label as u32
                })
                .then_some(start)
        })
    }

    /// 登録先の索引の枠。同じ key、空きか上書き済み、最も前に書いた項目の順に選ぶ。
    fn store_slot(&self, key: &K) -> usize {
        let slots = self.slots(key);
        if self.ways == 1 {
            return slots.start;
        }
        let live = |slot: usize| {
            self.index[slot]
                .checked_sub(1)
                .filter(|&position| position >= self.head.saturating_sub(self.words.len() as u64))
        };
        slots
            .clone()
            .find(|&slot| self.entry_with_key(slot, key).is_some())
            .or_else(|| slots.clone().find(|&slot| live(slot).is_none()))
            .unwrap_or_else(|| slots.min_by_key(|&slot| self.index[slot]).unwrap_or(0))
    }

    /// `lookup` が返した項目を読む。合法手以外の位置は 0 にする。
    fn read(&self, start: usize, labels: &[usize], logits: &mut [f32]) -> f32 {
        let entry = &self.words[start + K::WORDS..];
        let stored = &entry[2 + labels.len().div_ceil(2)..];
        logits.fill(0.0);
        for (&label, &bits) in labels.iter().zip(stored) {
            logits[label] = f32::from_bits(bits);
        }
        f32::from_bits(entry[0])
    }

    fn store(&mut self, key: &K, labels: &[usize], value: f32, logits: &[f32]) {
        let length = Self::entry_words(labels.len());
        let capacity = self.words.len();
        if length > capacity {
            return;
        }
        // 書き込みで環が進む前の状態で枠を選ぶ。上書きされる項目は最も古い書き込みとして選ばれる。
        let slot = self.store_slot(key);
        let mut start = (self.head % capacity as u64) as usize;
        if start + length > capacity {
            // 項目は環の終端をまたがない。残りは読まれない領域として位置だけ進める。
            self.head += (capacity - start) as u64;
            start = 0;
        }
        let entry = &mut self.words[start..start + length];
        for (index, word) in entry[..K::WORDS].iter_mut().enumerate() {
            *word = key.word(index);
        }
        entry[K::WORDS] = value.to_bits();
        entry[K::WORDS + 1] = labels.len() as u32;
        let (packed, stored) = entry[K::WORDS + 2..].split_at_mut(labels.len().div_ceil(2));
        packed.fill(0);
        for (index, (&label, slot)) in labels.iter().zip(stored).enumerate() {
            packed[index / 2] |= (label as u32) << (16 * (index % 2));
            *slot = logits[label].to_bits();
        }
        self.index[slot] = self.head + 1;
        self.head += length as u64;
    }
}

fn validate_labels(labels: &[usize]) -> Result<()> {
    ensure!(
        labels.iter().all(|&label| label < MAX_MOVE_LABEL_NUM),
        "legal move label out of range"
    );
    Ok(())
}

pub(super) struct LegalTable<K> {
    ring: Ring<K>,
    input: InputBuffer,
    bytes: usize,
}

impl<K: RingKey> LegalTable<K> {
    fn new(bytes: usize, format: InputFormat, ways: usize) -> Result<Self> {
        let input = InputBuffer::new(format)?;
        // 環と索引の大きさは、区画の枠数の欄の大きさに依存させない。
        let overhead = size_of::<LegalCache>() - size_of::<usize>() + input.allocated_bytes()
            - size_of::<InputBuffer>();
        ensure!(bytes > overhead, "cache budget is too small");
        let ring = Ring::new(bytes - overhead, ways)?;
        let allocated = overhead + ring.heap_bytes();
        ensure!(allocated <= bytes, "cache allocation exceeds budget");
        Ok(Self {
            ring,
            input,
            bytes: allocated,
        })
    }

    fn evaluate<E: Evaluator>(
        &mut self,
        inner: &mut E,
        position: &Position,
        labels: &[usize],
        logits: &mut [f32],
        stats: &mut CacheStats,
    ) -> Result<f32> {
        validate_labels(labels)?;
        let key = K::from_input(self.input.encode_key(position)?)?.into_owned();
        if let Some(start) = self.ring.lookup(&key, labels) {
            stats.hits += 1;
            return Ok(self.ring.read(start, labels, logits));
        }
        let input = self.input.complete(position);
        stats.nn_calls += 1;
        let value = match inner.evaluate_encoded(input, logits)? {
            Some(value) => value,
            None => inner.evaluate(position, logits)?,
        };
        ensure!(value.is_finite() && (0.0..=1.0).contains(&value), "invalid value probability");
        ensure!(logits.iter().all(|logit| logit.is_finite()), "non-finite policy logit");
        self.ring.store(&key, labels, value, logits);
        Ok(value)
    }

    pub(super) fn lookup(
        &self,
        input: crate::EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        validate_labels(labels)?;
        let key = K::from_input(input)?;
        Ok(self
            .ring
            .lookup(&key, labels)
            .map(|start| self.ring.read(start, labels, logits)))
    }

    pub(super) fn contains(
        &self,
        input: crate::EncodedInput<'_>,
        labels: &[usize],
    ) -> Result<bool> {
        validate_labels(labels)?;
        let key = K::from_input(input)?;
        Ok(self.ring.lookup(&key, labels).is_some())
    }

    fn store(
        &mut self,
        input: crate::EncodedInput<'_>,
        labels: &[usize],
        value: f32,
        logits: &[f32],
    ) -> Result<()> {
        validate_labels(labels)?;
        let key = K::from_input(input)?;
        self.ring.store(&key, labels, value, logits);
        Ok(())
    }

    pub(super) fn evaluate_batch<E: Evaluator>(
        &mut self,
        state: &mut BatchState<K>,
        inner: &mut E,
        input: EncodedBatch<'_>,
        legal: LegalLabels<'_>,
        outputs: (&mut [f32], &mut [f32]),
        counters: (&mut CacheStats, &mut BatchRows, Option<&mut u64>),
    ) -> Result<()> {
        let (values, policies) = outputs;
        let (stats, rows, duplicates) = counters;
        let n = input.len();
        let row_labels = |row| {
            legal
                .row(row)
                .ok_or_else(|| anyhow::anyhow!("missing legal labels for batch row"))
        };
        let mut count = 0;
        for row in 0..n {
            let key = K::from_input(input.row(row).expect("validated batch row"))?;
            let labels = row_labels(row)?;
            validate_labels(labels)?;
            state.keys[row] = *key;
            match self.ring.lookup(&key, labels) {
                Some(start) => state.slots[row] = start,
                None => {
                    state.miss_rows[count] = row;
                    count += 1;
                }
            }
        }
        if count != 0 {
            if let Some(total) = duplicates {
                *total += state.count_duplicate_misses(count);
            }
            state.misses.clear();
            let backend_input = if count == n {
                input
            } else {
                for &row in &state.miss_rows[..count] {
                    state.misses.push_encoded(input.row(row).expect("validated miss row"))?;
                }
                state.misses.view()
            };
            stats.nn_calls += 1;
            rows.record(count);
            inner.evaluate_encoded_batch(
                backend_input,
                &mut state.output.values[..count],
                &mut state.output.policies[..count * MAX_MOVE_LABEL_NUM],
            )?;
            if !inner.validates_batch_outputs() {
                state.output.validate_outputs(count)?;
            }
        }
        // hit を読み終えてから登録する。登録が環を進めると、読む前の hit を上書きし得る。
        let mut miss = 0;
        for (row, (value, policy)) in values
            .iter_mut()
            .zip(policies.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
            .enumerate()
        {
            if miss < count && state.miss_rows[miss] == row {
                *value = state.output.values[miss];
                policy.copy_from_slice(
                    &state.output.policies
                        [miss * MAX_MOVE_LABEL_NUM..(miss + 1) * MAX_MOVE_LABEL_NUM],
                );
                miss += 1;
            } else {
                *value = self.ring.read(state.slots[row], row_labels(row)?, policy);
            }
        }
        for (compact, &row) in state.miss_rows[..count].iter().enumerate() {
            self.ring.store(
                &state.keys[row],
                row_labels(row)?,
                state.output.values[compact],
                &state.output.policies
                    [compact * MAX_MOVE_LABEL_NUM..(compact + 1) * MAX_MOVE_LABEL_NUM],
            );
        }
        stats.hits += (n - count) as u64;
        Ok(())
    }
}

pub(super) enum LegalCache {
    Basic(LegalTable<BasicKey>),
    Tokens(LegalTable<TokenKey>),
    TokenRows(LegalTable<TokenRowKey>),
}

impl LegalCache {
    pub(super) fn with_ways(bytes: usize, format: InputFormat, ways: usize) -> Result<Self> {
        Ok(match format {
            InputFormat::Basic => Self::Basic(LegalTable::new(bytes, format, ways)?),
            InputFormat::StmTokensV1 => Self::Tokens(LegalTable::new(bytes, format, ways)?),
            InputFormat::StmTokensV2(_) => Self::TokenRows(LegalTable::new(bytes, format, ways)?),
        })
    }

    pub(super) fn store(
        &mut self,
        input: crate::EncodedInput<'_>,
        labels: &[usize],
        value: f32,
        logits: &[f32],
    ) -> Result<()> {
        match self {
            Self::Basic(table) => table.store(input, labels, value, logits),
            Self::Tokens(table) => table.store(input, labels, value, logits),
            Self::TokenRows(table) => table.store(input, labels, value, logits),
        }
    }

    pub(super) fn clear(&mut self) {
        match self {
            Self::Basic(table) => table.ring.clear(),
            Self::Tokens(table) => table.ring.clear(),
            Self::TokenRows(table) => table.ring.clear(),
        }
    }

    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Basic(table) => table.bytes,
            Self::Tokens(table) => table.bytes,
            Self::TokenRows(table) => table.bytes,
        }
    }

    pub(super) fn evaluate<E: Evaluator>(
        &mut self,
        inner: &mut E,
        position: &Position,
        labels: &[usize],
        logits: &mut [f32],
        stats: &mut CacheStats,
    ) -> Result<f32> {
        match self {
            Self::Basic(table) => table.evaluate(inner, position, labels, logits, stats),
            Self::Tokens(table) => table.evaluate(inner, position, labels, logits, stats),
            Self::TokenRows(table) => table.evaluate(inner, position, labels, logits, stats),
        }
    }
}

#[cfg(test)]
mod tests;
